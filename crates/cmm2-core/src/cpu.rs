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
use zmu_cortex_m::core::instruction::Instruction;
use zmu_cortex_m::core::register::{BaseReg, Reg};
use zmu_cortex_m::core::reset::Reset;
use zmu_cortex_m::core::thumb::ThumbCode;
use zmu_cortex_m::decoder::Decoder;
use zmu_cortex_m::decoder::is_thumb32;
use zmu_cortex_m::executor::Executor;
use zmu_cortex_m::peripheral::nvic::NVIC;

use crate::clock::Clock;
use crate::data_side::DataSide;
use crate::ds3231::OffsetError;
use crate::firmware::{FLASH_BASE, FLASH_SIZE, Firmware};
use crate::flash_ops::{FlashOp, FlashOps};
use crate::irq::Irqs;
use crate::memory::{DTCM_BASE, DTCM_SIZE, MemoryMap};
use crate::peripheral::ResetCause;
use crate::profile::{CLOCK_SIZE, Profile, Region, VERSION_1_SIZE, WITH_DS3231_SIZE, regions_size};
use crate::settings::{self, Settings};

mod branches;
pub use branches::{BranchCondition, BranchKind, BranchOperands};
mod operands;
pub use operands::{CarryOut, DataOp, DataOperands, ImmShift, Operand, ShiftKind};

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

/// The facts section 4 of the M1 plan checks at block entry, in one read of the machine. A
/// translated block runs only if every one of them says it may; anything else is the
/// interpreter. The handler-mode fact is not stored here twice: it is the same byte the
/// harness compares, `Cpu::mask_state`'s.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuardFacts {
    /// The IT state; translated code runs only while it is zero (plan section 7).
    pub it_state: u8,
    /// Exceptions pended in the core's controller.
    pub pending_exception_count: u32,
    /// An interrupt line waiting to be handed to the controller by the next `step`.
    pub irq_line_waiting: bool,
    /// A `wfi` has put the core to sleep.
    pub sleeping: bool,
    /// The core is locked up (B1.5.15); it executes nothing.
    pub locked_up: bool,
    /// Handler mode, read from `Processor::mask_state`; a block naming BX or BLX register is
    /// native only in thread mode (plan section 4).
    pub handler_mode: bool,
    /// Cycles until a running SysTick reaches zero; `None` while it is stopped, `Some(0)` at
    /// an expiry.
    pub cycles_to_systick_expiry: Option<u64>,
    /// The cycle of the earliest device wake asked for.
    pub next_wake: Option<u64>,
    /// The code-change counter, as `Cpu::code_generation` reads it.
    pub generation: u64,
}

/// The state a translated block is handed a copy of: the registers and the condition flags,
/// plus the guard facts as they stood at entry. The generated code touches nothing but this
/// context, and `Cpu::block_exit` writes it back in one place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BlockContext {
    /// r0-r12, in order.
    pub r: [u32; 13],
    /// The stack pointer of the bank in use at entry.
    pub sp: u32,
    /// The link register.
    pub lr: u32,
    /// The address of the block's first instruction; the block writes the address of the
    /// instruction that follows it.
    pub pc: u32,
    /// The condition flags, as xPSR holds them in bits 31..28: `block_exit` rewrites exactly
    /// these four. Every xPSR bit at or below 27 stays where the machine left it.
    pub n: bool,
    pub z: bool,
    pub c: bool,
    pub v: bool,
    /// The facts the guard judged at entry, carried along for the block's own use.
    pub guard: GuardFacts,
}

/// One instruction that `Cpu::plan_block` fetched and decoded: the core's decoded form behind
/// a private newtype. The field is private, with no accessor and no conversion to or from it,
/// so the walk hands the JIT a descriptor to classify against and its text, not the core's own
/// enum, and the public surface names no foreign type. Its text is the disassembly.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuestInstr(Instruction);

impl fmt::Display for GuestInstr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// What kind of operation a decoded instruction is, in the core's own words, as far as the
/// block builder's vocabulary reaches. This names operations, not coverage: the covered
/// list (plan section 5), the cycle table (section 6) and the block rules (section 4)
/// live in the builder, and the core
/// decides nothing about what may be translated. `Other` is every operation the vocabulary
/// does not name — loads and stores, the multiplies and divides, PUSH/POP, MSR/MRS/CPS, IT,
/// the hints other than NOP, the FP and DSP families, UDF, and anything a future decoder
/// addition produces.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InstrOp {
    /// MOV, in any decoded form (T3 MOVW decodes to the immediate form).
    Mov,
    /// MVN. The T16 NOT/MVNS encoding decodes here too (measured: 0x43C0 → MVN_reg).
    Mvn,
    /// ADD, including the SP-named form.
    Add,
    /// SUB, in any decoded form, including the SP-immediate form (`sub SP, #imm`).
    Sub,
    /// RSB, which is also how NEG decodes.
    Rsb,
    /// ADC.
    Adc,
    /// SBC.
    Sbc,
    /// AND.
    And,
    /// ORR.
    Orr,
    /// EOR.
    Eor,
    /// BIC.
    Bic,
    /// ORN.
    Orn,
    /// TST.
    Tst,
    /// TEQ.
    Teq,
    /// CMP.
    Cmp,
    /// CMN.
    Cmn,
    /// A shift or rotate as its own instruction: LSL, LSR, ASR or ROR, register or
    /// immediate form. RRX is not in this vocabulary and reads as `Other`.
    Shift,
    /// MOVT.
    Movt,
    /// NOP.
    Nop,
    /// An unconditional branch: B (T16) or B.W.
    Branch,
    /// A conditional branch: B<cond> (T16) or its B.W form.
    BranchCond,
    /// BL. This fork has no pattern for the BLX-immediate encoding: measured,
    /// `decode_32(0xF000_E802)` yields `UDF`, so that encoding reaches [`InstrOp::Other`].
    BranchLink,
    /// BX.
    BranchExchange,
    /// BLX register.
    BranchLinkRegister,
    /// CBZ.
    CompareZero,
    /// CBNZ.
    CompareNonZero,
    /// Everything the vocabulary does not name.
    Other,
}

/// The block builder's view of one decoded instruction: the operation it is, and whether
/// any register operand names SP or PC. The SP/PC fact is an operand fact, not a coverage
/// decision: section 5 of the M1 plan uses it to keep every SP- and PC-naming
/// data-processing form off the covered list, and the builder uses it to refuse the
/// `bx`/`blx` forms whose target register is SP or PC (reasons on the builder's branch
/// arm). `B`, `B<cond>` and `BL` target an immediate and bind no register; `CBZ` and
/// `CBNZ` name their Rn through a 3-bit field (R0-R7 only, cbz.rs:8), so no form of
/// theirs can name SP or PC; NOP names none. A wider compare-and-branch form reaching
/// `GuestInstr::shape` would have to add its `rn` to this fact.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstrShape {
    /// Which operation this is.
    pub op: InstrOp,
    /// Whether an operand register — a data-form operand, or the target register a `bx`
    /// or `blx` branches to — is SP or PC.
    pub names_sp_or_pc: bool,
}

/// Whether any of these operand registers is SP or PC.
fn names_sp_or_pc(regs: &[Reg]) -> bool {
    regs.iter().any(|r| matches!(r, Reg::SP | Reg::PC))
}

impl GuestInstr {
    /// The operation and SP/PC operand fact of this instruction.
    pub fn shape(&self) -> InstrShape {
        use Instruction::*;
        // The data forms bind the operand registers the SP/PC fact reads; `ADD_sp_reg`
        // names SP by construction ("add rd, SP, rm"), so its list carries SP whatever
        // rd and rm hold. BX and BLX bind the register they branch to: the fact is the
        // same operand fact, and the builder decides what a naming branch means. `B`,
        // `B<cond>` and `BL` target an immediate and bind no register. `CBZ`/`CBNZ` bind
        // nothing here because their T1 form names Rn through a 3-bit field (R0-R7 only,
        // cbz.rs:8), so it can never be SP or PC; a wider compare-and-branch form would
        // have to bind its `rn`. NOP names no register.
        let (op, regs): (InstrOp, &[Reg]) = match &self.0 {
            MOV_reg { params, .. } => (InstrOp::Mov, &[params.rd, params.rm]),
            MOV_imm { params, .. } => (InstrOp::Mov, &[params.rd]),
            MVN_reg { params, .. } => (InstrOp::Mvn, &[params.rd, params.rm]),
            MVN_imm { params, .. } => (InstrOp::Mvn, &[params.rd]),
            ADD_reg { params, .. } => (InstrOp::Add, &[params.rd, params.rn, params.rm]),
            ADD_imm { params, .. } => (InstrOp::Add, &[params.rd, params.rn]),
            ADD_sp_reg { .. } => (InstrOp::Add, &[Reg::SP]),
            SUB_reg { params, .. } => (InstrOp::Sub, &[params.rd, params.rn, params.rm]),
            SUB_imm { params, .. } => (InstrOp::Sub, &[params.rd, params.rn]),
            RSB_reg { params, .. } => (InstrOp::Rsb, &[params.rd, params.rn, params.rm]),
            RSB_imm { params, .. } => (InstrOp::Rsb, &[params.rd, params.rn]),
            ADC_reg { params, .. } => (InstrOp::Adc, &[params.rd, params.rn, params.rm]),
            ADC_imm { params, .. } => (InstrOp::Adc, &[params.rd, params.rn]),
            SBC_reg { params, .. } => (InstrOp::Sbc, &[params.rd, params.rn, params.rm]),
            SBC_imm { params, .. } => (InstrOp::Sbc, &[params.rd, params.rn]),
            AND_reg { params, .. } => (InstrOp::And, &[params.rd, params.rn, params.rm]),
            AND_imm { params, .. } => (InstrOp::And, &[params.rd, params.rn]),
            ORR_reg { params, .. } => (InstrOp::Orr, &[params.rd, params.rn, params.rm]),
            ORR_imm { params, .. } => (InstrOp::Orr, &[params.rd, params.rn]),
            EOR_reg { params, .. } => (InstrOp::Eor, &[params.rd, params.rn, params.rm]),
            EOR_imm { params, .. } => (InstrOp::Eor, &[params.rd, params.rn]),
            BIC_reg { params, .. } => (InstrOp::Bic, &[params.rd, params.rn, params.rm]),
            BIC_imm { params, .. } => (InstrOp::Bic, &[params.rd, params.rn]),
            ORN_reg { params, .. } => (InstrOp::Orn, &[params.rd, params.rn, params.rm]),
            ORN_imm { params, .. } => (InstrOp::Orn, &[params.rd, params.rn]),
            TST_reg { params, .. } => (InstrOp::Tst, &[params.rn, params.rm]),
            TST_imm { params, .. } => (InstrOp::Tst, &[params.rn]),
            TEQ_reg { params, .. } => (InstrOp::Teq, &[params.rn, params.rm]),
            TEQ_imm { params, .. } => (InstrOp::Teq, &[params.rn]),
            CMP_reg { params, .. } => (InstrOp::Cmp, &[params.rn, params.rm]),
            CMP_imm { params, .. } => (InstrOp::Cmp, &[params.r]),
            CMN_reg { params, .. } => (InstrOp::Cmn, &[params.rn, params.rm]),
            CMN_imm { params, .. } => (InstrOp::Cmn, &[params.r]),
            LSL_imm { params, .. } => (InstrOp::Shift, &[params.rd, params.rm]),
            LSR_imm { params, .. } => (InstrOp::Shift, &[params.rd, params.rm]),
            ASR_imm { params, .. } => (InstrOp::Shift, &[params.rd, params.rm]),
            ROR_imm { params, .. } => (InstrOp::Shift, &[params.rd, params.rm]),
            LSL_reg { params, .. } => (InstrOp::Shift, &[params.rd, params.rn, params.rm]),
            LSR_reg { params, .. } => (InstrOp::Shift, &[params.rd, params.rn, params.rm]),
            ASR_reg { params, .. } => (InstrOp::Shift, &[params.rd, params.rn, params.rm]),
            ROR_reg { params, .. } => (InstrOp::Shift, &[params.rd, params.rn, params.rm]),
            MOVT { params, .. } => (InstrOp::Movt, &[params.rd]),
            NOP { .. } => (InstrOp::Nop, &[]),
            B_t24 { .. } => (InstrOp::Branch, &[]),
            B_t13 { .. } => (InstrOp::BranchCond, &[]),
            BL { .. } => (InstrOp::BranchLink, &[]),
            BX { rm } => (InstrOp::BranchExchange, &[*rm]),
            BLX { rm } => (InstrOp::BranchLinkRegister, &[*rm]),
            CBZ { .. } => (InstrOp::CompareZero, &[]),
            CBNZ { .. } => (InstrOp::CompareNonZero, &[]),
            _ => (InstrOp::Other, &[]),
        };
        InstrShape {
            op,
            names_sp_or_pc: names_sp_or_pc(regs),
        }
    }
}

/// What a `Cpu::plan_block` walk came to: the instructions it fetched and decoded, in order,
/// and why it stopped.
#[derive(Debug, PartialEq)]
pub struct BlockPlan {
    /// Fetched and decoded instructions in order, each with its address.
    pub code: Vec<(u32, GuestInstr)>,
    /// Why the walk stopped.
    pub stop: PlanStop,
    /// The address after the last instruction in `code`.
    pub next: u32,
}

/// Why a `Cpu::plan_block` walk stopped.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanStop {
    /// Reached the cap; the block is complete.
    Cap,
    /// This halfword is not flash or a RAM region — a device window, unmapped space, or the
    /// DTCM. No read was issued at or past this address, so the device and unmapped logs are
    /// untouched, and no instruction containing this halfword is in the plan.
    Refused { addr: u32, window: PlanWindow },
}

/// The ground a refused fetch would have landed in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PlanWindow {
    /// A peripheral window the map holds, or a core register the core answers itself.
    Device,
    /// Space that no window and no region holds.
    Unmapped,
    /// The core's own DTCM. A fetch there reads cleanly, but section 8 of the M1 plan keeps
    /// DTCM blocks out of every cache, because no counter witnesses stores to that window.
    Dtcm,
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
    /// A block runs at least one instruction, and must not run past `stop_at` or `budget`, the
    /// run's remaining instruction count: the run loop checks both only between blocks, so a
    /// block that spanned one would stop the run late. The loop passes both in — `budget` is at
    /// least one, because the loop does not ask for a block once the run has its instructions —
    /// so a strategy with longer blocks can stop at either. `Interpreter`, whose blocks are one
    /// instruction, keeps to both whatever they are.
    fn run_block(&mut self, cpu: &mut Cpu, budget: u64, stop_at: Option<u32>) -> Option<Fault>;
}

/// The interpreter as a strategy: one instruction per block.
pub struct Interpreter;

impl ExecutionStrategy for Interpreter {
    fn run_block(&mut self, cpu: &mut Cpu, _budget: u64, _stop_at: Option<u32>) -> Option<Fault> {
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
/// and sends everything else here. Unmapped accesses are logged by the map, never faulted. The
/// core tells it of each data access of the memories that are not its own too, and of CCR, which
/// go to the map's data side.
struct Bridge(Rc<RefCell<MemoryMap>>, DataSide);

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

    fn code_written(&mut self, addr: u32, len: u32) {
        self.0.borrow_mut().flash_written(addr, len);
    }

    fn data_access(&mut self, addr: u32, bytes: u32, write: bool, now: u64, nth: u32) -> u32 {
        self.1.access(addr, bytes, write, now, nth)
    }

    fn ccr_written(&mut self, ccr: u32) {
        self.1.set_ccr(ccr);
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
        let data_side = memory.data_side();
        let memory = Rc::new(RefCell::new(memory));

        let mut flash = vec![0xFF; FLASH_SIZE];
        flash[..firmware.image().len()].copy_from_slice(firmware.image());

        let mut processor = Processor::new();
        processor.flash_memory_at(FLASH_BASE, FLASH_SIZE, &flash);
        // Decoding the last halfword of flash reads past its end, so the cache is built
        // before the bus is attached, or that read would show up in the map's log.
        processor.cache_instructions();
        processor.device(Some(Box::new(Bridge(memory.clone(), data_side))));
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
    /// writes, which also refresh its decoded instructions and test the flash's marks.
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
    /// checked between blocks, and the remaining instruction count and `stop_at` are handed to
    /// each block as well, because a block of a longer strategy must not pass them (see
    /// `ExecutionStrategy::run_block`).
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
            if let Some(fault) = strategy.run_block(self, limit - self.instruction_count(), stop_at)
            {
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

    /// The code-change counter a block cache compares: the map's count of writes to marked
    /// granules of RAM and flash. It only grows, and a cached block whose bytes were marked with
    /// `MemoryMap::mark_code` is current while it stays. The map's `take_changed_granules` says
    /// which granules changed; a reader of that list must follow the rule given there. Every
    /// write that can change a byte a cached block was built from reaches the map: a store to
    /// RAM goes through it, and the core tells it of each write to the flash (a guest store, an
    /// FMC erase, `load_settings` or `load_persistent`). Stores into the DTCM do not, because
    /// `plan_block` refuses DTCM blocks and no cached code there can go stale.
    pub fn code_generation(&self) -> u64 {
        self.memory.borrow().generation()
    }

    /// The IT state of the instruction stream, as `Processor::get_itstate` reports it. The
    /// guard runs translated code only while this is zero (section 7 of the M1 plan).
    pub fn it_state(&self) -> u8 {
        self.processor.get_itstate()
    }

    /// How many exceptions are pended in the core's controller. The guard runs a translated
    /// block only while this is zero: the interpreter takes a pended exception at instruction
    /// granularity, and a native block checks nothing inside itself.
    pub fn pending_exception_count(&self) -> u32 {
        self.processor.pending_exception_count
    }

    /// EPSR.T, the Thumb state bit. A native block runs only while it is set: on the chip it is
    /// always set while code runs, but this core goes on running with it clear after a branch to
    /// an even address, and a translated branch to an odd address would leave it clear where the
    /// interpreter sets it.
    pub fn epsr_t(&self) -> bool {
        self.processor.psr.value >> 24 & 1 == 1
    }

    /// Whether an interrupt line is waiting to be handed to the interrupt controller by the
    /// next `step`. Nothing is pending there once it has been handed on; `pending_exception_count`
    /// then counts what the controller holds.
    pub fn irq_line_waiting(&self) -> bool {
        self.irqs.waiting()
    }

    /// Whether a `wfi` has put the core to sleep. The guard runs no translated block while it
    /// does: a sleeping step is the interpreter's, and a wake lands at instruction
    /// granularity there.
    pub fn is_sleeping(&self) -> bool {
        self.processor.sleeping
    }

    /// The cycles until the running SysTick counter reaches zero, or `None` while the counter
    /// is stopped. Reaching zero sets COUNTFLAG whether or not TICKINT is set, and the harness
    /// compares SysTick's registers, so a native block must end before it. A counter at zero —
    /// with any reload — reads zero here: the guard refuses, which is the safe direction a
    /// wayward count can only ever take.
    pub fn cycles_to_systick_expiry(&self) -> Option<u64> {
        if self.processor.syst_csr & 1 == 0 {
            return None;
        }
        Some(u64::from(self.processor.syst_cvr))
    }

    /// The cycle of the earliest device wake asked for, or `None` while nothing has. A native
    /// block must end before it: `take_due` ticks the memory at instruction granularity on the
    /// interpreter, and a tick that could fall inside a block has nothing to land on there.
    /// Guard arithmetic measures the wait from `Cpu::cycle_count`, the core's own count;
    /// `Clock::now` is set before each instruction and lags that by up to one instruction.
    pub fn next_wake(&self) -> Option<u64> {
        self.clock.next_wake()
    }

    /// The guard facts, every one read the same way its individual view reads it.
    fn guard_facts(&self) -> GuardFacts {
        GuardFacts {
            it_state: self.it_state(),
            pending_exception_count: self.pending_exception_count(),
            irq_line_waiting: self.irq_line_waiting(),
            sleeping: self.is_sleeping(),
            locked_up: self.is_locked_up(),
            handler_mode: self.mask_state().handler_mode,
            cycles_to_systick_expiry: self.cycles_to_systick_expiry(),
            next_wake: self.next_wake(),
            generation: self.code_generation(),
        }
    }

    /// Copies the machine's block-visible state out for a translated block: the registers, the
    /// banked stack pointer, the link register, the pc, the condition flags, and the facts the
    /// guard has to have judged before the block ran. Nothing here executes or charges; the
    /// block's own work happens on the returned context.
    pub fn block_enter(&mut self) -> BlockContext {
        let psr = self.processor.psr.value;
        let context = BlockContext {
            r: self.processor.r0_12,
            sp: self.processor.get_r(Reg::SP),
            lr: self.processor.lr,
            pc: self.processor.get_pc(),
            n: psr >> 31 & 1 == 1,
            z: psr >> 30 & 1 == 1,
            c: psr >> 29 & 1 == 1,
            v: psr >> 28 & 1 == 1,
            guard: self.guard_facts(),
        };
        debug_assert_eq!(
            context.guard.it_state, 0,
            "the guard never starts a block inside an IT block"
        );
        context
    }

    /// Ends a translated block: writes the context back, adds `instructions` to the
    /// instruction count, charges `cycles` through the closed-form catch-up that M0 proved
    /// equal to the per-cycle loop, and refreshes the pc cell and the clock. `Cpu::step`
    /// sets both before each instruction, so a finished run leaves the clock at the start
    /// of its last one; here the clock takes the cycle the block ended on, which is where
    /// `step` would set it before the next instruction. It writes back only what a block can
    /// change: r0-r12, the SP bank in use, LR, the pc, and the four condition flags — masks,
    /// CONTROL, the mode and every xPSR bit at or below 27 belong to the interpreter's
    /// instructions, none of which a covered block contains. A block naming BX or BLX
    /// register owns the T-bit effect of its branch: the context carries no T bit, and it
    /// carries no exception-return fault state.
    ///
    /// The block is over when this returns: an interrupt line that fired during it, a flash
    /// operation queued before it, and any due device tick are the next `step`'s, exactly as
    /// they would be after an interpreter block, because the guard let nothing of the kind
    /// come due inside the block.
    pub fn block_exit(&mut self, context: BlockContext, instructions: u64, cycles: u32) {
        self.processor.r0_12 = context.r;
        // The banked write lands in the bank CONTROL.SPSEL has in use at exit. A covered
        // block contains nothing that changes CONTROL — MSR and CPS writes belong to M2 —
        // so for a real block this is the bank `block_enter` read. No assert pins that
        // equality: `block_exit_writes_the_stack_pointer_to_the_bank_now_in_use` switches
        // the bank between the two calls on purpose, to show the write follows the bank in
        // use rather than one fixed bank.
        self.processor.set_r(Reg::SP, context.sp);
        self.processor.lr = context.lr;
        self.processor.set_pc(context.pc);
        let flags = u32::from(context.n) << 31
            | u32::from(context.z) << 30
            | u32::from(context.c) << 29
            | u32::from(context.v) << 28;
        self.processor.psr.value = self.processor.psr.value & !0xF000_0000 | flags;
        self.processor.instruction_count += instructions;
        self.processor.catch_up_counters(cycles);
        self.pc.set(context.pc);
        self.clock.set(self.processor.cycle_count);
    }

    /// Fetches and decodes up to `max` instructions from the pc without executing anything:
    /// the walk the block builder in `cmm2-jit` reads through this `Cpu` boundary, since the
    /// core's own decoder stays behind it. Each halfword's address is checked against the map
    /// and against the core's own windows before its read is issued, so a fetch that would
    /// trace to a device, record as unmapped, or disturb a core register ends the walk
    /// instead — refused, and never half-fetched. Clean ground is the flash and the
    /// `MemoryMap`'s RAM regions; the DTCM is refused although it reads cleanly, for the
    /// staleness reason in section 8 of the M1 plan.
    pub fn plan_block(&mut self, max: usize) -> BlockPlan {
        let mut code = Vec::new();
        let mut addr = self.processor.get_pc();
        while code.len() < max {
            if let Err(window) = self.fetch_clean(addr) {
                return BlockPlan {
                    code,
                    stop: PlanStop::Refused { addr, window },
                    next: addr,
                };
            }
            let low = self.fetch_half(addr);
            let (code_word, size) = if is_thumb32(low) {
                let next = addr.wrapping_add(2);
                if let Err(window) = self.fetch_clean(next) {
                    return BlockPlan {
                        code,
                        stop: PlanStop::Refused { addr: next, window },
                        next: addr,
                    };
                }
                let high = self.fetch_half(next);
                (
                    ThumbCode::Thumb32 {
                        opcode: (u32::from(low) << 16) | u32::from(high),
                    },
                    4,
                )
            } else {
                (ThumbCode::Thumb16 { opcode: low }, 2)
            };
            let instruction = self.processor.decode(code_word);
            code.push((addr, GuestInstr(instruction)));
            addr = addr.wrapping_add(size);
        }
        BlockPlan {
            code,
            stop: PlanStop::Cap,
            next: addr,
        }
    }

    /// Whether the halfword at `addr` may be fetched without a trace, a log record or a core
    /// register's side channel: the whole halfword inside the core's flash, or inside one
    /// `MemoryMap` region. This is the check before the read; it reads nothing itself.
    fn fetch_clean(&self, addr: u32) -> Result<(), PlanWindow> {
        let last = addr.checked_add(1).ok_or(PlanWindow::Unmapped)?;
        if addr >= FLASH_BASE && last < FLASH_BASE + (FLASH_SIZE as u32) {
            return Ok(());
        }
        if addr >= DTCM_BASE && last < DTCM_BASE + (DTCM_SIZE as u32) {
            return Err(PlanWindow::Dtcm);
        }
        let memory = self.memory.borrow();
        if memory.holds_halfword(addr) {
            return Ok(());
        }
        // Past a window's own end is the fallback's, past that a core register or nothing.
        if memory.window_holds(addr) || core_register(addr) || core_register(last) {
            return Err(PlanWindow::Device);
        }
        Err(PlanWindow::Unmapped)
    }

    /// The halfword at an address `fetch_clean` passed: flash from the core's own array, RAM
    /// through the map's whole-read arm. A clean address cannot fault; an `Err` here means the
    /// check and the read came apart, and that is a bug, not a guest condition.
    fn fetch_half(&mut self, addr: u32) -> u16 {
        self.processor
            .read16(addr)
            .expect("a checked-clean fetch does not fault")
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
mod branches_tests;
#[cfg(test)]
mod operands_tests;
#[cfg(test)]
mod tests;
