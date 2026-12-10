//! Executable memory for the one host the translator targets: Linux on x86-64, behind the
//! crate's compile-time gate. Everywhere else this module holds only `TRANSLATES`.
//!
//! The pool ([`pool::CodePool`]) owns one fixed-size anonymous mapping, made read-write at
//! `mmap` and never remapped back. A block is emitted into a region of it through
//! [`pool::Emitter`], whose bytes are a [`crate::writer::Writer`]. `Emitter::seal` is the one
//! call in this module that changes protection: it closes the writer's label fixups while the
//! bytes are still writable, then makes the region's pages read-execute with `mprotect`, and
//! only then returns a [`pool::CodeRef`]. So the protection discipline holds at every instant:
//!
//! - `mmap` asks for `PROT_READ | PROT_WRITE` only — no page starts executable;
//! - the only `mprotect` call is in `Emitter::seal`, always to `PROT_READ | PROT_EXEC`, and
//!   only over the whole pages that one region reserved;
//! - a page is sealed once and never becomes writable again: the pool hands out pages in one
//!   direction through a mapping and takes none of them back until `munmap`;
//! - after `seal` consumes its emitter there is no writable route left to a sealed region's
//!   bytes (the test-facing `CodeRef::peek` reads them, `invoke` runs them; neither writes),
//!   and a writer that has finished refuses further bytes (`WriterError::Sealed`);
//! - regions reserve whole pages, so sealing one region cannot make executable a page the
//!   next region still needs: no page ever carries two regions.
//!
//! When the next region does not fit the rest of the mapping, `munmap` releases the old
//! mapping before `mmap` takes a fresh one and the write position returns to page zero;
//! `Drop` releases the last mapping. No mapping
//! outlives the pool and none is taken while a previous one is still borrowed — every handle
//! into the pool borrows it, and unmapping needs `&mut` access to it.
//!
//! Refused memory is a value, not a panic: `mmap` failure returns `PoolError::MapFailed` and
//! `mprotect` failure `PoolError::ProtectFailed`, the caller's cue to run the instruction on
//! the interpreter instead (answer 8). A pool whose remap failed refuses further regions and
//! recovers on a later attempt that succeeds; a region whose seal failed stays writable, so
//! nothing of it can execute.
//!
//! x86-64 may run stale cached instruction bytes for a write made on the same processor, and
//! its guidance for self-modifying code is to write through a writable mapping and enter the
//! code only when it is no longer writable — the `RW → RX` transition `seal` performs before
//! any entry address exists here.
//!
//! The rules for generated code come from the plan: a block is one function taking a pointer
//! to the context struct, System V convention, returning nothing; it maps nothing, faults
//! nothing, executes no `DIV`, and writes nothing outside the struct but the host stack that a
//! `call`/`ret` pair needs for its return address. They bind the hand-written x86-64 snippets
//! of `selftest` and of the pool tests, and the emitter (`emit`, over the encodings in `x86`),
//! which writes the data-processing instructions of the covered list, and the branch that ends
//! a block, into a block that `native` runs over a context of its own. The checks that bite
//! there are the encoding sweep and the lockstep harness; one test runs emitted blocks under a
//! caller that checks that `r12` to `r15` and the direction flag come back as they went in and
//! that the bytes around the context are unchanged (`rbx`, `rbp` and `rsp` are not checked; the
//! emitter names none of them). No strategy runs an emitted block yet, so `TRANSLATES` is false.

/// The one host the translator will target. It has the pool, the writer, the emitter for the
/// data-processing instructions and the branches and the runner for one block, and no strategy
/// that chooses blocks and runs them, so nothing in a real run executes translated code and it
/// stays false.
#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
pub(crate) const TRANSLATES: bool = false;

/// Translated code will run on Linux x86-64 only, and this is not that host.
#[cfg(not(all(target_os = "linux", target_arch = "x86_64")))]
pub(crate) const TRANSLATES: bool = false;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
// The pool's first user outside its own tests is slice D's emitter and its sweep (plan 13
// D, plan 9.3); the first shipping user is slice E's strategy. Neither has landed yet, so
// the production build carries it unused by design. The exemption is `not(test)`: every
// test build still sees the full dead-code lint over the pool.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) mod pool;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[cfg_attr(not(test), allow(dead_code))]
mod x86;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[cfg_attr(not(test), allow(dead_code))]
mod emit;

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
#[cfg_attr(not(test), allow(dead_code))]
mod native;

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod sweep;

#[cfg(all(test, target_os = "linux", target_arch = "x86_64"))]
mod selftest;
