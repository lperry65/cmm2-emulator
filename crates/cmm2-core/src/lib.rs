//! The emulation core. It has no UI dependency: the front end lives in cmm2-emulator.

mod clock;
mod console;
mod cpu;
mod data_side;
mod display;
mod ds3231;
mod firmware;
mod flash;
mod flash_ops;
mod gpio;
mod irq;
mod ltdc;
mod machine;
mod memory;
pub mod oracle;
mod otg;
mod peripheral;
mod profile;
mod pwr;
mod rcc;
mod registers;
mod rng;
mod rtc;
mod sd;
mod sd_slot;
mod settings;
mod svd;
mod timer;
mod usart;
mod usb;
mod usb_keyboard;

pub use clock::{CORE_HZ, Clock};
pub use console::Console;
pub use cpu::{
    BlockContext, BlockPlan, BranchCondition, BranchKind, BranchOperands, CarryOut, Cpu, CpuError,
    DataOp, DataOperands, ExecutionStrategy, Fault, GuardFacts, GuestInstr, ImmShift, InstrOp,
    InstrShape, Interpreter, NoLayout, Operand, PersistentError, PersistentSizeError, PlanStop,
    PlanWindow, ShiftKind, Stop,
};
pub use display::{Frame, FrameError};
pub use ds3231::{Ds3231Slot, FixedClock, HostClock, HostNow, HostTime, OffsetError, STATE_SIZE};
pub use firmware::{FLASH_BASE, FLASH_SIZE, Firmware, FirmwareError, VectorTable};
pub use flash::{FLASH_REGS_BASE, FLASH_REGS_SIZE, FlashController, FlashRegisters};
pub use flash_ops::{FlashOp, FlashOps};
pub use gpio::{GPIO_BASE, GPIO_PORT_SIZE, GPIO_PORTS, Gpio, GpioRegisters};
pub use irq::Irqs;
pub use ltdc::{LTDC_BASE, LTDC_SIZE, Ltdc, LtdcRegisters};
pub use machine::{cmm2_memory, cmm2_memory_with_rng_seed};
pub use memory::{
    AccessKind, DTCM_BASE, DTCM_SIZE, GRANULE_BYTES, MemoryError, MemoryMap, REGIONS, RegionSpec,
    UnmappedAccess,
};
pub use otg::{OTG_BASE, OTG_SIZE, Otg, OtgRegisters};
pub use peripheral::{Peripheral, PeripheralAccess, RegisterStub, ResetCause, StubRegisters};
pub use profile::{B5, Profile, RC6, Region};
pub use pwr::{PWR_BASE, PWR_SIZE, Pwr, PwrRegisters};
pub use rcc::{RCC_BASE, RCC_SIZE, Rcc, RccRegisters};
pub use registers::{Registers, WordAccess};
pub use rng::{RNG_BASE, RNG_SIZE, Rng, RngRegisters};
pub use rtc::{RTC_BASE, RTC_SIZE, Rtc, RtcRegisters};
pub use sd::{BLOCK, ImageSizeError, MIN_IMAGE_SIZE};
pub use sd_slot::SdSlot;
pub use settings::{
    FileKind, MAGIC, Settings, SettingsError, VERSION, classify, crc32, decode_v2, encode, sha256,
};
pub use svd::{Field, Lookup, Svd, SvdError};
pub use timer::{TIM5_BASE, TIM16_BASE, TIMER_SIZE, Timer, TimerRegisters};
pub use usart::{USART_SIZE, USART1_BASE, Usart, UsartRegisters};
pub use usb::{In, Out, UsbDevice, UsbPort};
pub use usb_keyboard::{HidKeyboard, KeyReport};
