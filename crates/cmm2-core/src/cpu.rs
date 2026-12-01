//! The CPU: a thin wrapper around the zmu core, so nothing else depends on it. It runs the
//! firmware against the machine's `MemoryMap` and lets peripherals raise interrupts.

use std::cell::{Cell, RefCell, RefMut};
use std::fmt;
use std::rc::Rc;

use zmu_cortex_m::MaskState;
use zmu_cortex_m::Processor;
use zmu_cortex_m::bus::Bus;
use zmu_cortex_m::core::fault;
use zmu_cortex_m::core::fault::FaultTrapMode;
use zmu_cortex_m::core::register::{BaseReg, Reg};
use zmu_cortex_m::core::reset::Reset;
use zmu_cortex_m::core::thumb::ThumbCode;
use zmu_cortex_m::decoder::Decoder;
use zmu_cortex_m::executor::Executor;
use zmu_cortex_m::peripheral::nvic::NVIC;

use crate::clock::Clock;
use crate::ds3231::OffsetError;
use crate::firmware::{FLASH_BASE, FLASH_SIZE, Firmware};
use crate::flash_ops::{FlashOp, FlashOps};
use crate::irq::Irqs;
use crate::memory::MemoryMap;
use crate::peripheral::ResetCause;
use crate::profile::{CLOCK_SIZE, Profile, Region, VERSION_1_SIZE, WITH_DS3231_SIZE, regions_size};
use crate::settings::{self, Settings};

/// Cortex-M7 r1p1.
const CPUID: u32 = 0x411F_C271;

#[derive(Debug)]
pub enum CpuError {
    /// The core could not start from the vector table; carries its message.
    Reset(String),
}

impl fmt::Display for CpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CpuError::Reset(message) => write!(f, "CPU reset failed: {message}"),
        }
    }
}

impl std::error::Error for CpuError {}

/// Saved state that cannot be loaded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PersistentError {
    /// The firmware is not one whose settings layout I know.
    NoLayout(NoLayout),
    /// The wrong length.
    Size(PersistentSizeError),
    /// The DS3231's saved clock is too far from the host's.
    Offset(OffsetError),
}

impl fmt::Display for PersistentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PersistentError::NoLayout(none) => none.fmt(f),
            PersistentError::Size(size) => size.fmt(f),
            PersistentError::Offset(offset) => offset.fmt(f),
        }
    }
}

impl std::error::Error for PersistentError {}

impl From<OffsetError> for PersistentError {
    fn from(offset: OffsetError) -> PersistentError {
        PersistentError::Offset(offset)
    }
}

impl From<NoLayout> for PersistentError {
    fn from(none: NoLayout) -> PersistentError {
        PersistentError::NoLayout(none)
    }
}

/// The firmware has no profile, so there is no saying which flash the settings are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NoLayout;

impl fmt::Display for NoLayout {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "this firmware has no settings layout yet, so it cannot save or load settings (see \
             issue 82)"
        )
    }
}

impl std::error::Error for NoLayout {}

/// Saved state of the wrong length for the firmware's profile.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PersistentSizeError {
    pub got: usize,
    pub profile: &'static Profile,
}

impl fmt::Display for PersistentSizeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let size = self.profile.persistent_size();
        write!(
            f,
            "the saved flash and clock for firmware {} are {size} bytes, or {} with the \
             DS3231's state ({} from the first version that had it)",
            self.profile.name,
            self.profile.flash_size() + WITH_DS3231_SIZE,
            self.profile.flash_size() + VERSION_1_SIZE,
        )?;
        if let Some(old) = self.profile.old_regions() {
            write!(
                f,
                ", or those sizes less {} bytes from before the firmware's own block was kept",
                self.profile.flash_size() - regions_size(old)
            )?;
        }
        write!(f, ", not {}", self.got)?;
        if let Some(other) = self.profile.other_with_size(self.got) {
            write!(
                f,
                ": that is the size of a file for firmware {}, so it probably belongs to another \
                 release",
                other.name
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for PersistentSizeError {}

/// What stopped the CPU: the address of the instruction and the core's description.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fault {
    pub pc: u32,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Stop {
    InstructionLimit,
    /// The next instruction is at this address and has not run.
    Address(u32),
    Fault(Fault),
}

/// What runs the guest's instructions inside a run.
///
/// `Cpu::run_until` uses the interpreter, one instruction at a time, and that is the oracle the
/// rest of the emulator is checked against. A JIT implements this trait over the public `Cpu`
/// API: `run_block` translates and runs a block, and hands each instruction it has no
/// translation for back to `Cpu::step`. The M0 stub in `cmm2-jit` hands every instruction back.
pub trait ExecutionStrategy {
    /// Runs one block of the guest's code from the CPU's current state. Returns the fault that
    /// stopped it, if any, in the form `Cpu::step` returns it.
    ///
    /// A block runs at least one instruction, and must not run past `stop_at` or the run's
    /// remaining instruction count: the run loop checks both only between blocks, so a block that
    /// spanned one would stop the run late. The loop does not pass either value in, so only
    /// `Interpreter`, whose blocks are one instruction, keeps to this today; a strategy with
    /// longer blocks will need them passed in.
    fn run_block(&mut self, cpu: &mut Cpu) -> Option<Fault>;
}

/// The interpreter as a strategy: one instruction per block.
pub struct Interpreter;

impl ExecutionStrategy for Interpreter {
    fn run_block(&mut self, cpu: &mut Cpu) -> Option<Fault> {
        cpu.step()
    }
}

/// The core registers in the private peripheral bus (0xE000_0000 up to 0xE010_0000) that zmu
/// implements itself: the NVIC, SysTick, most of the SCB and a few debug registers. The core
/// asks the external bus first, so these must be turned down here to reach zmu's own code.
/// The rest of that range (the MPU, cache maintenance, ID registers and so on) goes to the map.
fn core_register(addr: u32) -> bool {
    matches!(addr,
        0xE000_0000..=0xE000_007C
        | 0xE000_1000 | 0xE000_1004 | 0xE000_1FB0
        | 0xE000_E004 | 0xE000_E008
        | 0xE000_E010..=0xE000_E01C
        | 0xE000_E100..=0xE000_E13C
        | 0xE000_E180..=0xE000_E1BC
        | 0xE000_E200..=0xE000_E23C
        | 0xE000_E280..=0xE000_E2BC
        | 0xE000_E300..=0xE000_E33C
        | 0xE000_E400..=0xE000_E5EC
        | 0xE000_ED00..=0xE000_ED3C
        | 0xE000_ED88
        | 0xE000_EDFC
        | 0xE000_EF00
        | 0xE000_EF34..=0xE000_EF48)
}

/// The memory map as the core's external bus. The core keeps the flash and the DTCM itself
/// and sends everything else here. Unmapped accesses are logged by the map, never faulted.
struct Bridge(Rc<RefCell<MemoryMap>>);

impl Bus for Bridge {
    fn read32(&mut self, addr: u32) -> Result<u32, fault::Fault> {
        Ok(self.0.borrow_mut().read32(addr))
    }

    fn read16(&self, addr: u32) -> Result<u16, fault::Fault> {
        Ok(self.0.borrow_mut().read16(addr))
    }

    fn read8(&self, addr: u32) -> Result<u8, fault::Fault> {
        Ok(self.0.borrow_mut().read8(addr))
    }

    fn write32(&mut self, addr: u32, value: u32) -> Result<(), fault::Fault> {
        self.0.borrow_mut().write32(addr, value);
        Ok(())
    }

    fn write16(&mut self, addr: u32, value: u16) -> Result<(), fault::Fault> {
        self.0.borrow_mut().write16(addr, value);
        Ok(())
    }

    fn write8(&mut self, addr: u32, value: u8) -> Result<(), fault::Fault> {
        self.0.borrow_mut().write8(addr, value);
        Ok(())
    }

    fn in_range(&self, addr: u32) -> bool {
        !core_register(addr)
    }
}

/// Starts the core from the vector table at the start of flash.
fn boot(processor: &mut Processor) -> Result<(), CpuError> {
    // Every reset, the guest's included, loads VTOR from the boot address.
    processor.boot_address = FLASH_BASE;
    processor
        .reset()
        .map_err(|fault| CpuError::Reset(fault.to_string()))?;
    processor.running = true;
    Ok(())
}

pub struct Cpu {
    processor: Processor,
    memory: Rc<RefCell<MemoryMap>>,
    irqs: Irqs,
    flash_ops: FlashOps,
    pc: Rc<Cell<u32>>,
    clock: Clock,
    resets: u32,
    profile: Option<&'static Profile>,
    /// The burned image, the baseline a v2 diff is taken against.
    image: Vec<u8>,
    image_hash: [u8; 32],
    /// Set once per run, by the front end's gate: only a board boot of an identified
    /// firmware gets it (issue 82).
    settings_v2: bool,
}

impl Cpu {
    /// Puts the firmware in flash and resets the core from its vector table.
    ///
    /// Faults stop the run and are not delivered to the guest. That is for bring-up, to see
    /// the first thing that goes wrong; the guest's own fault handlers do not run.
    pub fn new(firmware: &Firmware, memory: MemoryMap, irqs: Irqs) -> Result<Cpu, CpuError> {
        let pc = memory.pc_cell();
        let flash_ops = memory.flash_ops();
        let clock = memory.clock();
        let memory = Rc::new(RefCell::new(memory));

        let mut flash = vec![0xFF; FLASH_SIZE];
        flash[..firmware.image().len()].copy_from_slice(firmware.image());

        let mut processor = Processor::new();
        processor.flash_memory_at(FLASH_BASE, FLASH_SIZE, &flash);
        // Decoding the last halfword of flash reads past its end, so the cache is built
        // before the bus is attached, or that read would show up in the map's log.
        processor.cache_instructions();
        processor.device(Some(Box::new(Bridge(memory.clone()))));
        processor.fault_trap_mode(FaultTrapMode::all());
        processor.cpuid = CPUID;
        boot(&mut processor)?;

        Ok(Cpu {
            processor,
            memory,
            irqs,
            flash_ops,
            pc,
            clock,
            resets: 0,
            profile: firmware.profile(),
            image: firmware.image().to_vec(),
            image_hash: *firmware.sha256(),
            settings_v2: false,
        })
    }

    /// Executes one instruction, then hands any raised interrupts to the interrupt
    /// controller, which takes them when they are enabled. Returns the fault if the
    /// instruction caused one.
    pub fn step(&mut self) -> Option<Fault> {
        self.pc.set(self.processor.get_pc());
        // Before the instruction, so a register it reads sees the time at its start.
        self.clock.set(self.processor.cycle_count);
        if self.clock.take_due() {
            self.memory.borrow_mut().tick();
        }
        self.processor.step();
        // (A pending Reset exception would reset the core only, inside `step`, not the peripherals
        // and interrupt lines that `reset()` below does; nothing pends one.)
        if self.processor.system_reset_requested {
            self.reset();
        }
        if let Some(raised) = self.irqs.take() {
            for (index, bits) in raised.into_iter().enumerate() {
                self.processor.nvic_write_ispr(index, bits);
            }
        }
        if let Some(ops) = self.flash_ops.take() {
            self.apply(ops);
        }
        self.processor.take_pending_fault_trap().map(|trap| Fault {
            pc: trap.pc,
            description: trap.to_string(),
        })
    }

    /// Carries out the flash changes the controller asked for. They go through the core's own
    /// writes, which also refresh its decoded instructions.
    fn apply(&mut self, ops: Vec<FlashOp>) {
        for op in ops {
            match op {
                FlashOp::Erase { base, len } => {
                    for addr in (base..base + len).step_by(4) {
                        // The core only refuses addresses outside its flash.
                        let _ = self.processor.write32(addr, 0xFFFF_FFFF);
                    }
                }
            }
        }
    }

    /// Steps until `max_instructions` more have run, the next instruction is at `stop_at` (the
    /// Thumb bit is ignored) or a fault stops it. The interpreter runs every instruction.
    pub fn run_until(&mut self, max_instructions: u64, stop_at: Option<u32>) -> Stop {
        self.run_until_with(max_instructions, stop_at, &mut Interpreter)
    }

    /// The same, with the guest's code run by `strategy`. The run loop's own work does not
    /// change: its limit, `stop_at`, the lockup check and the trace are all still its, and every
    /// pass of the loop is one block of the strategy. The limit, `stop_at` and the lockup are
    /// checked between blocks, so a block must not pass `stop_at` or the remaining instruction
    /// count (see `ExecutionStrategy::run_block`).
    pub fn run_until_with(
        &mut self,
        max_instructions: u64,
        stop_at: Option<u32>,
        strategy: &mut dyn ExecutionStrategy,
    ) -> Stop {
        self.run_loop(max_instructions, stop_at, |_, _| {}, strategy)
    }

    pub fn run(&mut self, max_instructions: u64) -> Stop {
        self.run_until(max_instructions, None)
    }

    /// Like `run_until`, and calls `trace` with the address and disassembly of each instruction
    /// just before it runs. Only this method pays for the disassembly, and it runs on the
    /// interpreter.
    pub fn run_traced(
        &mut self,
        max_instructions: u64,
        stop_at: Option<u32>,
        mut trace: impl FnMut(u32, &str),
    ) -> Stop {
        self.run_loop(
            max_instructions,
            stop_at,
            |cpu, pc| {
                trace(pc, &cpu.describe_next());
            },
            &mut Interpreter,
        )
    }

    fn run_loop(
        &mut self,
        max_instructions: u64,
        stop_at: Option<u32>,
        mut before: impl FnMut(&mut Cpu, u32),
        strategy: &mut dyn ExecutionStrategy,
    ) -> Stop {
        let limit = self.instruction_count().saturating_add(max_instructions);
        while self.instruction_count() < limit {
            let pc = self.pc();
            // A locked-up core executes nothing, so the count would never reach the limit. An
            // exception that can preempt the lockup (an NMI at a lockup of priority -1, or a
            // reset) is stepped, which takes it; nothing in the machine pends one today.
            if self.is_locked_up() && !self.processor.lockup_can_end() {
                return Stop::Fault(Fault {
                    pc,
                    description: format!("core locked up (B1.5.15), fetching {pc:#010x}"),
                });
            }
            if stop_at.is_some_and(|addr| addr & !1 == pc & !1) {
                return Stop::Address(pc);
            }
            before(self, pc);
            if let Some(fault) = strategy.run_block(self) {
                return Stop::Fault(fault);
            }
        }
        Stop::InstructionLimit
    }

    /// The disassembly of the instruction at the pc. Fetching goes through the memory map like
    /// the core's own fetch does, so a pc outside flash is logged there as an access.
    pub fn describe_next(&mut self) -> String {
        let pc = self.pc();
        match self.processor.fetch_code(pc) {
            Ok(ThumbCode::Undefined) => "undefined".to_string(),
            Ok(code) => self.processor.decode(code).to_string(),
            Err(_) => "fetch fault".to_string(),
        }
    }

    /// Whether the core is locked up (B1.5.15): it executes nothing, and a run stops at once with
    /// a fault. A reset leaves it, and so does an NMI pended at a lockup of priority -1, which a
    /// run steps in.
    pub fn is_locked_up(&self) -> bool {
        self.processor.is_locked_up()
    }

    /// The address of the next instruction.
    pub fn pc(&mut self) -> u32 {
        self.processor.get_pc()
    }

    /// The stack pointer in use: the main stack pointer, or the process stack pointer when
    /// the guest has switched to it.
    pub fn sp(&self) -> u32 {
        self.processor.get_r(Reg::SP)
    }

    /// Register `n` from 0 to 15. Register 15 reads as the architecture defines it: 4 ahead
    /// of the instruction.
    pub fn reg(&self, n: usize) -> u32 {
        assert!(n < 16, "there is no register {n}");
        self.processor.get_r(Reg::from(n as u8))
    }

    pub fn instruction_count(&self) -> u64 {
        self.processor.instruction_count
    }

    /// An estimate of the core's clock cycles.
    pub fn cycle_count(&self) -> u64 {
        self.processor.cycle_count
    }

    /// The interrupt masks, the CONTROL bits and the execution mode, as `Processor::mask_state`
    /// reports them. This is the view the lockstep harness compares, and a test that reads it
    /// after a run is reading the same byte.
    pub fn mask_state(&self) -> MaskState {
        self.processor.mask_state()
    }

    /// Reads a word as the core would: flash and DTCM are the core's own, the rest comes from
    /// the machine, where reading a peripheral has that peripheral's read side effects. It is
    /// 0 where the core refuses the address.
    pub fn read32(&mut self, addr: u32) -> u32 {
        self.processor.read32(addr).unwrap_or(0)
    }

    /// How many system resets have happened since the CPU was made.
    pub fn resets(&self) -> u32 {
        self.resets
    }

    /// Resets the machine as a system reset does: the core restarts from the vector table,
    /// the peripherals go back to their reset state and anything they had raised or queued is
    /// dropped. Flash and RAM keep their contents, and time keeps running.
    pub fn reset(&mut self) {
        // The peripherals that restart their clocks read the time as it is now.
        self.clock.set(self.processor.cycle_count);
        self.memory
            .borrow_mut()
            .reset_peripherals(ResetCause::Software);
        self.irqs.clear();
        self.flash_ops.clear();
        boot(&mut self.processor).expect("the vector table is in flash, which always reads");
        self.resets += 1;
    }

    /// What the firmware in this machine keeps in flash, if it is one I know.
    pub fn profile(&self) -> Option<&'static Profile> {
        self.profile
    }

    /// The burned image, the baseline of every v2 diff and the thing the header's hash is
    /// of. The machine's flash reads this, then FF, until the guest or a settings file
    /// changes a row.
    pub fn image(&self) -> &[u8] {
        &self.image
    }

    /// Whether this machine saves and loads the v2 settings format. The front end's gate
    /// sets it (`use_settings_v2`); everything else keeps the raw layout of before.
    pub fn settings_v2(&self) -> bool {
        self.settings_v2
    }

    /// Switches this machine to the v2 settings format, for a board boot of a firmware
    /// `Profile::identify` recognised: the front end's gate (`machine.rs`) is its only
    /// caller. A firmware with no profile can have no v2 file, which a debug build asserts.
    pub fn use_settings_v2(&mut self) {
        debug_assert!(self.profile.is_some(), "only a profiled firmware runs v2");
        self.settings_v2 = true;
    }

    /// The machine's persistent state as a v2 file: the profile's regions walked row by row,
    /// with only the rows that differ from the baseline (the image, then FF past its end)
    /// written as entries, then the clock and the DS3231's tail and the CRC-32. Refused for
    /// a firmware with no profile.
    pub fn save_settings(&mut self) -> Result<Vec<u8>, NoLayout> {
        let profile = self.profile.ok_or(NoLayout)?;
        let entries = self.diff_entries(profile);
        let (clock, ds3231) = {
            let memory = self.memory.borrow();
            (memory.rtc().calendar(), memory.ds3231().saved())
        };
        Ok(settings::encode(
            &self.image,
            &self.image_hash,
            &Settings {
                entries,
                clock,
                ds3231,
            },
        ))
    }

    /// Applies what `settings::decode_v2` read: the DS3231's state (a file without one leaves the
    /// chip as it was made), the entries over the flash the image filled, and the clock. The
    /// entries are whole rows inside the profile's regions, which the v2 load path only reaches
    /// after `decode_v2` has checked them. The chip comes first because its range check is the
    /// only step here that can refuse: a file refused has nothing applied, and the run that
    /// refuses it saves nothing.
    pub fn load_settings(&mut self, settings: &Settings) -> Result<(), OffsetError> {
        // The chip's own check is taken before any write. `Ds3231Slot::load` checks the offset
        // before it touches the chip, so a refusal leaves the chip as it was as well.
        let chip = self.memory.borrow().ds3231();
        match settings.ds3231 {
            None => chip.load_new(),
            Some(state) => chip.load(state)?,
        }
        // Nothing after the refusal can fail: the rows lie inside the regions `decode_v2` has
        // checked, and the clock is two words.
        for (addr, bytes) in &settings.entries {
            let (words, _) = bytes.as_chunks::<4>();
            for (word, value) in words.iter().enumerate() {
                self.processor
                    .write32(addr + 4 * word as u32, u32::from_le_bytes(*value))
                    .expect("a region is inside the core's flash");
            }
        }
        self.memory.borrow().rtc().set_calendar(settings.clock);
        Ok(())
    }

    /// The profile's regions as entries: every 32-byte row that differs from the baseline,
    /// with contiguous changed rows merged into one entry.
    fn diff_entries(&mut self, profile: &Profile) -> Vec<(u32, Vec<u8>)> {
        let mut entries: Vec<(u32, Vec<u8>)> = Vec::new();
        for &Region { addr, len } in profile.regions {
            let mut run: Option<(u32, Vec<u8>)> = None;
            for row in (addr..addr + len).step_by(settings::ROW) {
                if self.row_differs(row) {
                    match &mut run {
                        Some((_, bytes)) => bytes.extend(self.row_bytes(row)),
                        None => run = Some((row, self.row_bytes(row))),
                    }
                } else if let Some(entry) = run.take() {
                    entries.push(entry);
                }
            }
            if let Some(entry) = run {
                entries.push(entry);
            }
        }
        entries
    }

    fn row_bytes(&mut self, addr: u32) -> Vec<u8> {
        let mut bytes = Vec::with_capacity(settings::ROW);
        for at in (addr..addr + settings::ROW as u32).step_by(4) {
            bytes.extend(self.read32(at).to_le_bytes());
        }
        bytes
    }

    fn row_differs(&mut self, addr: u32) -> bool {
        for off in (0..settings::ROW as u32).step_by(4) {
            let want = settings::baseline_word(&self.image, addr + off);
            if self.read32(addr + off) != want {
                return true;
            }
        }
        false
    }

    /// What the machine keeps with the power off: the regions of flash that the firmware's
    /// profile names, as the guest has left them, then the clock's time and date. The rest of
    /// the firmware is not part of it. Refused for a firmware with no profile.
    pub fn persistent(&mut self) -> Result<Vec<u8>, NoLayout> {
        let profile = self.profile.ok_or(NoLayout)?;
        let mut bytes = Vec::with_capacity(profile.persistent_size());
        for region in profile.regions {
            for addr in (region.addr..region.addr + region.len).step_by(4) {
                bytes.extend(self.read32(addr).to_le_bytes());
            }
        }
        // Straight from the clock, not over the bus, so that a trace of the peripherals does
        // not log the reads.
        let memory = self.memory.borrow();
        for word in memory.rtc().calendar() {
            bytes.extend(word.to_le_bytes());
        }
        // The DS3231's, if it is not as it was made, which keeps the file the size it was before
        // for a board whose clock was never set.
        bytes.extend(memory.ds3231().saved().into_iter().flatten());
        Ok(bytes)
    }

    /// Restores what `persistent` gave out, for the same firmware: a file made by another
    /// release is the wrong size, or at worst the wrong flash, and nothing says which. The
    /// rest of the firmware is not touched. State saved without the DS3231's leaves it as it
    /// was made, and the state of the first version with a DS3231 is converted. Nothing is
    /// loaded if it is refused.
    ///
    /// A file from before the profile's first region was kept (a b5 file without its 32-byte
    /// block) gets zeros there, as the firmware writes them itself on its first run: left as
    /// the image has it (FF) the firmware would take its first-start path and lose its
    /// function keys and program. A file from a run that stopped before the firmware wrote the
    /// block has nothing to find there, and would skip that path; I accept that. A new file cut
    /// to exactly an old size cannot be told from an old one.
    pub fn load_persistent(&mut self, bytes: &[u8]) -> Result<(), PersistentError> {
        let profile = self.profile.ok_or(NoLayout)?;
        let regions = profile
            .regions_for(bytes.len())
            .ok_or(PersistentSizeError {
                got: bytes.len(),
                profile,
            })
            .map_err(PersistentError::Size)?;
        let flash_len = regions_size(regions);
        let (flash, rest) = bytes.split_at(flash_len);
        let ds3231 = self.memory.borrow().ds3231();
        match rest.len() {
            CLOCK_SIZE => ds3231.load_new(),
            VERSION_1_SIZE => ds3231.load_v1(i64::from_le_bytes(
                rest[CLOCK_SIZE..].try_into().expect("eight bytes"),
            ))?,
            _ => ds3231.load(rest[CLOCK_SIZE..].try_into().expect("the state's size"))?,
        }
        let missing = &profile.regions[..profile.regions.len() - regions.len()];
        for &Region { addr, len } in missing {
            for at in (addr..addr + len).step_by(4) {
                self.processor
                    .write32(at, 0)
                    .expect("a region is inside the core's flash");
            }
        }
        let mut words = flash.as_chunks::<4>().0.iter();
        for &Region { addr, len } in regions {
            for at in (addr..addr + len).step_by(4) {
                let word = words.next().expect("the regions add up to the flash bytes");
                self.processor
                    .write32(at, u32::from_le_bytes(*word))
                    .expect("a region is inside the core's flash");
            }
        }
        let (words, _) = rest[..CLOCK_SIZE].as_chunks::<4>();
        let calendar = [words[0], words[1]].map(u32::from_le_bytes);
        self.memory.borrow().rtc().set_calendar(calendar);
        Ok(())
    }

    pub fn memory(&self) -> RefMut<'_, MemoryMap> {
        self.memory.borrow_mut()
    }

    /// The core itself, for the lockstep harness, which compares its state and, in its tests,
    /// perturbs it.
    pub(crate) fn processor(&self) -> &Processor {
        &self.processor
    }

    pub(crate) fn processor_mut(&mut self) -> &mut Processor {
        &mut self.processor
    }

    pub fn irqs(&self) -> Irqs {
        self.irqs.clone()
    }
}

#[cfg(test)]
mod tests;
