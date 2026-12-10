//! The executable-memory pool: one fixed anonymous mapping at a time, filled by writers,
//! sealed page-by-page from writable to executable, and `munmap`ped whole when it fills.
//! See the `host` module docs for the protection discipline; the tests in this file are its
//! witnesses.
//!
//! Handles into the pool borrow it: an [`Emitter`] holds `&mut`, and a [`CodeRef`] is born
//! from that borrow, so any live handle freezes the pool — no new region, rotation, or drop
//! while a region is open or an entry address is alive. The borrow checker, not a runtime
//! book, enforces that executed bytes back a live mapping. A translator that keeps code across
//! calls keeps no address at all: it keeps a [`Slot`], a plain value that names a sealed region
//! and the mapping it was sealed in, and [`CodePool::checkout`] turns it back into a handle that
//! borrows the pool. The pool's public promise is narrower: an address handed out stays mapped
//! and executable while the `CodeRef` that carries it lives.
//!
//! The unwritten tail of every sealed region is a trap: `seal` fills the bytes between the
//! write position and the end of the region's reserved pages with `int3` before making them
//! executable — a region the writer filled to its last byte has no tail. The trap is needed
//! because fresh anonymous pages are zero-filled and x86-64 executes zeros rather than
//! faulting on them: a block that runs off its end must stop the process loudly, not consume
//! padding. That trap is also the obligation-sink for any future emitter shortcut: a block
//! whose last instruction was not emitted falls into the trap, never into bytes nobody wrote.

use std::marker::PhantomData;
use std::ptr::NonNull;

use crate::writer::{Writer, WriterError};

/// The pool's own failure values. Refused memory goes to the interpreter;
/// none of these is fatal, and producing one must not leave a half-protected page behind.
// The fields below are read through `Debug`, which dead-code analysis ignores: they say what
// went wrong to a caller or a test that prints the error.
#[derive(Debug)]
#[allow(dead_code)]
pub(crate) enum PoolError {
    /// `mmap` refused a mapping (new pool or fill-rotate). No mapping was taken.
    MapFailed,
    /// `mprotect` to read-execute failed on seal. The region stays writable, so none of it
    /// can execute; its pages stay reserved, and the pool goes on. The `cfg(test)` hook
    /// raises this before `seal` reaches the syscall; no legal argument makes the real call
    /// fail on a live mapping, so the hook covers the handling, not the syscall's own error.
    ProtectFailed,
    /// A region bigger than the whole pool: rotating to a fresh pool could not fit it
    /// either, so the ask — not the pool's fill state — is the problem.
    RegionTooLarge {
        code_bytes: usize,
        pool_bytes: usize,
    },
    /// A region of zero bytes: it would seal a page of bytes nobody wrote.
    EmptyRegion,
    /// A writer error caught at seal: an unresolved label or a displacement that does not
    /// fit. The region is abandoned: no `CodeRef` is handed out, so nothing runs it, whether
    /// or not an earlier fixup was written into it — its bytes may be partially patched, but
    /// they are never made executable.
    Writer(WriterError),
}

/// Names a sealed region and the mapping it was sealed in: a plain value, with no address and
/// no pointer, that cannot outlive a borrow. The fields are private, so only [`CodeRef::slot`]
/// makes one, and [`CodePool::checkout`] hands the region back only while the pool still holds
/// the mapping the slot was made in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Slot {
    /// Bytes from the start of the mapping to the region's first byte.
    offset: usize,
    /// The mapping this region was sealed in.
    generation: u64,
}

/// Mappings taken so far by every pool in the process, so that no two mappings ever carry the
/// same generation, in one pool or in two.
static MAPPINGS_TAKEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// Owns one fixed mapping. Regions are carved forward from it and sealed behind the write
/// position; when the mapping is full, it is unmapped and replaced.
pub(crate) struct CodePool {
    base: Option<NonNull<u8>>,
    /// Mapping size in bytes, rounded to whole host pages.
    bytes: usize,
    page_size: usize,
    /// Pages handed out to regions since this mapping was taken.
    used_pages: usize,
    /// Pages of this mapping that have been sealed read-execute. The invariant is
    /// `sealed_pages <= used_pages`, and the pool never writes below `sealed_pages`.
    sealed_pages: usize,
    rotations: usize,
    /// The generation of the current mapping; 0 while the pool holds none.
    generation: u64,
    #[cfg(test)]
    fail_next_mmap: bool,
    #[cfg(test)]
    fail_next_protect: bool,
}

/// A region being emitted into: the writer owns the region's bytes, which are in the pool's
/// writable pages until `seal`.
pub(crate) struct Emitter<'p> {
    pool: &'p mut CodePool,
    /// Pointer to the region's first byte: page-aligned, derived from the mapping's
    /// `NonNull`, inside the mapping's allocation.
    ptr: NonNull<u8>,
    /// Bytes from the start of the mapping to `ptr`.
    offset: usize,
    pages: usize,
    writer: Writer<'p>,
}

/// A sealed region's entry pointer. Born from the emitter's `&mut` borrow, so while any
/// `CodeRef` is alive the pool is frozen: it cannot rotate, drop, or take another region,
/// and the bytes the entry points at stay mapped and executable.
pub(crate) struct CodeRef<'p> {
    ptr: NonNull<u8>,
    /// Where it sits in the mapping and which mapping, for [`CodeRef::slot`].
    slot: Slot,
    _pool: PhantomData<&'p CodePool>,
}

impl CodePool {
    /// Take a mapping of at least `bytes` (rounded up to whole pages, minimum one page),
    /// read-write, and return the pool that owns it. Failure is `PoolError::MapFailed`.
    pub(crate) fn new(bytes: usize) -> Result<CodePool, PoolError> {
        // The host's page size; on this host `sysconf` answers 4096.
        // SAFETY: `sysconf(_SC_PAGESIZE)` reads no memory and cannot fail; querying the
        // system page size is defined for any call context.
        let page_size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) } as usize;
        let bytes = bytes.saturating_add(page_size - 1) & !(page_size - 1);
        let bytes = bytes.max(page_size);
        let mut pool = CodePool {
            base: None,
            bytes,
            page_size,
            used_pages: 0,
            sealed_pages: 0,
            rotations: 0,
            generation: 0,
            #[cfg(test)]
            fail_next_mmap: false,
            #[cfg(test)]
            fail_next_protect: false,
        };
        pool.map_new()?;
        Ok(pool)
    }

    /// Start a region that can hold `code_bytes`, filling — and thereby rotating to a fresh
    /// mapping first if this one is full. The region's bytes are writable pool memory.
    pub(crate) fn begin(&mut self, code_bytes: usize) -> Result<Emitter<'_>, PoolError> {
        if code_bytes == 0 {
            return Err(PoolError::EmptyRegion);
        }
        let pages = code_bytes.div_ceil(self.page_size);
        let capacity = self.bytes / self.page_size;
        if pages > capacity {
            return Err(PoolError::RegionTooLarge {
                code_bytes,
                pool_bytes: self.bytes,
            });
        }
        if self.base.is_none() {
            // The pool holds no mapping: a previous remap failed. Take a fresh one, which
            // resets the write position to page zero, and count it like any remap.
            self.map_new()?;
            self.rotations += 1;
        } else if self.used_pages + pages > capacity {
            self.rotate()?;
        }
        let base = self.base.ok_or(PoolError::MapFailed)?;
        let first_page = self.used_pages;
        let page_size = self.page_size;
        self.used_pages += pages;
        // SAFETY: the region pointer is derived from the mapping's `NonNull` at an offset
        // inside the allocation, so it is non-null, and provenance flows from `mmap` through
        // every pointer the pool hands out; no address-to-pointer conversion appears in any
        // production path.
        let ptr = unsafe { NonNull::new_unchecked(base.as_ptr().add(first_page * self.page_size)) };
        // SAFETY: the pool's mapping covers `ptr .. ptr.add(pages * page_size)` — regions
        // are carved forward from page zero of the mapping and this one passed the
        // capacity check above, so the range lies inside it. The mapping lives at least
        // as long as `&mut self`: the only `munmap` calls are in `rotate` and `Drop`,
        // both of which need `&mut CodePool` and cannot run while the returned `Emitter`
        // holds its borrow. And this `&mut` is unique over these bytes: earlier regions
        // got earlier pages, which no writer can reach again, and pages are not reused
        // until a rotation resets the position — which, again, cannot happen under this
        // borrow.
        let buf = unsafe { std::slice::from_raw_parts_mut(ptr.as_ptr(), code_bytes) };
        Ok(Emitter {
            pool: self,
            ptr,
            offset: first_page * page_size,
            pages,
            writer: Writer::new(buf),
        })
    }

    /// The mapping's base address, for tests that inspect placement — an address to compare,
    /// not a callable.
    #[cfg(test)]
    pub(crate) fn base_addr(&self) -> Option<usize> {
        self.base.map(|b| b.addr().get())
    }

    #[cfg(test)]
    pub(crate) fn page_size(&self) -> usize {
        self.page_size
    }

    /// How many times this pool has remapped: every successful fill-rotation, plus the
    /// fresh mapping taken after a remap that failed.
    pub(crate) fn rotations(&self) -> usize {
        self.rotations
    }

    /// The current mapping's generation: every mapping the process takes gets a new one, so a
    /// [`Slot`] made in one mapping never names a region of another, rotated or remapped, and
    /// never one of another pool's.
    #[cfg(test)]
    pub(crate) fn generation(&self) -> u64 {
        self.generation
    }

    /// Hand back the sealed region `slot` names, or `None` when the pool no longer holds the
    /// mapping the slot was sealed in. The handle borrows the pool: while it lives nothing can
    /// rotate, remap or drop it, and it cannot be carried into the next block.
    pub(crate) fn checkout(&self, slot: Slot) -> Option<CodeRef<'_>> {
        let base = self.base?;
        // A slot is made only for a sealed region of the mapping that carries its generation,
        // and pages sealed within a mapping never unseal, so a slot that passes both checks
        // names exactly the bytes that were sealed under it.
        if slot.generation != self.generation || slot.offset >= self.sealed_pages * self.page_size {
            return None;
        }
        // SAFETY: `slot.offset` is inside the pages this mapping has sealed, so the pointer
        // stays inside the mapping and is derived from its `NonNull`.
        let ptr = unsafe { NonNull::new_unchecked(base.as_ptr().add(slot.offset)) };
        Some(CodeRef {
            ptr,
            slot,
            _pool: PhantomData,
        })
    }

    /// Take a fresh read-write mapping, resetting the write position. Assumes no mapping is
    /// live; a failure leaves `base` as `None`.
    fn map_new(&mut self) -> Result<(), PoolError> {
        #[cfg(test)]
        if self.fail_next_mmap {
            self.fail_next_mmap = false;
            return Err(PoolError::MapFailed);
        }
        // SAFETY: an anonymous private mapping of `self.bytes`, already rounded to whole
        // pages, with read and write permission only — never execute. `fd = -1` with
        // `offset = 0` is the contract for `MAP_ANONYMOUS`.
        let mapped = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                self.bytes,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_PRIVATE | libc::MAP_ANONYMOUS,
                -1,
                0,
            )
        };
        if mapped == libc::MAP_FAILED {
            return Err(PoolError::MapFailed);
        }
        let base = NonNull::new(mapped.cast::<u8>()).ok_or(PoolError::MapFailed)?;
        self.base = Some(base);
        self.used_pages = 0;
        self.sealed_pages = 0;
        self.generation = MAPPINGS_TAKEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        #[cfg(test)]
        map_counted();
        Ok(())
    }

    /// Release the current mapping and take a fresh one. Only reachable through `&mut`, so
    /// no live `Emitter` or `CodeRef` can be pointing into the mapping being released.
    fn rotate(&mut self) -> Result<(), PoolError> {
        if let Some(old) = self.base.take() {
            // SAFETY: `old .. old + self.bytes` is the live mapping taken in `map_new`,
            // and taking it out of `self.base` gives that range exactly one `munmap`.
            // No `Emitter` or `CodeRef` can point into it: every handle into the pool
            // holds a borrow of it, and this `&mut` excludes them.
            unsafe { libc::munmap(old.as_ptr().cast(), self.bytes) };
            #[cfg(test)]
            unmap_counted();
        }
        self.map_new()?;
        self.rotations += 1;
        Ok(())
    }
}

impl Drop for CodePool {
    fn drop(&mut self) {
        if let Some(base) = self.base.take() {
            // SAFETY: `base` is the live mapping this pool took from `mmap` with length
            // `self.bytes`, and taking it out of `self.base` here hands the same range to
            // exactly one `munmap`. No `Emitter` or `CodeRef` can outlive the pool: both
            // borrow it. The kernel may not unmap a range this pool does not own because it
            // is the only owner of the address range `mmap` returned.
            unsafe { libc::munmap(base.as_ptr().cast(), self.bytes) };
            #[cfg(test)]
            unmap_counted();
        }
    }
}

impl<'p> Emitter<'p> {
    /// The cursor over this region's bytes.
    pub(crate) fn writer(&mut self) -> &mut Writer<'p> {
        &mut self.writer
    }

    /// Virtual address of the region's first byte, for tests that compare placement.
    #[cfg(test)]
    pub(crate) fn addr(&self) -> usize {
        self.ptr.as_ptr() as usize
    }

    /// Close the writer's fixups while the bytes are still writable, trap-fill the
    /// region's unwritten tail, make the region's whole pages read-execute, and hand back
    /// its entry pointer. This is the one call in this module that grants execute
    /// permission; after it the region can never be written again.
    pub(crate) fn seal(mut self) -> Result<CodeRef<'p>, PoolError> {
        self.writer.finish().map_err(PoolError::Writer)?;
        #[cfg(test)]
        if self.pool.fail_next_protect {
            self.pool.fail_next_protect = false;
            return Err(PoolError::ProtectFailed);
        }
        // The tail trap. A fresh anonymous page is zero-filled, and x86-64 executes zeros
        // (`00 00` is `add [rax],al`) rather than faulting, so a block that reaches the end
        // of what its emitter wrote would silently run padding instead of stopping. Fill
        // every byte from the write position to the end of the region's reserved pages
        // with `int3` (0xCC) while the pages are still writable, before the mprotect: a
        // run-off then raises SIGTRAP, a loud stop, not a divergence.
        let written = self.writer.offset();
        let tail = self.pages * self.pool.page_size - written;
        // SAFETY: `written` is at most the buffer length the writer was built with, which
        // is at most `pages * page_size`, so the write stays inside this pool's writable
        // mapping, and inside the region's reserved pages whenever the region has an
        // unwritten tail; when the writer filled the region exactly, `tail` is zero and
        // nothing is written.
        unsafe { std::ptr::write_bytes(self.ptr.as_ptr().add(written), 0xcc, tail) };
        // SAFETY: `ptr` is page-aligned inside this pool's mapping and `pages *
        // page_size` covers exactly the whole pages reserved for this region, none of
        // them sealed before. The bytes were closed by `finish` and the tail trap filled
        // while the region was still writable, so making it executable cannot race a
        // writer.
        let rc = unsafe {
            libc::mprotect(
                self.ptr.as_ptr().cast(),
                self.pages * self.pool.page_size,
                libc::PROT_READ | libc::PROT_EXEC,
            )
        };
        if rc != 0 {
            return Err(PoolError::ProtectFailed);
        }
        debug_assert!(self.pool.sealed_pages + self.pages <= self.pool.used_pages);
        self.pool.sealed_pages += self.pages;
        Ok(CodeRef {
            ptr: self.ptr,
            slot: Slot {
                offset: self.offset,
                generation: self.pool.generation,
            },
            _pool: PhantomData,
        })
    }
}

impl<'p> CodeRef<'p> {
    /// Virtual address of the entry, for tests that compare placement.
    #[cfg(test)]
    pub(crate) fn addr(&self) -> usize {
        self.ptr.as_ptr() as usize
    }

    /// Test-only: read back `len` bytes from the entry. A sealed region is
    /// `PROT_READ | PROT_EXEC`, so its bytes stay readable while this `CodeRef` borrows
    /// the pool; every caller passes a `len` inside the region's reserved pages.
    #[cfg(test)]
    pub(crate) fn peek(&self, len: usize) -> &[u8] {
        // SAFETY: `self.ptr` points into this pool's live mapping — `&self` holds the
        // borrow that keeps it mapped — and the region's pages carry PROT_READ. `len`
        // stays inside the region's whole pages by the caller-test contract.
        unsafe { std::slice::from_raw_parts(self.ptr.as_ptr(), len) }
    }

    /// The token to keep in place of the address.
    pub(crate) fn slot(&self) -> Slot {
        self.slot
    }

    /// Enter the sealed region: one function taking a pointer to the context struct, System
    /// V convention, returning nothing — the shape of a block. Calling
    /// through `&self` is deliberate: this crate hands out no callable pointer; `invoke`
    /// is the only entry into generated code (the test-facing `addr` returns an address
    /// for inspection, not a callable), and it needs the borrow that keeps the mapping
    /// alive.
    pub(crate) fn invoke<C>(&self, ctx: &mut C) {
        // SAFETY: `ptr` is the first byte of a region that `seal` just made read-execute,
        // and `&self` keeps the pool — and with it the mapping — borrowed for the whole
        // call. The caller's contract, which every emitter must hold: the bytes at `ptr`
        // are a complete, terminating function of exactly the signature transmuted here
        // — one pointer argument in `rdi`, no result — and they neither fault nor unwind
        // into the caller. Because this is a real `extern "sysv64"` call, the bytes must
        // also honour the ABI: preserve the callee-saved registers `rbx`, `rbp`,
        // `r12`-`r15`, and `rsp` (except transiently within their own `call`/`ret`
        // pairs), leave the bytes below `rsp` (the red zone) alone, and leave the
        // direction flag as found — clear, per SysV. These obligations are enforced by
        // convention on the emitter; the self-tests honour them, and the
        // caller-saved mov chain there is the pattern. `C` — what the pointer argument
        // means — is also the caller's contract.
        let entry: extern "sysv64" fn(*mut C) = unsafe {
            std::mem::transmute::<*const u8, extern "sysv64" fn(*mut C)>(
                self.ptr.as_ptr() as *const u8
            )
        };
        entry(ctx);
    }
}

/// The live-mapping counter the leak tests read: `+1` per mapping taken, `-1` per `munmap`.
#[cfg(test)]
pub(crate) static LIVE_MAPPINGS: std::sync::atomic::AtomicIsize =
    std::sync::atomic::AtomicIsize::new(0);

#[cfg(test)]
fn map_counted() {
    LIVE_MAPPINGS.fetch_add(1, std::sync::atomic::Ordering::Release);
}

#[cfg(test)]
fn unmap_counted() {
    LIVE_MAPPINGS.fetch_sub(1, std::sync::atomic::Ordering::Release);
}

/// Every pool test that maps memory or reads `/proc/self/maps` takes this — all but
/// `an_unreasonable_pool_size_is_an_error_not_a_panic`, which maps nothing and reads
/// nothing. It serialises the maps readers with the tests that create and release
/// mappings, so the `live()` leak counter and the not-executable check in
/// `dropping_a_pool_unmaps_its_mapping` cannot be tripped by another thread's fresh
/// mapping landing in the gap one test just unmapped.
#[cfg(test)]
pub(crate) fn test_lock() -> std::sync::MutexGuard<'static, ()> {
    static MAPS_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    MAPS_TEST_LOCK
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Test hooks for the two failure seams, one consumption each.
#[cfg(test)]
impl CodePool {
    pub(crate) fn force_next_mmap_failure(&mut self) {
        self.fail_next_mmap = true;
    }

    pub(crate) fn force_next_protect_failure(&mut self) {
        self.fail_next_protect = true;
    }
}

#[cfg(test)]
mod slot_tests;
#[cfg(test)]
mod tests {
    use super::*;

    /// The permission string of the anonymous mapping at `addr`, from `/proc/self/maps`.
    fn perms_at(addr: usize) -> Option<String> {
        maps_lines()
            .into_iter()
            .find_map(|(start, end, perms, anon)| {
                (anon && start <= addr && addr < end).then_some(perms)
            })
    }

    fn maps_lines() -> Vec<(usize, usize, String, bool)> {
        let text = std::fs::read_to_string("/proc/self/maps").unwrap();
        text.lines()
            .map(|line| {
                let mut fields = line.split_whitespace();
                let mut range = fields
                    .next()
                    .unwrap()
                    .split('-')
                    .map(|hex| usize::from_str_radix(hex, 16).unwrap());
                let start = range.next().unwrap();
                let end = range.next().unwrap();
                let perms = fields.next().unwrap().to_string();
                // An anonymous mapping has no pathname field; a file-backed one does.
                let anon = fields.nth(3).is_none();
                (start, end, perms, anon)
            })
            .collect()
    }

    fn live() -> isize {
        LIVE_MAPPINGS.load(std::sync::atomic::Ordering::Acquire)
    }

    /// `mov eax,[rdi]; add eax,1; mov [rdi],eax; ret` — the bytes checked byte-for-byte
    /// against GNU `as`: adds one to the u32 at the context pointer.
    const ADD_ONE: [u8; 8] = [0x8b, 0x07, 0x83, 0xc0, 0x01, 0x89, 0x07, 0xc3];

    #[test]
    fn a_fresh_pool_is_writable_and_not_executable_everywhere() {
        let _guard = test_lock();
        let before = live();
        let pool = CodePool::new(8 * 1024).unwrap();
        let base = pool.base_addr().unwrap();
        assert_eq!(perms_at(base).as_deref(), Some("rw-p"));
        assert_eq!(perms_at(base + 7 * 1024).as_deref(), Some("rw-p"));
        assert_eq!(live(), before + 1);
    }

    #[test]
    fn the_sealed_tail_past_the_written_bytes_is_an_int3_trap() {
        let _guard = test_lock();
        let mut pool = CodePool::new(4096).unwrap();
        let page = pool.page_size();
        let mut emitter = pool.begin(page).unwrap();
        emitter.writer().emit(&[0xc3]).unwrap();
        let written = emitter.writer().offset();
        let code = emitter.seal().unwrap();
        let bytes = code.peek(page);
        assert_eq!(
            &bytes[..written],
            &[0xc3],
            "the emitted prefix must survive sealing unchanged"
        );
        assert!(
            bytes[written..].iter().all(|&b| b == 0xcc),
            "the unwritten tail must be int3 traps, not the kernel's zero fill: {:?}",
            &bytes[written..written + 4]
        );
    }

    #[test]
    fn a_sealed_region_is_read_execute_and_the_rest_of_the_pool_stays_writable() {
        let _guard = test_lock();
        let mut pool = CodePool::new(8 * 1024).unwrap();
        let base = pool.base_addr().unwrap();
        let page = pool.page_size();
        let mut emitter = pool.begin(10).unwrap();
        emitter.writer().emit(&[0xc3]).unwrap();
        assert_eq!(perms_at(base).as_deref(), Some("rw-p"), "no seal yet");
        let code = emitter.seal().unwrap();
        assert_eq!(code.addr(), base);
        assert_eq!(perms_at(base).as_deref(), Some("r-xp"));
        assert_eq!(
            perms_at(base + page).as_deref(),
            Some("rw-p"),
            "the page past the sealed region must still be writable"
        );
    }

    #[test]
    fn two_regions_never_share_a_page_and_later_writes_leave_the_first_executable() {
        let _guard = test_lock();
        let mut pool = CodePool::new(8 * 1024).unwrap();
        let page = pool.page_size();
        let mut first = pool.begin(10).unwrap();
        first.writer().emit(&[0xc3]).unwrap();
        let first_addr = first.addr();
        first.seal().unwrap();
        // The first CodeRef is gone; the region's pages are still where they were.
        assert_eq!(perms_at(first_addr).as_deref(), Some("r-xp"));
        let mut second = pool.begin(10).unwrap();
        assert!(
            second.addr() - first_addr >= page,
            "regions must not share a page: {first_addr:#x} vs {:#x}",
            second.addr()
        );
        second.writer().emit(&[0xc3]).unwrap();
        second.seal().unwrap();
        assert_eq!(
            perms_at(first_addr).as_deref(),
            Some("r-xp"),
            "sealing and filling after a region must never take its read-execute pages back"
        );
    }

    #[test]
    fn a_pool_that_fills_rotates_to_a_fresh_mapping_and_the_new_pages_run() {
        let _guard = test_lock();
        let mut pool = CodePool::new(2 * 4096).unwrap();
        let page = pool.page_size();
        let mut value: u32 = 41;
        // Two page-sized regions fill the pool; the third forces the rotation.
        for _ in 0..2 {
            let mut emitter = pool.begin(page).unwrap();
            emitter.writer().emit(&ADD_ONE).unwrap();
            let code = emitter.seal().unwrap();
            code.invoke(&mut value);
        }
        assert_eq!(value, 43);
        assert_eq!(pool.rotations(), 0);
        let mut emitter = pool.begin(page).unwrap();
        emitter.writer().emit(&ADD_ONE).unwrap();
        let code = emitter.seal().unwrap();
        code.invoke(&mut value);
        assert_eq!(pool.rotations(), 1);
        assert_eq!(value, 44, "code from the new mapping executed");
    }

    #[test]
    fn a_region_larger_than_the_whole_pool_is_an_error_and_the_pool_survives() {
        let _guard = test_lock();
        let mut pool = CodePool::new(2 * 4096).unwrap();
        let page = pool.page_size();
        let Err(err) = pool.begin(3 * page) else {
            panic!("a region larger than the pool must be refused");
        };
        let PoolError::RegionTooLarge {
            code_bytes,
            pool_bytes,
        } = err
        else {
            panic!("expected RegionTooLarge, got {err:?}");
        };
        assert_eq!(
            (code_bytes, pool_bytes),
            (3 * page, 2 * page),
            "the error must name the ask and the pool it cannot fit"
        );
        assert_eq!(
            pool.rotations(),
            0,
            "an ask that cannot fit must not rotate"
        );
        assert!(pool.begin(page).is_ok(), "the pool still works");
    }

    #[test]
    fn an_unreasonable_pool_size_is_an_error_not_a_panic() {
        // The simplest seam that forces a real `mmap` failure on this host: ask for more
        // address space than the machine has. Same code path any other refusal takes.
        for ask in [usize::MAX, 1 << 62] {
            let Err(err) = CodePool::new(ask) else {
                panic!("a {ask:#x}-byte pool must not map on this machine");
            };
            assert!(matches!(err, PoolError::MapFailed), "{err:?}");
        }
    }

    #[test]
    fn a_forced_mmap_failure_refuses_the_region_and_a_later_attempt_recovers() {
        let _guard = test_lock();
        let before = live();
        {
            let mut pool = CodePool::new(4096).unwrap();
            let page = pool.page_size();
            let mut first = pool.begin(page).unwrap();
            first.writer().emit(&[0xc3]).unwrap();
            first.seal().unwrap();
            // The pool is full; the next region must rotate, and the rotation is forced
            // to fail.
            pool.force_next_mmap_failure();
            let Err(err) = pool.begin(page) else {
                panic!("the forced `mmap` failure must surface as an error");
            };
            assert!(matches!(err, PoolError::MapFailed), "{err:?}");
            assert_eq!(pool.base_addr(), None, "the failed pool holds no mapping");
            assert_eq!(live(), before, "a refused remap leaves no mapping behind");
            // A later attempt takes a mapping again and its code runs.
            let mut emitter = pool.begin(page).unwrap();
            emitter.writer().emit(&ADD_ONE).unwrap();
            let code = emitter.seal().unwrap();
            let mut value: u32 = 1;
            code.invoke(&mut value);
            assert_eq!(value, 2);
            assert_eq!(pool.rotations(), 1, "the recovery remap is counted");
        }
        assert_eq!(
            live(),
            before,
            "failure and recovery together leaked no mapping"
        );
    }

    #[test]
    fn a_forced_mprotect_failure_leaves_the_region_writable_and_the_pool_usable() {
        let _guard = test_lock();
        let before = live();
        {
            let mut pool = CodePool::new(4 * 4096).unwrap();
            let page = pool.page_size();
            pool.force_next_protect_failure();
            let mut emitter = pool.begin(page).unwrap();
            emitter.writer().emit(&[0xc3]).unwrap();
            let addr = emitter.addr();
            let Err(err) = emitter.seal() else {
                panic!("the forced `mprotect` failure must surface as an error");
            };
            assert!(matches!(err, PoolError::ProtectFailed), "{err:?}");
            assert_eq!(
                perms_at(addr).as_deref(),
                Some("rw-p"),
                "a region whose seal failed must not be executable"
            );
            let mut next = pool.begin(page).unwrap();
            next.writer().emit(&[0xc3]).unwrap();
            assert!(next.seal().is_ok(), "the pool goes on after a failed seal");
            assert_eq!(live(), before + 1, "the failed seal cost no mapping");
        }
        assert_eq!(
            live(),
            before,
            "the failed-seal pool leaked nothing on drop"
        );
    }

    #[test]
    fn sealing_a_region_with_an_unresolved_label_is_an_error_and_its_bytes_stay_writable() {
        let _guard = test_lock();
        let mut pool = CodePool::new(4 * 4096).unwrap();
        let page = pool.page_size();
        let mut emitter = pool.begin(page).unwrap();
        let addr = emitter.addr();
        emitter.writer().emit(&[0xeb]).unwrap(); // jmp to a label never bound
        let ghost = emitter.writer().new_label();
        emitter.writer().rel8(ghost).unwrap();
        let Err(err) = emitter.seal() else {
            panic!("a label that was never bound must refuse the seal");
        };
        assert!(
            matches!(err, PoolError::Writer(WriterError::Unresolved(_))),
            "expected the writer's own error to surface, got {err:?}"
        );
        assert_eq!(
            perms_at(addr).as_deref(),
            Some("rw-p"),
            "bytes a writer refused to close must not become executable"
        );
        let mut next = pool.begin(page).unwrap();
        next.writer().emit(&[0xc3]).unwrap();
        assert!(next.seal().is_ok(), "the pool goes on after a refused seal");
    }

    #[test]
    fn dropping_a_pool_unmaps_its_mapping() {
        let _guard = test_lock();
        let before = live();
        let base = {
            let pool = CodePool::new(8 * 1024).unwrap();
            let base = pool.base_addr().unwrap();
            assert!(perms_at(base).is_some());
            base
        };
        assert_eq!(live(), before, "the mapping came back on drop");
        // The counter above is the leak proof. The maps check is deliberately weaker than
        // "no mapping here": the kernel may hand this just-freed address to another
        // thread's allocation at any moment, so all this may assert is that nothing
        // *executable* covers it — the pool's only permission grant is in `seal`, and a
        // mapping this pool made and dropped cannot have left execute permission behind.
        assert!(
            !perms_at(base).is_some_and(|p| p.contains('x')),
            "no executable mapping may cover an address the dropped pool mapped"
        );
    }

    #[test]
    fn an_allocate_fill_flush_cycle_leaves_no_live_mapping_behind() {
        let _guard = test_lock();
        let before = live();
        let mut rotations = 0;
        for _ in 0..32 {
            let mut pool = CodePool::new(2 * 4096).unwrap();
            let page = pool.page_size();
            // Five page-sized regions through a two-page pool: two rotations each.
            for _ in 0..5 {
                let mut emitter = pool.begin(page).unwrap();
                emitter.writer().emit(&[0xc3]).unwrap();
                emitter.seal().unwrap();
            }
            rotations += pool.rotations();
        }
        assert_eq!(rotations, 64, "every cycle must have filled and rotated");
        assert_eq!(
            live(),
            before,
            "the allocate-fill-flush cycle leaked no mapping"
        );
    }
}
