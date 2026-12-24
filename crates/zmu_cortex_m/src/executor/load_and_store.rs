use crate::Processor;

use crate::core::fault::FaultStatusContext;
use crate::executor::{ExecuteSuccess, ExecutorHelper};

use super::{ExecuteResult, resolve_addressing};

use crate::{
    bus::Bus,
    core::{
        bits::Bits,
        fault::Fault,
        instruction::{
            Reg2DoubleParams, Reg2FullParams, Reg2RtRnImm32Params, Reg2RtRnParams, Reg3FullParams,
            Reg3RdRtRnImm32Params, Reg3RdRtRnParams, RegImm32AddParams, UnprivilegedAccess,
        },
        monitor::Monitor,
        operation::{shift, sign_extend, zero_extend, zero_extend_u16},
        register::{Apsr, BaseReg, Reg},
    },
    memory::map::MapMemory,
    peripheral::mpu::{AccType, Mpu},
};

/// `CCR.UNALIGN_TRP`, bit 3 (B3.2.8).
const CCR_UNALIGN_TRP: u32 = 1 << 3;

/// An instruction that always faults on an address that is not aligned (`mask` is 3 for a word,
/// 1 for a halfword): LDM, STM, PUSH, POP, LDRD, STRD, LDREX, STREX (LDREXH and STREXH on a
/// halfword), VLDR, VSTR, VLDM, VSTM, VPUSH and VPOP (A3.2.1).
#[inline(always)]
pub(crate) fn require_aligned(address: u32, mask: u32) -> Result<(), Fault> {
    if address & mask != 0 {
        return Err(Fault::Unaligned);
    }
    Ok(())
}

impl Processor {
    /// The base register of an immediate-offset load. PC is the literal form, and its base is
    /// Align(PC, 4).
    #[inline(always)]
    fn load_base(&self, rn: Reg) -> u32 {
        if rn == Reg::PC {
            self.get_r(Reg::PC) & 0xffff_fffc
        } else {
            self.get_r(rn)
        }
    }

    /// The alignment faults of A3.2.1. An access that is not naturally aligned faults when
    /// `CCR.UNALIGN_TRP` is set (the bit reads as one on ARMv6-M, which has no unaligned accesses); the
    /// instructions that always need alignment check it with `require_aligned` first.
    #[inline(always)]
    pub(crate) fn trap_unaligned(&self, address: u32, mask: u32) -> Result<(), Fault> {
        if address & mask != 0 && self.ccr & CCR_UNALIGN_TRP != 0 {
            return Err(Fault::Unaligned);
        }
        Ok(())
    }

    /// Tells the bus of a data access that has been made, and keeps the cycles it says the core
    /// waited for it, to be charged with the instruction.
    #[inline(always)]
    fn told(&mut self, address: u32, bytes: u32, write: bool) {
        let address = self.map_address(address);
        // the core's own RAM keeps up with the core
        if self.sram.in_range(address) {
            return;
        }
        let nth = self.data_nth;
        let now = self.cycle_count + u64::from(self.data_wait) + u64::from(nth);
        if let Some(device) = self.device.as_mut() {
            self.data_wait += device.data_access(address, bytes, write, now, nth);
            self.data_nth += 1;
        }
    }

    fn data_fault(&mut self, fault: Fault, address: u32) -> Fault {
        self.fault_with_status(fault, FaultStatusContext::with_fault_address(address))
    }

    pub(crate) fn read8_data(&mut self, address: u32) -> Result<u8, Fault> {
        let value = self
            .read8(address)
            .map_err(|f| self.data_fault(f, address))?;
        self.told(address, 1, false);
        Ok(value)
    }

    pub(crate) fn read16_data(&mut self, address: u32) -> Result<u16, Fault> {
        self.trap_unaligned(address, 1)?;
        let value = self
            .read16(address)
            .map_err(|f| self.data_fault(f, address))?;
        self.told(address, 2, false);
        Ok(value)
    }

    pub(crate) fn read32_data(&mut self, address: u32) -> Result<u32, Fault> {
        self.trap_unaligned(address, 3)?;
        let value = self
            .read32(address)
            .map_err(|f| self.data_fault(f, address))?;
        self.told(address, 4, false);
        Ok(value)
    }

    pub(crate) fn write8_data(&mut self, address: u32, value: u8) -> Result<(), Fault> {
        self.write8(address, value)
            .map_err(|f| self.data_fault(f, address))?;
        self.told(address, 1, true);
        Ok(())
    }

    pub(crate) fn write16_data(&mut self, address: u32, value: u16) -> Result<(), Fault> {
        self.trap_unaligned(address, 1)?;
        self.write16(address, value)
            .map_err(|f| self.data_fault(f, address))?;
        self.told(address, 2, true);
        Ok(())
    }

    pub(crate) fn write32_data(&mut self, address: u32, value: u32) -> Result<(), Fault> {
        self.trap_unaligned(address, 3)?;
        self.write32(address, value)
            .map_err(|f| self.data_fault(f, address))?;
        self.told(address, 4, true);
        Ok(())
    }
}

/// Load and Store operations
pub trait IsaLoadAndStore {
    fn exec_ldr_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult;
    fn exec_ldrb_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult;
    fn exec_ldrh_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult;
    fn exec_ldrsb_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult;
    fn exec_ldrsh_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult;

    fn exec_str_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult;
    fn exec_strb_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult;
    fn exec_strh_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult;

    fn exec_ldr_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult;
    fn exec_ldrb_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult;
    fn exec_ldrh_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult;
    fn exec_ldrsb_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult;
    fn exec_ldrsh_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult;

    fn exec_str_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult;
    fn exec_strb_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult;
    fn exec_strh_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult;

    fn exec_ldrex(&mut self, params: Reg2RtRnImm32Params) -> ExecuteResult;
    fn exec_ldrexb(&mut self, params: Reg2RtRnParams) -> ExecuteResult;
    fn exec_ldrexh(&mut self, params: Reg2RtRnParams) -> ExecuteResult;

    fn exec_strex(&mut self, params: Reg3RdRtRnImm32Params) -> ExecuteResult;
    fn exec_strexb(&mut self, params: Reg3RdRtRnParams) -> ExecuteResult;
    fn exec_strexh(&mut self, params: Reg3RdRtRnParams) -> ExecuteResult;

    fn exec_ldrd_imm(&mut self, params: &Reg2DoubleParams) -> ExecuteResult;
    fn exec_strd_imm(&mut self, params: &Reg2DoubleParams) -> ExecuteResult;

    fn exec_ldr_lit(&mut self, params: &RegImm32AddParams) -> ExecuteResult;

    fn exec_unprivileged(
        &mut self,
        access: UnprivilegedAccess,
        params: &Reg2FullParams,
    ) -> ExecuteResult;
}

impl IsaLoadAndStore for Processor {
    /// LDRT, LDRBT, LDRHT, LDRSBT, LDRSHT, STRT, STRBT and STRHT. They differ from the ordinary
    /// immediate loads and stores only in `AccType_UNPRIV`, which the MPU is the one to look at, so
    /// the address goes through its hook as an unprivileged access and the rest is the ordinary
    /// access. `Processor` has no MPU yet (`validate_address` accepts everything); the one it gets
    /// must refuse these in privileged mode by the unprivileged regions' permissions (B3.5).
    /// A real MPU will need the access type passed down to the memory access itself
    /// (`MemU_unpriv`, as `fp_generic.rs` does for lazy stacking), not this one check up front: the
    /// `UNALIGN_TRP` `UsageFault` comes before the MPU check, and an access that crosses a region
    /// has to be checked in each part.
    fn exec_unprivileged(
        &mut self,
        access: UnprivilegedAccess,
        params: &Reg2FullParams,
    ) -> ExecuteResult {
        if !self.condition_passed() {
            return Ok(ExecuteSuccess::NotTaken);
        }
        let address = self.get_r(params.rn).wrapping_add(params.imm32);
        self.validate_address(address, AccType::UnPriv, access.is_store())?;
        match access {
            UnprivilegedAccess::LDRT => self.exec_ldr_imm(params),
            UnprivilegedAccess::LDRBT => self.exec_ldrb_imm(params),
            UnprivilegedAccess::LDRHT => self.exec_ldrh_imm(params),
            UnprivilegedAccess::LDRSBT => self.exec_ldrsb_imm(params),
            UnprivilegedAccess::LDRSHT => self.exec_ldrsh_imm(params),
            UnprivilegedAccess::STRT => self.exec_str_imm(params),
            UnprivilegedAccess::STRBT => self.exec_strb_imm(params),
            UnprivilegedAccess::STRHT => self.exec_strh_imm(params),
        }
    }

    fn exec_ldr_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let rm = self.get_r(params.rm);
            let c = self.psr.get_c();
            let offset = shift(rm, params.shift_t, params.shift_n as usize, c);

            let rn = self.get_r(params.rn);
            let (address, offset_address) =
                resolve_addressing(rn, offset, params.add, params.index);

            let data = self.read32_data(address)?;
            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            if params.rt == Reg::PC {
                self.load_write_pc(data)?;
                return Ok(ExecuteSuccess::Branched { cycles: 2 });
            } else {
                self.set_r(params.rt, data);
                return Ok(ExecuteSuccess::Taken { cycles: 2 });
            }
        }

        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_ldrb_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let rm = self.get_r(params.rm);
            let c = self.psr.get_c();

            let offset = shift(rm, params.shift_t, params.shift_n as usize, c);

            let (address, offset_address) =
                resolve_addressing(self.get_r(params.rn), offset, params.add, params.index);

            let data = u32::from(self.read8_data(address)?);
            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            self.set_r(params.rt, data);
            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_ldrh_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let rm = self.get_r(params.rm);
            let c = self.psr.get_c();
            let offset = shift(rm, params.shift_t, params.shift_n as usize, c);

            let (address, offset_address) =
                resolve_addressing(self.get_r(params.rn), offset, params.add, params.index);

            let data = u32::from(self.read16_data(address)?);
            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            self.set_r(params.rt, data);
            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_ldrsh_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let rm = self.get_r(params.rm);
            let c = self.psr.get_c();
            let offset = shift(rm, params.shift_t, params.shift_n as usize, c);

            let (address, offset_address) =
                resolve_addressing(self.get_r(params.rn), offset, params.add, params.index);

            let data = u32::from(self.read16_data(address)?);
            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            self.set_r(params.rt, sign_extend(data, 15, 32) as u32);
            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_ldrsb_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let rm = self.get_r(params.rm);
            let c = self.psr.get_c();
            let offset = shift(rm, params.shift_t, params.shift_n as usize, c);

            let (address, offset_address) =
                resolve_addressing(self.get_r(params.rn), offset, params.add, params.index);

            let data = u32::from(self.read8_data(address)?);
            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            self.set_r(params.rt, sign_extend(data, 7, 32) as u32);
            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_str_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let c = self.psr.get_c();
            let offset = shift(
                self.get_r(params.rm),
                params.shift_t,
                params.shift_n as usize,
                c,
            );
            let address = self.get_r(params.rn).wrapping_add(offset);
            let value = self.get_r(params.rt);
            self.write32_data(address, value)?;

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_strb_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let c = self.psr.get_c();
            let offset = shift(
                self.get_r(params.rm),
                params.shift_t,
                params.shift_n as usize,
                c,
            );
            let address = self.get_r(params.rn).wrapping_add(offset);
            let rt: u32 = self.get_r(params.rt);
            let value = rt.get_bits(0..8);
            self.write8_data(address, value as u8)?;
            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_strh_reg(&mut self, params: &Reg3FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let c = self.psr.get_c();
            let offset = shift(
                self.get_r(params.rm),
                params.shift_t,
                params.shift_n as usize,
                c,
            );
            let address = self.get_r(params.rn).wrapping_add(offset);
            let value = self.get_r(params.rt).get_bits(0..16);
            self.write16_data(address, value as u16)?;
            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    #[inline(always)]
    fn exec_ldr_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let rn = self.get_r(params.rn);
            let offset_address = if params.add {
                rn.wrapping_add(params.imm32)
            } else {
                rn.wrapping_sub(params.imm32)
            };
            let address = if params.index { offset_address } else { rn };

            let data = self.read32_data(address)?;
            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            if params.rt == Reg::PC {
                self.load_write_pc(data)?;
                return Ok(ExecuteSuccess::Branched { cycles: 2 });
            } else {
                self.set_r(params.rt, data);
                return Ok(ExecuteSuccess::Taken { cycles: 2 });
            }
        }
        Ok(ExecuteSuccess::NotTaken)
    }
    #[inline(always)]
    fn exec_ldrb_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let rn = self.load_base(params.rn);
            let offset_address = if params.add {
                rn.wrapping_add(params.imm32)
            } else {
                rn.wrapping_sub(params.imm32)
            };
            let address = if params.index { offset_address } else { rn };

            let data = self.read8_data(address)?;
            self.set_r(params.rt, u32::from(data));

            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }
    fn exec_ldrh_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let (address, offset_address) = resolve_addressing(
                self.load_base(params.rn),
                params.imm32,
                params.add,
                params.index,
            );

            let data = self.read16_data(address)?;
            if params.wback {
                self.set_r(params.rn, offset_address);
            }
            self.set_r(params.rt, u32::from(data));

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_ldrsb_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let (address, offset_address) = resolve_addressing(
                self.load_base(params.rn),
                params.imm32,
                params.add,
                params.index,
            );

            let data = self.read8_data(address)?;
            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            self.set_r(params.rt, sign_extend(data.into(), 7, 32) as u32);
            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }
    #[inline(always)]
    fn exec_ldrsh_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let rn = self.load_base(params.rn);
            let offset_address = if params.add {
                rn.wrapping_add(params.imm32)
            } else {
                rn.wrapping_sub(params.imm32)
            };
            let address = if params.index { offset_address } else { rn };

            let data = self.read16_data(address)?;
            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            self.set_r(params.rt, sign_extend(u32::from(data), 15, 32) as u32);
            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    #[inline(always)]
    fn exec_str_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let rn = self.get_r(params.rn);
            let offset_address = if params.add {
                rn.wrapping_add(params.imm32)
            } else {
                rn.wrapping_sub(params.imm32)
            };
            let address = if params.index { offset_address } else { rn };

            let value = self.get_r(params.rt);
            // the base is written back after the access: a fault is precise
            self.write32_data(address, value)?;
            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }
    fn exec_strb_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let (address, offset_address) = resolve_addressing(
                self.get_r(params.rn),
                params.imm32,
                params.add,
                params.index,
            );

            let value = self.get_r(params.rt);
            self.write8_data(address, value.get_bits(0..8) as u8)?;
            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_strh_imm(&mut self, params: &Reg2FullParams) -> ExecuteResult {
        if self.condition_passed() {
            let (address, offset_address) = resolve_addressing(
                self.get_r(params.rn),
                params.imm32,
                params.add,
                params.index,
            );

            let value = self.get_r(params.rt);
            self.write16_data(address, value.get_bits(0..16) as u16)?;

            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_ldrex(&mut self, params: Reg2RtRnImm32Params) -> ExecuteResult {
        if self.condition_passed() {
            let (address, _) = resolve_addressing(self.get_r(params.rn), params.imm32, true, true);

            require_aligned(address, 3)?;

            self.set_exclusive_monitors(address);

            let data = self.read32_data(address)?;
            self.set_r(params.rt, data);

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_ldrexb(&mut self, params: Reg2RtRnParams) -> ExecuteResult {
        if self.condition_passed() {
            let address = self.get_r(params.rn);
            self.set_exclusive_monitors(address);

            let data = self.read8_data(address)?;

            let data_params = [data];
            let lengths = [32];
            self.set_r(params.rt, zero_extend(&data_params, &lengths));

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_ldrexh(&mut self, params: Reg2RtRnParams) -> ExecuteResult {
        if self.condition_passed() {
            let address = self.get_r(params.rn);

            require_aligned(address, 1)?;
            self.set_exclusive_monitors(address);

            let data = self.read16_data(address)?;

            let data_params = [data];
            let lengths = [32];
            self.set_r(params.rt, zero_extend_u16(&data_params, &lengths));

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_strex(&mut self, params: Reg3RdRtRnImm32Params) -> ExecuteResult {
        if self.condition_passed() {
            let (address, _) = resolve_addressing(self.get_r(params.rn), params.imm32, true, true);

            require_aligned(address, 3)?;

            if self.exclusive_monitors_pass(address) {
                self.write32_data(address, self.get_r(params.rt))?;
                self.set_r(params.rd, 0);
            } else {
                self.set_r(params.rd, 1);
            }

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_strexb(&mut self, params: Reg3RdRtRnParams) -> ExecuteResult {
        if self.condition_passed() {
            if params.strex_is_unpredictable() {
                return Err(Fault::UndefInstr);
            }
            let address = self.get_r(params.rn);

            if self.exclusive_monitors_pass(address) {
                self.write8_data(address, self.get_r(params.rt) as u8)?;
                self.set_r(params.rd, 0);
            } else {
                self.set_r(params.rd, 1);
            }

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_strexh(&mut self, params: Reg3RdRtRnParams) -> ExecuteResult {
        if self.condition_passed() {
            if params.strex_is_unpredictable() {
                return Err(Fault::UndefInstr);
            }
            let address = self.get_r(params.rn);

            require_aligned(address, 1)?;

            if self.exclusive_monitors_pass(address) {
                self.write16_data(address, self.get_r(params.rt) as u16)?;
                self.set_r(params.rd, 0);
            } else {
                self.set_r(params.rd, 1);
            }

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }
    fn exec_ldrd_imm(&mut self, params: &Reg2DoubleParams) -> ExecuteResult {
        if self.condition_passed() {
            let (address, offset_address) = resolve_addressing(
                self.load_base(params.rn),
                params.imm32,
                params.add,
                params.index,
            );

            require_aligned(address, 3)?;

            let data = self.read32_data(address)?;
            self.set_r(params.rt, data);
            let data2 = self.read32_data(address.wrapping_add(4))?;
            self.set_r(params.rt2, data2);

            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_strd_imm(&mut self, params: &Reg2DoubleParams) -> ExecuteResult {
        if self.condition_passed() {
            let (address, offset_address) = resolve_addressing(
                self.get_r(params.rn),
                params.imm32,
                params.add,
                params.index,
            );

            require_aligned(address, 3)?;

            let value1 = self.get_r(params.rt);
            self.write32_data(address, value1)?;
            let value2 = self.get_r(params.rt2);
            self.write32_data(address.wrapping_add(4), value2)?;

            if params.wback {
                self.set_r(params.rn, offset_address);
            }

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }

    fn exec_ldr_lit(&mut self, params: &RegImm32AddParams) -> ExecuteResult {
        if self.condition_passed() {
            let base = self.get_r(Reg::PC) & 0xffff_fffc;
            let address = if params.add {
                base.wrapping_add(params.imm32)
            } else {
                base.wrapping_sub(params.imm32)
            };
            let data = self.read32_data(address)?;

            if params.rt == Reg::PC {
                self.load_write_pc(data)?;
                return Ok(ExecuteSuccess::Branched { cycles: 2 });
            }
            self.set_r(params.rt, data);

            return Ok(ExecuteSuccess::Taken { cycles: 2 });
        }
        Ok(ExecuteSuccess::NotTaken)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Bus;
    use crate::core::instruction::SRType;

    #[test]
    fn test_exec_str_reg_wraps_address_calculation_instead_of_panicking() {
        let mut core = Processor::new();

        core.set_r(Reg::R0, 0x1234_5678);
        core.set_r(Reg::R1, u32::MAX);
        core.set_r(Reg::R2, 1);

        let result = core.exec_str_reg(&Reg3FullParams {
            rt: Reg::R0,
            rn: Reg::R1,
            rm: Reg::R2,
            shift_t: SRType::LSL,
            shift_n: 0,
            index: true,
            add: true,
            wback: false,
        });

        // 0xffff_ffff + 1 wraps to 0, which is flash; flash is writable.
        assert_eq!(result, Ok(ExecuteSuccess::Taken { cycles: 2 }));
        assert_eq!(core.read32(0), Ok(0x1234_5678));
    }

    #[test]
    fn test_exec_ldr_lit_to_pc_branches() {
        let mut core = Processor::new();
        core.write32(0x14, 0x0000_0101).unwrap();
        // PC reads as the instruction address plus 4
        core.set_pc(0x10);

        let result = core.exec_ldr_lit(&RegImm32AddParams {
            rt: Reg::PC,
            imm32: 0,
            add: true,
        });

        assert_eq!(result, Ok(ExecuteSuccess::Branched { cycles: 2 }));
        assert_eq!(core.get_pc(), 0x100);
    }
}
