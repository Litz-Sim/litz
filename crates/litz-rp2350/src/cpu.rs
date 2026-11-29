//! The ARMv8-M core: registers, exception entry and the Thumb decoder.
//!
//! The Cortex-M33 executes the integer Thumb-2 set in both the 16-bit and the
//! 32-bit encodings, plus the FPv5 single-precision FPU the RP2350 ships
//! with: thirty-two `S` registers, `FPSCR` with its rounding mode and
//! cumulative exception flags, and the extended exception frame that carries
//! `S0`-`S15` when a thread with an active floating-point context is
//! interrupted. Everything ARMv6-M
//! defined is here, and the 32-bit half adds what a Cortex-M33 firmware
//! emits: `MOVW`/`MOVT`, the wide
//! loads and stores, modified-immediate and shifted-register data
//! processing, `MUL`/`MLA`/`SDIV`/`UDIV`, the wide branches, `PUSH`/`POP`,
//! `LDM`/`STM`, the bitfield instructions and the `IT` block that gives
//! Thumb-2 its predication. The decoder is still a match over the first
//! halfword, which is how the architecture itself defines the 32-bit space.
//!
//! The split with the rest of the chip is the usual one: the core knows
//! registers, flags, the stack and the exception model; every address it
//! touches goes through [`Bus`], so memory, the PPB (NVIC, SysTick, SCB) and
//! the peripherals are the machine's business.

use core::fmt;

/// A core-level failure. A firmware bug or a gap in the model surfaces here and
/// the runner reports it, rather than the core inventing an instruction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The decoder met an encoding ARMv6-M does not define.
    Undefined { pc: u32, opcode: u16 },
    /// A 32-bit encoding the core has not implemented yet.
    Unimplemented { pc: u32, opcode: u32 },
    /// A load, store or fetch outside the map, or an alignment the core
    /// rejects (word and halfword accesses must be aligned).
    Bus { addr: u32, write: bool },
    /// The core executed something that never returns in a simulator: the
    /// semihosting `BKPT`, or a `WFI` the machine cannot idle on.
    Halted,
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::Undefined { pc, opcode } => {
                write!(f, "undefined instruction {opcode:#06x} at {pc:#010x}")
            }
            Fault::Unimplemented { pc, opcode } => {
                write!(f, "unimplemented instruction {opcode:#010x} at {pc:#010x}")
            }
            Fault::Bus { addr, write } => write!(
                f,
                "{} of {addr:#010x} has no target",
                if *write { "write" } else { "read" }
            ),
            Fault::Halted => write!(f, "core halted"),
        }
    }
}

/// What the core needs from the rest of the chip.
///
/// The widths are separate methods rather than one method with a size, because
/// a peripheral register and a byte in SRAM go down different paths on this
/// chip and the bus wants to say so.
pub trait Bus {
    fn read8(&mut self, addr: u32) -> Result<u32, Fault>;
    fn read16(&mut self, addr: u32) -> Result<u32, Fault>;
    fn read32(&mut self, addr: u32) -> Result<u32, Fault>;
    fn write8(&mut self, addr: u32, value: u32) -> Result<(), Fault>;
    fn write16(&mut self, addr: u32, value: u32) -> Result<(), Fault>;
    fn write32(&mut self, addr: u32, value: u32) -> Result<(), Fault>;
}

/// `xPSR` bit positions.
pub mod psr {
    pub const N: u32 = 1 << 31;
    pub const Z: u32 = 1 << 30;
    pub const C: u32 = 1 << 29;
    pub const V: u32 = 1 << 28;
    pub const T: u32 = 1 << 24;
    /// The exception number, in the low byte of `IPSR`.
    pub const IPSR_MASK: u32 = 0x3f;
}

/// The `EXC_RETURN` values a handler sees in `LR`. Bit 4 is clear when the
/// frame also carries floating-point state (`S0`-`S15` and `FPSCR`), which is
/// how the core tells a handler whether it may leave the FPU's lazy context
/// alone.
pub const EXC_RETURN_MSP: u32 = 0xffff_fff9;
pub const EXC_RETURN_PSP: u32 = 0xffff_fffd;
pub const EXC_RETURN_MSP_FP: u32 = 0xffff_ffe9;
pub const EXC_RETURN_PSP_FP: u32 = 0xffff_ffed;

/// `FPSCR` bit positions. The cumulative flags sit where ARMv8-M puts them,
/// so a firmware context switch can move the word between `VMRS` and `VMSR`
/// untouched.
pub mod fpscr {
    pub const N: u32 = 1 << 31;
    pub const Z: u32 = 1 << 30;
    pub const C: u32 = 1 << 29;
    pub const V: u32 = 1 << 28;
    pub const NZCV: u32 = N | Z | C | V;
    /// Default NaN mode: every NaN result becomes the canonical quiet NaN.
    pub const DN: u32 = 1 << 25;
    /// Flush denormal inputs and results to zero.
    pub const FZ: u32 = 1 << 24;
    pub const RMODE_SHIFT: u32 = 22;
    pub const RMODE_MASK: u32 = 3 << RMODE_SHIFT;
    /// Input denormal, inexact, underflow, overflow, divide-by-zero and
    /// invalid-operation cumulative flags.
    pub const IDC: u32 = 1 << 7;
    pub const IXC: u32 = 1 << 4;
    pub const UFC: u32 = 1 << 3;
    pub const OFC: u32 = 1 << 2;
    pub const DZC: u32 = 1 << 1;
    pub const IOC: u32 = 1 << 0;
}

/// The Cortex-M33 register file.
///
/// `r[13]` is the stack pointer the instruction sees (MSP or PSP, chosen by
/// `CONTROL.SPSEL` outside handler mode); both banks are kept so `MSP`/`PSP`
/// stay meaningful across a switch. `it` holds an `ITSTATE` byte while an
/// `IT` block is executing: four condition bits, then the four mask bits
/// that say whether each following instruction runs on the condition or its
/// inverse.
#[derive(Clone, Debug)]
pub struct Core {
    pub r: [u32; 16],
    pub xpsr: u32,
    /// `PRIMASK`: mask every configurable exception but NMI and HardFault.
    pub primask: bool,
    /// `BASEPRI`: mask configurable exceptions at or below this priority.
    pub basepri: u8,
    /// `FAULTMASK`: mask every exception but NMI.
    pub faultmask: bool,
    /// `CONTROL`: bit 0 is nPRIV, bit 1 is SPSEL (0 = MSP, 1 = PSP).
    pub control: u32,
    pub msp: u32,
    pub psp: u32,
    /// `MSPLIM` / `PSPLIM`, kept as storage: firmware programs them and reads
    /// them back, and the model does not check a stack limit on every access.
    pub msplim: u32,
    pub psplim: u32,
    /// The exception number currently executing (0 in thread mode). Kept
    /// outside `xpsr` so a handler can be entered while the stacked `xPSR`
    /// still describes the interrupted thread.
    pub exception: u16,
    /// `ITSTATE`: condition in the high nibble, mask in the low nibble; zero
    /// outside an `IT` block.
    pub it: u8,
    /// Set by `WFI`; the machine clears it when an interrupt arrives.
    pub waiting: bool,
    /// The single-precision register file, `S0`-`S31`. `D0`-`D15` name the
    /// same storage as consecutive pairs.
    pub s: [f32; 32],
    /// `FPSCR`: the comparison flags, rounding mode and cumulative
    /// floating-point exception flags.
    pub fpscr: u32,
}

impl Default for Core {
    fn default() -> Self {
        Self::new()
    }
}

impl Core {
    pub const fn new() -> Self {
        Core {
            r: [0; 16],
            xpsr: psr::T,
            primask: false,
            basepri: 0,
            faultmask: false,
            control: 0,
            msp: 0,
            psp: 0,
            msplim: 0,
            psplim: 0,
            exception: 0,
            it: 0,
            waiting: false,
            s: [0.0; 32],
            fpscr: 0,
        }
    }

    /// Take the reset values from the vector table the machine installed at
    /// `vectors`: initial `SP` at +0, reset handler at +4.
    pub fn reset<B: Bus>(&mut self, bus: &mut B) -> Result<(), Fault> {
        *self = Core::new();
        self.msp = bus.read32(0)?;
        let entry = bus.read32(4)?;
        self.r[13] = self.msp;
        self.r[15] = entry & !1;
        self.xpsr = psr::T;
        Ok(())
    }

    pub fn pc(&self) -> u32 {
        self.r[15]
    }

    pub fn sp(&self) -> u32 {
        self.r[13]
    }

    pub fn in_handler(&self) -> bool {
        self.exception != 0
    }

    /// Whether a configurable exception may be taken right now. `PRIMASK` and
    /// `FAULTMASK` mask them outright; `BASEPRI` masks every priority at or
    /// below its value, and this model gives every peripheral interrupt the
    /// same priority, so a non-zero `BASEPRI` is enough to hold them all off.
    pub fn accepts_interrupt(&self) -> bool {
        self.exception >= 2 || (!self.primask && !self.faultmask && self.basepri == 0)
    }

    /// Execute one instruction and return the cycles it consumed.
    ///
    /// ARMv6-M timing is mostly one cycle per instruction; the multi-cycle
    /// cases (branch, `BX`/`BLX`, the block transfers and exception entry) are
    /// counted where the decoder has the answer, which is what the machine
    /// reports as elapsed time.
    pub fn step<B: Bus>(&mut self, bus: &mut B) -> Result<u32, Fault> {
        let pc = self.r[15];
        let hw = (bus.read16(pc)? & 0xffff) as u16;
        // The 32-bit encodings all start with `11101`, `11110` or `11111`;
        // everything else is a single halfword.
        let wide = hw >> 11 >= 0b11101;
        let hw2 = if wide {
            (bus.read16(pc.wrapping_add(2))? & 0xffff) as u16
        } else {
            0
        };
        self.r[15] = pc.wrapping_add(if wide { 4 } else { 2 });

        // An `IT` block predicates its instructions. A false condition still
        // consumes the slot and the cycle, but the instruction has no effect.
        let it = self.it;
        let executes = it == 0 || self.condition(u16::from(it >> 4));
        let flags = self.xpsr & (psr::N | psr::Z | psr::C | psr::V);
        let cycles = if !executes {
            1
        } else if wide {
            self.execute32(pc, hw, hw2, bus)?
        } else {
            let cycles = self.execute16(pc, hw, bus)?;
            // The 16-bit forms whose `S` bit is fixed update the flags only
            // outside an `IT` block; inside one they leave them alone. That is
            // what lets newlib's word-at-a-time `strlen` do
            // `ands.w`/`itt eq`/`ldreq`/`addeq` and still branch on the `Z`
            // from the `ANDS`. `CMP`, `CMN` and `TST` exist only for their
            // flags, so they keep setting them.
            if it != 0 && it_suppresses_flags(hw) {
                self.xpsr = (self.xpsr & !(psr::N | psr::Z | psr::C | psr::V)) | flags;
            }
            cycles
        };

        if it != 0 {
            // ITSTATE steps to the next slot: the condition loses its low bit
            // and the mask shifts up, with the top mask bit becoming the new
            // condition bit. A zero mask ends the block.
            let next = (it & 0xe0) | ((it << 1) & 0x1f);
            self.it = if next & 0x0f == 0 { 0 } else { next };
        }
        Ok(cycles)
    }

    /// The 16-bit half of the ISA. `pc` is the address of `hw`, and `r[15]`
    /// already holds the fall-through address when this is called.
    fn execute16<B: Bus>(&mut self, pc: u32, hw: u16, bus: &mut B) -> Result<u32, Fault> {
        let undefined = Fault::Undefined { pc, opcode: hw };
        match hw >> 12 {
            0x0 | 0x1 => {
                // `000xx`: shifts by an immediate, `00011`: add/subtract by
                // register or by a three-bit immediate.
                let kind = (hw >> 11) & 3;
                if kind != 3 {
                    let imm = u32::from((hw >> 6) & 0x1f);
                    let rm = usize::from((hw >> 3) & 7);
                    let rd = usize::from(hw & 7);
                    let shift = match kind {
                        0 => Shift::Lsl,
                        1 => Shift::Lsr,
                        _ => Shift::Asr,
                    };
                    let (value, carry) = shift_imm(self.r[rm], imm, shift);
                    self.set_nz(value);
                    if let Some(carry) = carry {
                        self.set_c(carry);
                    }
                    self.write_reg(rd, value);
                    return Ok(1);
                }
                let op = (hw >> 9) & 3;
                let rn = usize::from((hw >> 3) & 7);
                let rd = usize::from(hw & 7);
                let rhs = if op < 2 {
                    self.r[usize::from((hw >> 6) & 7)]
                } else {
                    u32::from((hw >> 6) & 7)
                };
                let value = if op & 1 == 0 {
                    self.add_with_carry(self.r[rn], rhs, false)
                } else {
                    self.sub_flags(self.r[rn], rhs)
                };
                self.write_reg(rd, value);
                Ok(1)
            }
            0x2 | 0x3 => {
                // `00100` MOVS, `00101` CMP, `00110` ADDS, `00111` SUBS, all
                // against an eight-bit immediate.
                let group = hw >> 11;
                let imm = u32::from(hw & 0xff);
                let rd = usize::from((hw >> 8) & 7);
                match group {
                    4 => {
                        self.set_nz(imm);
                        self.write_reg(rd, imm);
                    }
                    5 => {
                        self.sub_flags(self.r[rd], imm);
                    }
                    6 => {
                        let value = self.add_with_carry(self.r[rd], imm, false);
                        self.write_reg(rd, value);
                    }
                    7 => {
                        let value = self.sub_flags(self.r[rd], imm);
                        self.write_reg(rd, value);
                    }
                    _ => return Err(undefined),
                }
                Ok(1)
            }
            0x4 => match hw >> 10 {
                // `010000`: the data-processing instructions.
                0b010000 => {
                    let op = (hw >> 6) & 0xf;
                    let rm = usize::from((hw >> 3) & 7);
                    let rdn = usize::from(hw & 7);
                    let a = self.r[rdn];
                    let b = self.r[rm];
                    match op {
                        0 => {
                            let value = a & b;
                            self.set_nz(value);
                            self.write_reg(rdn, value);
                        }
                        1 => {
                            let value = a ^ b;
                            self.set_nz(value);
                            self.write_reg(rdn, value);
                        }
                        2 => self.write_shift(rdn, a, b, Shift::Lsl),
                        3 => self.write_shift(rdn, a, b, Shift::Lsr),
                        4 => self.write_shift(rdn, a, b, Shift::Asr),
                        5 => {
                            let value = self.add_with_carry(a, b, self.flag(psr::C));
                            self.write_reg(rdn, value);
                        }
                        6 => {
                            let value = self.add_with_carry(a, !b, self.flag(psr::C));
                            self.write_reg(rdn, value);
                        }
                        7 => self.write_shift(rdn, a, b, Shift::Ror),
                        8 => self.set_nz(a & b),
                        9 => {
                            let value = self.sub_flags(0, b);
                            self.write_reg(rdn, value);
                        }
                        10 => {
                            self.sub_flags(a, b);
                        }
                        11 => {
                            self.add_with_carry(a, b, false);
                        }
                        12 => {
                            let value = a | b;
                            self.set_nz(value);
                            self.write_reg(rdn, value);
                        }
                        13 => {
                            let value = a.wrapping_mul(b);
                            self.set_nz(value);
                            self.write_reg(rdn, value);
                        }
                        14 => {
                            let value = a & !b;
                            self.set_nz(value);
                            self.write_reg(rdn, value);
                        }
                        _ => {
                            let value = !b;
                            self.set_nz(value);
                            self.write_reg(rdn, value);
                        }
                    }
                    Ok(1)
                }
                // `010001`: high-register data processing and `BX`/`BLX`.
                0b010001 => {
                    let op = (hw >> 8) & 3;
                    let rdn = usize::from(((hw >> 7) & 1) << 3 | (hw & 7));
                    let rm = usize::from((hw >> 3) & 0xf);
                    match op {
                        0 => {
                            let value =
                                self.reg_or_pc(rdn, pc).wrapping_add(self.reg_or_pc(rm, pc));
                            if rdn == 15 {
                                self.jump_or_return(bus, value)?;
                                Ok(2)
                            } else {
                                self.write_reg(rdn, value);
                                Ok(1)
                            }
                        }
                        1 => {
                            let a = self.reg_or_pc(rdn, pc);
                            let b = self.reg_or_pc(rm, pc);
                            self.sub_flags(a, b);
                            Ok(1)
                        }
                        2 => {
                            let value = self.reg_or_pc(rm, pc);
                            if rdn == 15 {
                                self.jump_or_return(bus, value)?;
                                Ok(2)
                            } else {
                                self.write_reg(rdn, value);
                                Ok(1)
                            }
                        }
                        _ => {
                            // Both `BX` and `BLX` require the low three bits to
                            // be zero; bit 7 selects the link.
                            if hw & 7 != 0 {
                                return Err(undefined);
                            }
                            let target = self.reg_or_pc(rm, pc);
                            if hw & 0x80 != 0 {
                                self.r[14] = pc.wrapping_add(2) | 1;
                            }
                            self.jump_or_return(bus, target)?;
                            Ok(2)
                        }
                    }
                }
                // `01001`: load a word relative to the aligned PC.
                _ => {
                    let rt = usize::from((hw >> 8) & 7);
                    let offset = u32::from(hw & 0xff) * 4;
                    let base = pc.wrapping_add(4) & !3;
                    let value = load(bus, base.wrapping_add(offset), 4)?;
                    self.write_reg(rt, value);
                    Ok(1)
                }
            },
            0x5 => {
                // Register-offset loads and stores.
                let op = (hw >> 9) & 7;
                let rm = usize::from((hw >> 6) & 7);
                let rn = usize::from((hw >> 3) & 7);
                let rt = usize::from(hw & 7);
                let addr = self.r[rn].wrapping_add(self.r[rm]);
                match op {
                    0 => store(bus, addr, self.r[rt], 4)?,
                    1 => store(bus, addr, self.r[rt], 2)?,
                    2 => store(bus, addr, self.r[rt], 1)?,
                    3 => {
                        let value = sx8(load(bus, addr, 1)?);
                        self.write_reg(rt, value);
                    }
                    4 => {
                        let value = load(bus, addr, 4)?;
                        self.write_reg(rt, value);
                    }
                    5 => {
                        let value = load(bus, addr, 2)?;
                        self.write_reg(rt, value);
                    }
                    6 => {
                        let value = load(bus, addr, 1)?;
                        self.write_reg(rt, value);
                    }
                    _ => {
                        let value = sx16(load(bus, addr, 2)?);
                        self.write_reg(rt, value);
                    }
                }
                Ok(1)
            }
            0x6..=0x8 => {
                // Immediate-offset loads and stores, scaled by the access size.
                let group = hw >> 11;
                let imm5 = u32::from((hw >> 6) & 0x1f);
                let rn = usize::from((hw >> 3) & 7);
                let rt = usize::from(hw & 7);
                match group {
                    12 => store(bus, self.r[rn].wrapping_add(imm5 * 4), self.r[rt], 4)?,
                    13 => {
                        let value = load(bus, self.r[rn].wrapping_add(imm5 * 4), 4)?;
                        self.write_reg(rt, value);
                    }
                    14 => store(bus, self.r[rn].wrapping_add(imm5), self.r[rt], 1)?,
                    15 => {
                        let value = load(bus, self.r[rn].wrapping_add(imm5), 1)?;
                        self.write_reg(rt, value);
                    }
                    16 => store(bus, self.r[rn].wrapping_add(imm5 * 2), self.r[rt], 2)?,
                    17 => {
                        let value = load(bus, self.r[rn].wrapping_add(imm5 * 2), 2)?;
                        self.write_reg(rt, value);
                    }
                    _ => return Err(undefined),
                }
                Ok(1)
            }
            0x9 => {
                // Word load or store relative to the active stack pointer.
                let rt = usize::from((hw >> 8) & 7);
                let offset = u32::from(hw & 0xff) * 4;
                let addr = self.r[13].wrapping_add(offset);
                if hw & 0x0800 != 0 {
                    let value = load(bus, addr, 4)?;
                    self.write_reg(rt, value);
                } else {
                    store(bus, addr, self.r[rt], 4)?;
                }
                Ok(1)
            }
            0xA => {
                // `10100` ADR and `10101` ADD Rd, SP, #imm.
                let rd = usize::from((hw >> 8) & 7);
                let offset = u32::from(hw & 0xff) * 4;
                match hw >> 11 {
                    0b10100 => {
                        let value = (pc.wrapping_add(4) & !3).wrapping_add(offset);
                        self.write_reg(rd, value);
                    }
                    0b10101 => {
                        let value = self.r[13].wrapping_add(offset);
                        self.write_reg(rd, value);
                    }
                    _ => return Err(undefined),
                }
                Ok(1)
            }
            0xB => {
                // The miscellaneous group, whose sub-encodings share no
                // contiguous field, so each is matched by its own mask.
                if hw & 0xff00 == 0xb000 {
                    // ADD or SUB SP, #imm7 * 4.
                    let offset = u32::from(hw & 0x7f) * 4;
                    let value = if hw & 0x80 != 0 {
                        self.r[13].wrapping_sub(offset)
                    } else {
                        self.r[13].wrapping_add(offset)
                    };
                    self.write_reg(13, value);
                    return Ok(1);
                }
                if hw & 0xff00 == 0xb200 {
                    // SXTH, SXTB, UXTH, UXTB.
                    let op = (hw >> 6) & 3;
                    let rm = usize::from((hw >> 3) & 7);
                    let rd = usize::from(hw & 7);
                    let value = match op {
                        0 => sx16(self.r[rm]),
                        1 => sx8(self.r[rm]),
                        2 => self.r[rm] & 0xffff,
                        _ => self.r[rm] & 0xff,
                    };
                    self.set_nz(value);
                    self.write_reg(rd, value);
                    return Ok(1);
                }
                if hw & 0xfd00 == 0xb100 || hw & 0xfd00 == 0xb900 {
                    // CBZ and CBNZ, a forward-only branch that leaves the flags
                    // alone.
                    let nonzero = hw & 0x0800 != 0;
                    let offset =
                        (u32::from((hw >> 9) & 1) << 6) | (u32::from((hw >> 3) & 0x1f) << 1);
                    let rn = usize::from(hw & 7);
                    if (self.r[rn] == 0) != nonzero {
                        self.r[15] = pc.wrapping_add(4).wrapping_add(offset);
                        return Ok(2);
                    }
                    return Ok(1);
                }
                if hw & 0xfe00 == 0xb400 {
                    // PUSH: lowest register at the lowest address, LR last.
                    let include_lr = hw & 0x0100 != 0;
                    let list = hw & 0x00ff;
                    let mut count = list.count_ones();
                    if include_lr {
                        count += 1;
                    }
                    let mut addr = self.r[13].wrapping_sub(count * 4);
                    let new_sp = addr;
                    for (i, &value) in self.r.iter().take(8).enumerate() {
                        if list & (1u16 << i) != 0 {
                            store(bus, addr, value, 4)?;
                            addr = addr.wrapping_add(4);
                        }
                    }
                    if include_lr {
                        store(bus, addr, self.r[14], 4)?;
                    }
                    self.write_reg(13, new_sp);
                    return Ok(1 + count);
                }
                if hw & 0xfe00 == 0xbc00 {
                    // POP: read the whole list before writing any register, so
                    // a popped value cannot change the address of a later one.
                    let include_pc = hw & 0x0100 != 0;
                    let list = hw & 0x00ff;
                    let mut count = list.count_ones();
                    if include_pc {
                        count += 1;
                    }
                    let mut addr = self.r[13];
                    let mut values = [0u32; 8];
                    for (i, value) in values.iter_mut().enumerate() {
                        if list & (1u16 << i) != 0 {
                            *value = load(bus, addr, 4)?;
                            addr = addr.wrapping_add(4);
                        }
                    }
                    let pc_value = if include_pc {
                        Some(load(bus, addr, 4)?)
                    } else {
                        None
                    };
                    self.write_reg(13, self.r[13].wrapping_add(count * 4));
                    for (i, &value) in values.iter().enumerate() {
                        if list & (1u16 << i) != 0 {
                            self.write_reg(i, value);
                        }
                    }
                    if let Some(value) = pc_value {
                        self.jump_or_return(bus, value)?;
                    }
                    return Ok(1 + count);
                }
                if hw & 0xff00 == 0xba00 {
                    // REV, REV16, REVSH. The `10` selector is undefined.
                    let op = (hw >> 6) & 3;
                    let rm = usize::from((hw >> 3) & 7);
                    let rd = usize::from(hw & 7);
                    let value = match op {
                        0 => self.r[rm].swap_bytes(),
                        1 => {
                            let v = self.r[rm];
                            ((v & 0x00ff_00ff) << 8) | ((v & 0xff00_ff00) >> 8)
                        }
                        3 => sx16(u32::from((self.r[rm] as u16).swap_bytes())),
                        _ => return Err(undefined),
                    };
                    self.write_reg(rd, value);
                    return Ok(1);
                }
                if hw & 0xff00 == 0xbe00 {
                    return Err(Fault::Halted);
                }
                if hw & 0xffe0 == 0xb660 && hw & 0xf == 2 {
                    // CPSID i / CPSIE i; bit 4 is the disable bit.
                    self.primask = hw & 0x10 != 0;
                    return Ok(1);
                }
                if hw & 0xff00 == 0xbf00 && hw & 0x0f != 0 {
                    // IT{cond}{mask}: the next one to four instructions run on
                    // the condition or its inverse.
                    self.it = (((hw >> 4) & 0xf) as u8) << 4 | (hw & 0xf) as u8;
                    return Ok(1);
                }
                if hw & 0xff0f == 0xbf00 {
                    match (hw >> 4) & 0xf {
                        0 | 1 | 4 => return Ok(1), // NOP, YIELD, SEV
                        2 | 3 => {
                            // WFE and WFI park the core; the machine advances
                            // time and clears the flag when an interrupt comes.
                            self.waiting = true;
                            return Ok(0);
                        }
                        _ => return Err(undefined),
                    }
                }
                Err(undefined)
            }
            0xC => {
                // LDMIA and STMIA, both with writeback.
                let load_regs = hw & 0x0800 != 0;
                let rn = usize::from((hw >> 8) & 7);
                let list = hw & 0x00ff;
                let count = list.count_ones();
                let mut addr = self.r[rn];
                if load_regs {
                    let mut values = [0u32; 8];
                    for (i, value) in values.iter_mut().enumerate() {
                        if list & (1u16 << i) != 0 {
                            *value = load(bus, addr, 4)?;
                            addr = addr.wrapping_add(4);
                        }
                    }
                    // A base register named in the list takes the loaded value,
                    // which is what hardware does for the lowest-register case.
                    if list & (1u16 << rn) == 0 {
                        self.write_reg(rn, addr);
                    }
                    for (i, &value) in values.iter().enumerate() {
                        if list & (1u16 << i) != 0 {
                            self.write_reg(i, value);
                        }
                    }
                } else {
                    for (i, &value) in self.r.iter().take(8).enumerate() {
                        if list & (1u16 << i) != 0 {
                            store(bus, addr, value, 4)?;
                            addr = addr.wrapping_add(4);
                        }
                    }
                    self.write_reg(rn, addr);
                }
                Ok(1 + count)
            }
            0xD => {
                let cond = (hw >> 8) & 0xf;
                if cond < 14 {
                    if self.condition(cond) {
                        let offset = ((u32::from(hw & 0xff) as i8 as i32) << 1) as u32;
                        self.r[15] = pc.wrapping_add(4).wrapping_add(offset);
                        Ok(2)
                    } else {
                        Ok(1)
                    }
                } else if cond == 15 {
                    self.enter_exception(bus, 11)?;
                    Ok(4)
                } else {
                    Err(undefined)
                }
            }
            0xE => {
                if hw >> 11 == 0b11100 {
                    let imm = u32::from(hw & 0x7ff);
                    let offset = ((imm << 21) as i32 >> 20) as u32;
                    self.r[15] = pc.wrapping_add(4).wrapping_add(offset);
                    Ok(2)
                } else {
                    Err(undefined)
                }
            }
            _ => Err(undefined),
        }
    }

    /// The 32-bit encodings.
    fn execute32<B: Bus>(
        &mut self,
        pc: u32,
        hw1: u16,
        hw2: u16,
        bus: &mut B,
    ) -> Result<u32, Fault> {
        let undefined = Fault::Undefined { pc, opcode: hw1 };

        // `MRS` and `MSR`: the special registers firmware reads and writes.
        if hw1 == 0xf3ef && hw2 & 0xf000 == 0x8000 {
            let rd = usize::from((hw2 >> 8) & 0xf);
            let value = match hw2 & 0xff {
                0x00 => self.xpsr & (psr::N | psr::Z | psr::C | psr::V),
                0x01 => self.xpsr & (psr::N | psr::Z | psr::C | psr::V | psr::IPSR_MASK),
                0x02 => self.xpsr & !(psr::T | psr::IPSR_MASK),
                0x03 => self.xpsr & !psr::IPSR_MASK,
                0x05 => u32::from(self.exception),
                0x06 => self.xpsr & psr::T,
                0x07 => (self.xpsr & psr::T) | u32::from(self.exception),
                0x08 => self.msp,
                0x09 => self.psp,
                0x0a => self.msplim,
                0x0b => self.psplim,
                0x10 => u32::from(self.primask),
                0x11 | 0x12 => u32::from(self.basepri),
                0x13 => u32::from(self.faultmask),
                0x14 => self.control,
                _ => return Err(undefined),
            };
            self.write_reg(rd, value);
            return Ok(3);
        }
        if hw1 & 0xfff0 == 0xf380 && hw2 & 0xff00 == 0x8800 {
            let rn = usize::from(hw1 & 0xf);
            let value = self.r[rn];
            match hw2 & 0xff {
                0x08 => {
                    self.msp = value;
                    if !self.in_handler() && self.control & 2 == 0 {
                        self.r[13] = value;
                    }
                }
                0x09 => {
                    self.psp = value;
                    if self.control & 2 != 0 {
                        self.r[13] = value;
                    }
                }
                0x0a => self.msplim = value,
                0x0b => self.psplim = value,
                0x10 => self.primask = value & 1 != 0,
                0x11 => self.basepri = value as u8,
                0x12 => {
                    // BASEPRI_MAX only lowers the mask.
                    if self.basepri == 0 || (value as u8) < self.basepri {
                        self.basepri = value as u8;
                    }
                }
                0x13 => self.faultmask = value & 1 != 0,
                0x14 => {
                    self.control = value & 0x7;
                    // SPSEL takes effect immediately and, outside handler mode,
                    // changes which bank `r[13]` names.
                    self.r[13] = if self.control & 2 != 0 && !self.in_handler() {
                        self.psp
                    } else {
                        self.msp
                    };
                }
                _ => return Err(undefined),
            }
            return Ok(3);
        }
        if hw1 == 0xf3bf {
            return match hw2 & 0xfff0 {
                // DSB, DMB, ISB and their hint encodings, plus CLREX.
                0x8f20 | 0x8f30 | 0x8f40 | 0x8f50 | 0x8f60 | 0x8f70 => Ok(3),
                _ => Err(undefined),
            };
        }

        // Register-controlled shifts: `LSL.W`, `LSR.W`, `ASR.W` and `ROR.W`, with
        // the flag-setting forms selected by bit 4 of the first halfword.
        // The amount is the low byte of the third register; zero means "no
        // shift" (unlike the immediate encodings, where LSR #0 means #32).
        if hw1 & 0xff00 == 0xfa00 && hw2 & 0xf0f0 == 0xf000 {
            let rn = usize::from(hw1 & 0xf);
            let op = (hw1 >> 4) & 7;
            let rd = usize::from((hw2 >> 8) & 0xf);
            let rm = usize::from(hw2 & 0xf);
            let amount = self.r[rm] & 0xff;
            let value = self.r[rn];
            let (result, carry) = match op {
                0 | 1 => {
                    let carry = if amount == 0 {
                        self.flag(psr::C)
                    } else {
                        amount <= 32 && (value >> (32 - amount)) & 1 != 0
                    };
                    (value.checked_shl(amount).unwrap_or(0), carry)
                }
                2 | 3 => {
                    let carry = if amount == 0 {
                        self.flag(psr::C)
                    } else {
                        amount <= 32 && (value >> (amount - 1)) & 1 != 0
                    };
                    let result = if amount == 0 {
                        value
                    } else {
                        value.checked_shr(amount).unwrap_or(0)
                    };
                    (result, carry)
                }
                4 | 5 => {
                    let shift = amount.min(31);
                    let carry = if amount == 0 {
                        self.flag(psr::C)
                    } else {
                        (value >> (shift - 1)) & 1 != 0
                    };
                    (((value as i32) >> shift) as u32, carry)
                }
                6 => {
                    let shift = amount % 32;
                    let carry = if shift == 0 {
                        self.flag(psr::C)
                    } else {
                        (value >> (shift - 1)) & 1 != 0
                    };
                    (value.rotate_right(shift), carry)
                }
                _ => return Err(undefined),
            };
            self.write_reg(rd, result);
            if op & 1 == 1 {
                self.set_nz(result);
                self.set_c(carry);
            }
            return Ok(3);
        }

        // `SXTB`/`SXTH`/`UXTB`/`UXTH` with an optional rotate.
        if hw1 & 0xff0f == 0xfa0f && hw2 & 0xf0c0 == 0xf080 {
            let op = (hw1 >> 4) & 0xf;
            let rd = usize::from((hw2 >> 8) & 0xf);
            let rm = usize::from(hw2 & 0xf);
            let value = self.r[rm].rotate_right(u32::from((hw2 >> 4) & 3) * 8);
            let result = match op {
                0 => sx16(u32::from(value as u16)),
                1 => u32::from(value as u16),
                4 => sx8(u32::from(value as u8)),
                5 => u32::from(value as u8),
                _ => return Err(undefined),
            };
            self.write_reg(rd, result);
            return Ok(3);
        }

        // `CLZ` and `RBIT`: one source in the first halfword, one destination
        // and a copy of the source in the second.
        if hw2 & 0xf0f0 == 0xf080 && hw1 & 0xfff0 == 0xfab0 {
            let rm = usize::from(hw1 & 0xf);
            let rd = usize::from((hw2 >> 8) & 0xf);
            self.write_reg(rd, self.r[rm].leading_zeros());
            return Ok(3);
        }
        if hw2 & 0xf0f0 == 0xf0a0 && hw1 & 0xfff0 == 0xfa90 {
            let rm = usize::from(hw1 & 0xf);
            let rd = usize::from((hw2 >> 8) & 0xf);
            self.write_reg(rd, self.r[rm].reverse_bits());
            return Ok(3);
        }

        // The multiply and divide group. `hw1` bits 7:4 pick the operation.
        // The single-result forms keep their destination in `hw2` bits 11:8
        // and the pair forms split `hw2` bits 15:8 into `RdLo` and `RdHi`;
        // `Ra` (`1111` when there is none) lives in bits 7:4.
        if hw1 & 0xff00 == 0xfb00 {
            let rn = self.r[usize::from(hw1 & 0xf)];
            let rm = self.r[usize::from(hw2 & 0xf)];
            let ra = usize::from((hw2 >> 4) & 0xf);
            let low = usize::from((hw2 >> 12) & 0xf);
            let high = usize::from((hw2 >> 8) & 0xf);
            match (hw1 >> 4) & 0xf {
                0x0 if low == 0xf => self.write_reg(high, rn.wrapping_mul(rm)),
                0x0 if hw2 & 0x10 == 0 => {
                    let sum = rn.wrapping_mul(rm).wrapping_add(self.r[low]);
                    self.write_reg(high, sum);
                }
                0x0 => {
                    let difference = self.r[low].wrapping_sub(rn.wrapping_mul(rm));
                    self.write_reg(high, difference);
                }
                0x8 => {
                    let product = i64::from(rn as i32) * i64::from(rm as i32);
                    self.write_reg(low, product as u32);
                    self.write_reg(high, (product >> 32) as u32);
                }
                0x9 => {
                    let divisor = rm as i32;
                    let quotient = if divisor == 0 {
                        0
                    } else {
                        (rn as i32).wrapping_div(divisor)
                    };
                    self.write_reg(high, quotient as u32);
                }
                0xa => {
                    let product = u64::from(rn) * u64::from(rm);
                    self.write_reg(low, product as u32);
                    self.write_reg(high, (product >> 32) as u32);
                }
                0xb => {
                    // The architecture writes zero for a division by zero.
                    self.write_reg(high, rn.checked_div(rm).unwrap_or(0));
                }
                0xc => {
                    let product = i64::from(self.r[low] as i32)
                        + (i64::from(self.r[high] as i32) << 32)
                        + i64::from(rn as i32) * i64::from(rm as i32);
                    self.write_reg(low, product as u32);
                    self.write_reg(high, (product >> 32) as u32);
                }
                0xe if ra == 6 => {
                    // `UMAAL` adds both halves into the two result
                    // registers without a carry between them.
                    let product = u64::from(rn) * u64::from(rm);
                    let sum_lo = u64::from(self.r[low]) + u64::from(product as u32);
                    let sum_hi = u64::from(self.r[high]) + (product >> 32);
                    self.write_reg(low, sum_lo as u32);
                    self.write_reg(high, sum_hi as u32);
                }
                0xe => {
                    let product = u64::from(self.r[low])
                        + (u64::from(self.r[high]) << 32)
                        + u64::from(rn) * u64::from(rm);
                    self.write_reg(low, product as u32);
                    self.write_reg(high, (product >> 32) as u32);
                }
                _ => return Err(undefined),
            }
            return Ok(3);
        }

        // The branch family shares the `F0xx`/`F4xx` space with the
        // modified-immediate data processing, so it is matched first.
        if hw1 & 0xf800 == 0xf000 {
            if hw2 & 0xd000 == 0xd000 {
                // BL: S and J1/J2 complete a signed 25-bit halfword offset.
                let s = u32::from((hw1 >> 10) & 1);
                let imm10 = u32::from(hw1 & 0x3ff);
                let j1 = u32::from((hw2 >> 13) & 1);
                let j2 = u32::from((hw2 >> 11) & 1);
                let imm11 = u32::from(hw2 & 0x7ff);
                let offset = branch_offset(s, j1, j2, imm10, imm11, 0);
                self.r[14] = pc.wrapping_add(4) | 1;
                self.r[15] = pc.wrapping_add(4).wrapping_add(offset);
                return Ok(3);
            }
            if hw2 & 0xd000 == 0x9000 {
                // B.W T4: the same offset with no link and an even target.
                let s = u32::from((hw1 >> 10) & 1);
                let imm10 = u32::from(hw1 & 0x3ff);
                let j1 = u32::from((hw2 >> 13) & 1);
                let j2 = u32::from((hw2 >> 11) & 1);
                let imm11 = u32::from(hw2 & 0x7ff);
                let offset = branch_offset(s, j1, j2, imm10, imm11, 0);
                self.r[15] = pc.wrapping_add(4).wrapping_add(offset);
                return Ok(3);
            }
            if hw2 & 0xd000 == 0x8000 {
                // B<cond>.W T3: a 21-bit offset with the condition in hw1.
                // Unlike the T4 form, J1 and J2 are used as they stand.
                let cond = (hw1 >> 6) & 0xf;
                let s = u32::from((hw1 >> 10) & 1);
                let imm6 = u32::from(hw1 & 0x3f);
                let j1 = u32::from((hw2 >> 13) & 1);
                let j2 = u32::from((hw2 >> 11) & 1);
                let imm11 = u32::from(hw2 & 0x7ff);
                if self.condition(cond) {
                    let imm = (s << 20) | (j2 << 19) | (j1 << 18) | (imm6 << 12) | (imm11 << 1);
                    let offset = sign_extend(imm, 21);
                    self.r[15] = pc.wrapping_add(4).wrapping_add(offset);
                    return Ok(3);
                }
                return Ok(1);
            }
        }

        // `MOVW`/`MOVT`: a sixteen-bit immediate split across the pair.
        if hw1 & 0xfbf0 == 0xf240 {
            if hw2 & 0x8000 != 0 {
                return Err(undefined);
            }
            let rd = usize::from((hw2 >> 8) & 0xf);
            let imm16 = (u32::from((hw1 >> 10) & 1) << 11)
                | (u32::from(hw1 & 0xf) << 12)
                | (u32::from((hw2 >> 12) & 7) << 8)
                | u32::from(hw2 & 0xff);
            self.write_reg(rd, imm16);
            return Ok(3);
        }
        if hw1 & 0xfbf0 == 0xf2c0 {
            let rd = usize::from((hw2 >> 8) & 0xf);
            let imm16 = (u32::from((hw1 >> 10) & 1) << 11)
                | (u32::from(hw1 & 0xf) << 12)
                | (u32::from((hw2 >> 12) & 7) << 8)
                | u32::from(hw2 & 0xff);
            let value = (self.r[rd] & 0x0000_ffff) | (imm16 << 16);
            self.write_reg(rd, value);
            return Ok(3);
        }

        // `ADDW`/`SUBW` and `ADR.W`, which is `ADDW PC`.
        if hw1 & 0xfa00 == 0xf200 {
            let op = (hw1 >> 4) & 0xf;
            let rn = usize::from(hw1 & 0xf);
            let rd = usize::from((hw2 >> 8) & 0xf);
            let imm12 = (u32::from((hw1 >> 10) & 1) << 11)
                | (u32::from((hw2 >> 12) & 7) << 8)
                | u32::from(hw2 & 0xff);
            let base = if rn == 15 {
                pc.wrapping_add(4) & !3
            } else {
                self.r[rn]
            };
            let value = match op {
                0 => Some(base.wrapping_add(imm12)),
                0b1010 => Some(base.wrapping_sub(imm12)),
                _ => None,
            };
            if let Some(value) = value {
                self.write_reg(rd, value);
                return Ok(3);
            }
        }

        // Modified-immediate data processing: AND/BIC/ORR/ORN/EOR, ADD/ADC/
        // SBC/SUB/RSB, with CMP/CMN/TST/TEQ as the Rd=15 forms.
        if hw1 & 0xfa00 == 0xf000 && hw2 & 0x8000 == 0 {
            let op = (hw1 >> 5) & 0xf;
            let s = hw1 & 0x10 != 0;
            let rn = usize::from(hw1 & 0xf);
            let rd = usize::from((hw2 >> 8) & 0xf);
            let imm12 = (u32::from((hw1 >> 10) & 1) << 11)
                | (u32::from((hw2 >> 12) & 7) << 8)
                | u32::from(hw2 & 0xff);
            let imm = expand_imm(imm12);
            // Rn = 1111 spells `MOV.w`, not an ORR that reads the PC.
            let a = if rn == 15 { 0 } else { self.r[rn] };
            return self.data_processing(op, s, a, imm, rd, None, bus, pc);
        }

        // Shifted-register data processing.
        if hw1 & 0xfe00 == 0xea00 {
            let op = (hw1 >> 5) & 0xf;
            let s = hw1 & 0x10 != 0;
            let rn = usize::from(hw1 & 0xf);
            let rd = usize::from((hw2 >> 8) & 0xf);
            let amount = (u32::from((hw2 >> 12) & 7) << 2) | u32::from((hw2 >> 6) & 3);
            let kind = match (hw2 >> 4) & 3 {
                0 => Shift::Lsl,
                1 => Shift::Lsr,
                2 => Shift::Asr,
                _ => Shift::Ror,
            };
            let rm = usize::from(hw2 & 0xf);
            let (shifted, carry) = shift_imm(self.r[rm], amount, kind);
            let a = if rn == 15 { 0 } else { self.r[rn] };
            return self.data_processing(op, s, a, shifted, rd, carry, bus, pc);
        }

        // The bitfield group: UBFX/SBFX/BFI/BFC.
        if hw1 & 0xff00 == 0xf300 && hw2 & 0x8000 == 0 {
            let rn = usize::from(hw1 & 0xf);
            let rd = usize::from((hw2 >> 8) & 0xf);
            let lsb = (u32::from((hw2 >> 12) & 7) << 2) | u32::from((hw2 >> 6) & 3);
            let width = u32::from(hw2 & 0x1f) + 1;
            let mask = bit_mask(lsb, width);
            let field = match hw1 & 0xf0 {
                0x40 => {
                    // SBFX.
                    let raw = (self.r[rn] >> lsb) & (mask >> lsb);
                    sign_extend(raw, width)
                }
                0x60 => {
                    // BFI, or BFC when Rn is 15.
                    let source = if rn == 15 { 0 } else { self.r[rn] << lsb };
                    (self.r[rd] & !mask) | (source & mask)
                }
                0xc0 => (self.r[rn] >> lsb) & (mask >> lsb),
                _ => return Err(undefined),
            };
            self.write_reg(rd, field);
            return Ok(3);
        }

        // The same transfers with an eight-bit offset, in the pre-indexed and
        // post-indexed forms that also write the address back to `Rn`, in the
        // literal forms whose base is the program counter, and in the
        // register-offset forms. The three share their opcodes: `Rn == 15` is
        // the literal form, and the register-offset form is the one that
        // leaves bits 11:6 zero instead of carrying `U:P:W` and an offset.
        let indexed = match hw1 & 0xfff0 {
            0xf850 => Some((false, 4, false)),
            0xf840 => Some((true, 4, false)),
            0xf830 => Some((false, 2, false)),
            0xf820 => Some((true, 2, false)),
            0xf810 => Some((false, 1, false)),
            0xf800 => Some((true, 1, false)),
            0xf910 => Some((false, 1, true)),
            0xf930 => Some((false, 2, true)),
            _ => None,
        };
        if let Some((write, width, signed)) = indexed {
            let rn = usize::from(hw1 & 0xf);
            let rt = usize::from((hw2 >> 12) & 0xf);
            let (addr, writeback) = if rn == 15 {
                // There is no register to write back to, so `U` moves into
                // the opcode's low byte and the offset is twelve bits wide.
                let offset = u32::from(hw2 & 0xfff);
                let base = pc.wrapping_add(4) & !3;
                let addr = if hw1 & 0x80 != 0 {
                    base.wrapping_add(offset)
                } else {
                    base.wrapping_sub(offset)
                };
                (addr, None)
            } else if hw2 & 0x0fc0 == 0 {
                let rm = usize::from(hw2 & 0xf);
                let shift = u32::from((hw2 >> 4) & 3);
                (self.r[rn].wrapping_add(self.r[rm] << shift), None)
            } else {
                let offset = u32::from(hw2 & 0xff);
                let offset = if hw2 & 0x200 != 0 {
                    offset
                } else {
                    offset.wrapping_neg()
                };
                let base = self.r[rn];
                let addr = if hw2 & 0x400 != 0 {
                    base.wrapping_add(offset)
                } else {
                    base
                };
                let writeback = (hw2 & 0x100 != 0).then(|| base.wrapping_add(offset));
                (addr, writeback)
            };
            if write {
                store(bus, addr, self.r[rt], width)?;
            } else {
                let value = load(bus, addr, width)?;
                self.write_reg(rt, if signed { sign(value, width) } else { value });
            }
            if let Some(value) = writeback {
                self.write_reg(rn, value);
            }
            return Ok(3);
        }

        // Byte and halfword loads and stores with a twelve-bit offset.
        let load_store = match hw1 & 0xfff0 {
            0xf8d0 => Some((false, 4, false, false)),
            0xf8c0 => Some((true, 4, false, false)),
            0xf890 => Some((false, 1, false, false)),
            0xf880 => Some((true, 1, false, false)),
            0xf8b0 => Some((false, 2, false, false)),
            0xf8a0 => Some((true, 2, false, false)),
            0xf990 => Some((false, 1, false, true)),
            0xf9b0 => Some((false, 2, false, true)),
            _ => None,
        };
        if let Some((write, width, _signed, signed)) = load_store {
            let rn = usize::from(hw1 & 0xf);
            let rt = usize::from((hw2 >> 12) & 0xf);
            let base = if rn == 15 {
                pc.wrapping_add(4) & !3
            } else {
                self.r[rn]
            };
            let addr = base.wrapping_add(u32::from(hw2 & 0xfff));
            if write {
                store(bus, addr, self.r[rt], width)?;
            } else {
                let value = load(bus, addr, width)?;
                self.write_reg(rt, if signed { sign(value, width) } else { value });
            }
            return Ok(3);
        }

        // `TBB`/`TBH`: a table branch, the encoding compilers pick for a
        // dense `switch`. The table sits in the literal pool just past the
        // instruction and holds byte or halfword offsets from the aligned
        // PC. `Rn` is fixed at 15, which is what tells it apart from the
        // `LDRD` forms that share the opcode space.
        if hw1 == 0xe8df && hw2 & 0xffe0 == 0xf000 {
            let halfword = hw2 & 0x10 != 0;
            let rm = usize::from(hw2 & 0xf);
            // Both the table and the targets are measured from the
            // instruction's own PC (`address + 4`), which is where every
            // compiler places the table.
            let base = pc.wrapping_add(4);
            let entry = base.wrapping_add(if halfword {
                self.r[rm] << 1
            } else {
                self.r[rm]
            });
            let offset = load(bus, entry, if halfword { 2 } else { 1 })?;
            self.r[15] = base.wrapping_add(offset << 1);
            return Ok(3);
        }

        // The acquire/release family: `LDA`/`STL` in byte, halfword and word
        // widths, plus the byte and halfword `LDREX`/`STREX` forms. One core
        // runs at a time and nothing else touches memory, so ordering costs
        // nothing and the exclusive monitor always succeeds.
        if hw1 & 0xfff0 == 0xe8d0 || hw1 & 0xfff0 == 0xe8c0 {
            let is_store = hw1 & 0xf0 == 0xc0;
            let rn = usize::from(hw1 & 0xf);
            let rt = usize::from((hw2 >> 12) & 0xf);
            let width = match hw2 & 0xff0 {
                0xf80 => 1,
                0xf90 => 2,
                0xfa0 => 4,
                _ => 0,
            };
            if width != 0 {
                if is_store {
                    store(bus, self.r[rn], self.r[rt], width)?;
                } else {
                    let value = load(bus, self.r[rn], width)?;
                    self.write_reg(rt, value);
                }
                return Ok(3);
            }
            // `LDAEX`/`STLEX`: the acquire-flavoured exclusive accesses. The
            // load returns the value, the store returns its success flag in
            // the low-nibble register.
            let width = match hw2 & 0xff0 {
                0xfc0 => 1,
                0xfd0 => 2,
                0xfe0 => 4,
                _ => 0,
            };
            if width != 0 {
                if is_store {
                    let rd = usize::from(hw2 & 0xf);
                    store(bus, self.r[rn], self.r[rt], width)?;
                    self.write_reg(rd, 0);
                } else {
                    let value = load(bus, self.r[rn], width)?;
                    self.write_reg(rt, value);
                }
                return Ok(3);
            }
            // `LDREXB`/`LDREXH` put 1111 in bits 11:8; the stores use it and
            // carry their success register in the low nibble.
            if hw2 & 0xf00 == 0xf00 && matches!(hw2 & 0xf0, 0x40 | 0x50) {
                let width = if hw2 & 0xf0 == 0x40 { 1 } else { 2 };
                if is_store {
                    let rd = usize::from(hw2 & 0xf);
                    store(bus, self.r[rn], self.r[rt], width)?;
                    self.write_reg(rd, 0);
                } else {
                    let value = load(bus, self.r[rn], width)?;
                    self.write_reg(rt, value);
                }
                return Ok(3);
            }
        }

        // `LDREX`/`STREX` and their byte/halfword forms. The model has one
        // core executing at a time, so the monitor always succeeds.
        if hw1 & 0xfff0 == 0xe850 && (hw2 >> 8) & 0xf == 0xf {
            let rn = usize::from(hw1 & 0xf);
            let rt = usize::from((hw2 >> 12) & 0xf);
            let addr = self.r[rn].wrapping_add(u32::from(hw2 & 0xff) * 4);
            let value = load(bus, addr, 4)?;
            self.write_reg(rt, value);
            return Ok(3);
        }
        if hw1 & 0xfff0 == 0xe840 {
            // `STREX` reserves bits 7:4 for 1111; without that signature the
            // same space holds `TT`/`TTA`, which touch no memory here.
            if hw2 & 0xf0 != 0xf0 {
                return Ok(3);
            }
            let rn = usize::from(hw1 & 0xf);
            let rt = usize::from((hw2 >> 12) & 0xf);
            let rd = usize::from((hw2 >> 8) & 0xf);
            let addr = self.r[rn].wrapping_add(u32::from(hw2 & 0xff) * 4);
            store(bus, addr, self.r[rt], 4)?;
            self.write_reg(rd, 0);
            return Ok(3);
        }

        // `LDRD`/`STRD`: a pair of core registers moved as one 64-bit access.
        // The exclusive forms above share these opcodes, so the second
        // register field being 15 keeps them apart.
        if hw1 & 0xfe40 == 0xe840 && hw2 & 0x0f00 != 0x0f00 && hw1 & 0xf != 0xf {
            let rn = usize::from(hw1 & 0xf);
            let rt = usize::from((hw2 >> 12) & 0xf);
            let rt2 = usize::from((hw2 >> 8) & 0xf);
            let offset = u32::from(hw2 & 0xff) * 4;
            let offset = if hw1 & 0x80 != 0 {
                offset
            } else {
                offset.wrapping_neg()
            };
            let indexed = self.r[rn].wrapping_add(offset);
            let pre = hw1 & 0x100 != 0;
            let addr = if pre { indexed } else { self.r[rn] };
            if hw1 & 0x10 != 0 {
                let low = load(bus, addr, 4)?;
                let high = load(bus, addr.wrapping_add(4), 4)?;
                self.write_reg(rt, low);
                self.write_reg(rt2, high);
            } else {
                let low = self.r[rt];
                let high = self.r[rt2];
                store(bus, addr, low, 4)?;
                store(bus, addr.wrapping_add(4), high, 4)?;
            }
            if hw1 & 0x20 != 0 || !pre {
                self.write_reg(rn, indexed);
            }
            return Ok(3);
        }

        // `PUSH.W` and `POP.W`.
        if hw1 == 0xe92d {
            let list = hw2;
            let count = list.count_ones();
            let mut addr = self.r[13].wrapping_sub(count * 4);
            let new_sp = addr;
            for (i, &value) in self.r.iter().take(15).enumerate() {
                if list & (1u16 << i) != 0 {
                    store(bus, addr, value, 4)?;
                    addr = addr.wrapping_add(4);
                }
            }
            self.write_reg(13, new_sp);
            return Ok(3 + count);
        }
        // `LDM`/`STM` with increment-after addressing; `POP.W` is the `sp!`
        // form of `LDM`. A load list that names the PC is how most function
        // epilogues return, so the popped value has to reach the fetch.
        if hw1 & 0xff00 == 0xe800 && hw1 & 0x00c0 == 0x0080 {
            let rn = usize::from(hw1 & 0xf);
            let is_load = hw1 & 0x0010 != 0;
            let wback = hw1 & 0x0020 != 0;
            let list = hw2;
            let count = list.count_ones();
            let mut addr = self.r[rn];
            if is_load {
                let mut values = [0u32; 16];
                for (i, value) in values.iter_mut().enumerate() {
                    if list & (1u16 << i) != 0 {
                        *value = load(bus, addr, 4)?;
                        addr = addr.wrapping_add(4);
                    }
                }
                if wback && list & (1u16 << rn) == 0 {
                    self.write_reg(rn, addr);
                }
                for (i, &value) in values.iter().enumerate().take(15) {
                    if list & (1u16 << i) != 0 {
                        self.write_reg(i, value);
                    }
                }
                if list & 0x8000 != 0 {
                    self.jump_or_return(bus, values[15])?;
                }
            } else {
                for (i, &value) in self.r.iter().enumerate().take(16) {
                    if list & (1u16 << i) != 0 {
                        store(bus, addr, value, 4)?;
                        addr = addr.wrapping_add(4);
                    }
                }
                if wback {
                    self.write_reg(rn, addr);
                }
            }
            return Ok(3 + count);
        }

        // The multiply and divide group.
        if hw1 & 0xff00 == 0xfb00 {
            let op1 = (hw1 >> 4) & 0xf;
            let rn = usize::from(hw1 & 0xf);
            let ra = usize::from((hw2 >> 12) & 0xf);
            let rd = usize::from((hw2 >> 8) & 0xf);
            let op2 = (hw2 >> 4) & 0xf;
            let rm = usize::from(hw2 & 0xf);
            match op1 {
                0b0000 => {
                    let product = self.r[rn].wrapping_mul(self.r[rm]);
                    let value = match op2 {
                        0 if ra == 15 => product,
                        0 => product.wrapping_add(self.r[ra]),
                        1 => self.r[ra].wrapping_sub(product),
                        _ => return Err(undefined),
                    };
                    self.set_nz(value);
                    self.write_reg(rd, value);
                }
                0b0001 => {
                    // SMULBB/SMULBT/SMULTB/SMULTT: 16x16 halves.
                    let a = match (hw2 >> 4) & 3 {
                        0 | 1 => self.r[rn] & 0xffff,
                        2 | 3 => self.r[rn] >> 16,
                        _ => unreachable!(),
                    };
                    let b = match (hw2 >> 4) & 3 {
                        0 | 2 => self.r[rm] & 0xffff,
                        1 | 3 => self.r[rm] >> 16,
                        _ => unreachable!(),
                    };
                    let product = sx16(a).wrapping_mul(sx16(b));
                    self.write_reg(rd, product);
                }
                0b1000 | 0b1010 => {
                    // SMULL/UMULL: Rd is the low half, Ra the high half.
                    let wide = if op1 == 0b1000 {
                        (i64::from(self.r[rn] as i32) * i64::from(self.r[rm] as i32)) as u64
                    } else {
                        u64::from(self.r[rn]) * u64::from(self.r[rm])
                    };
                    self.write_reg(rd, wide as u32);
                    self.write_reg(ra, (wide >> 32) as u32);
                }
                0b1001 => {
                    let divisor = self.r[rm] as i32;
                    let quotient = (self.r[rn] as i32).checked_div(divisor).unwrap_or(0);
                    self.write_reg(rd, quotient as u32);
                }
                0b1011 => {
                    let divisor = self.r[rm];
                    let quotient = self.r[rn].checked_div(divisor).unwrap_or(0);
                    self.write_reg(rd, quotient);
                }
                _ => return Err(undefined),
            }
            return Ok(3);
        }

        // `CLZ`, `REV`, `REV16`, `RBIT`, `REVSH`.
        if hw1 & 0xfff0 == 0xfab0 && hw2 & 0xf0f0 == 0x80f0 {
            let rm = usize::from(hw2 & 0xf);
            let rd = usize::from((hw2 >> 8) & 0xf);
            self.write_reg(rd, self.r[rm].leading_zeros());
            return Ok(3);
        }
        if hw1 & 0xfff0 == 0xfa90 && hw2 & 0x80f0 == 0x80f0 {
            let rm = usize::from(hw2 & 0xf);
            let rd = usize::from((hw2 >> 8) & 0xf);
            let value = match (hw2 >> 4) & 3 {
                0 => self.r[rm].swap_bytes(),
                1 => {
                    let v = self.r[rm];
                    ((v & 0x00ff_00ff) << 8) | ((v & 0xff00_ff00) >> 8)
                }
                2 => self.r[rm].reverse_bits(),
                _ => sx16(u32::from((self.r[rm] as u16).swap_bytes())),
            };
            self.write_reg(rd, value);
            return Ok(3);
        }

        // `SXTB`/`SXTH`/`UXTB`/`UXTH` with an optional rotate.
        if hw1 & 0xfff0 == 0xfa00 && hw1 & 0xf != 0xf && hw2 & 0x80f0 == 0x80f0 {
            let op = (hw1 >> 4) & 0xf;
            let rm = usize::from(hw2 & 0xf);
            let rd = usize::from((hw2 >> 8) & 0xf);
            let rotation = (u32::from((hw2 >> 4) & 3)) * 8;
            let rotated = self.r[rm].rotate_right(rotation);
            let value = match op {
                0 => sx8(rotated),
                1 => sx16(rotated),
                4 => rotated & 0xff,
                5 => rotated & 0xffff,
                _ => return Err(undefined),
            };
            self.write_reg(rd, value);
            return Ok(3);
        }

        if let Some(cycles) = self.gpio_coproc(hw1, hw2, bus)? {
            return Ok(cycles);
        }

        if let Some(cycles) = self.execute_fpu(pc, hw1, hw2, bus)? {
            return Ok(cycles);
        }

        Err(undefined)
    }

    /// The RP2350's GPIO coprocessor.
    ///
    /// The pico-sdk lowers `gpio_put` and the other pin writes to coprocessor
    /// transfers (`hardware/gpio_coproc.h`) instead of stores to the SIO
    /// aliases. The transfers touch exactly the registers firmware could have
    /// written by hand, so each one becomes a read or a write at
    /// [`crate::bus::SIO_BASE`] and the SIO model does the rest, high bank
    /// included. `None` means the encoding names another coprocessor or an
    /// operation this interface does not define, and the caller keeps
    /// decoding.
    fn gpio_coproc<B: Bus>(
        &mut self,
        hw1: u16,
        hw2: u16,
        bus: &mut B,
    ) -> Result<Option<u32>, Fault> {
        // Every GPIO transfer names coprocessor 0.
        if (hw2 >> 8) & 0xf != 0 {
            return Ok(None);
        }
        let rt = usize::from(hw2 >> 12);
        let rt2 = usize::from(hw1 & 0xf);
        let crm = u32::from(hw2 & 0xf);

        // SIO's GPIO registers in the RP2350's own layout: the register and
        // its set, clear and xor aliases, for the low and the high bank.
        const OUT: [[u32; 4]; 2] = [[0x010, 0x018, 0x020, 0x028], [0x014, 0x01c, 0x024, 0x02c]];
        const OE: [[u32; 4]; 2] = [[0x030, 0x038, 0x040, 0x048], [0x034, 0x03c, 0x044, 0x04c]];
        const IN: [u32; 2] = [0x004, 0x008];

        // `mrc p0, #0, Rt, c0, CRm` and `mrrc p0, #0, Rt, Rt2, CRm`: CRm c0
        // and c1 are the outputs, c4 and c5 the output enables, c8 and c9 the
        // inputs, and the odd register of each pair is the high bank. The
        // paired form reads both halves in one transfer.
        if hw1 & 0xff10 == 0xee10 || hw1 & 0xfff0 == 0xec50 {
            let pair = hw1 & 0xfff0 == 0xec50;
            let (lo, hi) = match crm {
                0 => (OUT[0][0], Some(OUT[1][0])),
                1 => (OUT[1][0], None),
                4 => (OE[0][0], Some(OE[1][0])),
                5 => (OE[1][0], None),
                8 => (IN[0], Some(IN[1])),
                9 => (IN[1], None),
                _ => return Ok(None),
            };
            let low = bus.read32(crate::bus::SIO_BASE + lo)?;
            if pair {
                let high = match hi {
                    Some(offset) => bus.read32(crate::bus::SIO_BASE + offset)?,
                    None => 0,
                };
                self.write_reg(rt, low);
                self.write_reg(rt2, high);
            } else if rt != 15 {
                self.write_reg(rt, low);
            }
            return Ok(Some(2));
        }

        // `mcrr p0, #opc1, Rt, Rt2, c0|c4`. Opc1 0-3 put, toggle, set or clear
        // all 64 pins, with Rt holding the low word and Rt2 the high one.
        if hw1 & 0xfff0 == 0xec40 {
            let opc1 = u32::from((hw2 >> 4) & 0xf);
            let bank = match crm {
                0 => &OUT,
                4 => &OE,
                _ => return Ok(None),
            };
            match opc1 {
                0..=3 => {
                    // The aliases are ordered set, clear, xor in the table;
                    // opc1 orders them put, xor, set, clear.
                    let alias = match opc1 {
                        0 => 0,
                        1 => 3,
                        2 => 1,
                        _ => 2,
                    };
                    let value = (u64::from(self.r[rt2]) << 32) | u64::from(self.r[rt]);
                    bus.write32(crate::bus::SIO_BASE + bank[0][alias], value as u32)?;
                    bus.write32(crate::bus::SIO_BASE + bank[1][alias], (value >> 32) as u32)?;
                }
                // 4 puts one bit from Rt2 at the pin in Rt, so the value is
                // taken as a boolean and only the set or clear alias is used.
                4 => {
                    let (pin, value) = (self.r[rt], self.r[rt2]);
                    if pin < 64 {
                        let alias = if value & 1 != 0 { 1 } else { 2 };
                        let mask = 1u32 << (pin & 31);
                        bus.write32(
                            crate::bus::SIO_BASE + bank[(pin >> 5) as usize][alias],
                            mask,
                        )?;
                    }
                }
                // 5-7 toggle, set or clear the pins Rt2 selects, shifted left
                // by the pin in Rt; a zero mask leaves them alone.
                5..=7 => {
                    let (pin, value) = (self.r[rt], self.r[rt2]);
                    if pin < 64 {
                        let alias = match opc1 {
                            5 => 3,
                            6 => 1,
                            _ => 2,
                        };
                        let mask = u64::from(value) << pin;
                        bus.write32(crate::bus::SIO_BASE + bank[0][alias], mask as u32)?;
                        bus.write32(crate::bus::SIO_BASE + bank[1][alias], (mask >> 32) as u32)?;
                    }
                }
                // 8-11 address one 32-bit register chosen at run time: Rt2 is
                // the bank (0 low, 1 high) and Rt the value.
                8..=11 => {
                    let (bank_index, value) = (self.r[rt2], self.r[rt]);
                    if bank_index < 2 {
                        let alias = match opc1 {
                            8 => 0,
                            9 => 3,
                            10 => 1,
                            _ => 2,
                        };
                        bus.write32(
                            crate::bus::SIO_BASE + bank[bank_index as usize][alias],
                            value,
                        )?;
                    }
                }
                _ => return Ok(None),
            }
            return Ok(Some(2));
        }

        // `mcr p0, #opc1, Rt, c0, CRm`. Opc1 0-3 write a whole register or one
        // of its aliases, 5-7 set, clear or toggle the single pin named by Rt
        // in either bank.
        if hw1 & 0xff10 == 0xee00 {
            let opc1 = u32::from((hw1 >> 5) & 7);
            let (bank, half) = match crm {
                0 => (&OUT, 0),
                1 => (&OUT, 1),
                4 => (&OE, 0),
                5 => (&OE, 1),
                _ => return Ok(None),
            };
            match opc1 {
                0..=3 => {
                    let alias = match opc1 {
                        0 => 0,
                        1 => 3,
                        2 => 1,
                        _ => 2,
                    };
                    bus.write32(crate::bus::SIO_BASE + bank[half][alias], self.r[rt])?;
                }
                5..=7 => {
                    let pin = self.r[rt];
                    let bank = match crm {
                        0 => &OUT,
                        4 => &OE,
                        _ => return Ok(None),
                    };
                    if pin < 64 {
                        let alias = match opc1 {
                            5 => 3,
                            6 => 1,
                            _ => 2,
                        };
                        let mask = 1u32 << (pin & 31);
                        bus.write32(
                            crate::bus::SIO_BASE + bank[(pin >> 5) as usize][alias],
                            mask,
                        )?;
                    }
                }
                _ => return Ok(None),
            }
            return Ok(Some(2));
        }

        Ok(None)
    }

    /// The FPv5 single-precision FPU.
    ///
    /// Every encoding that names an `S` register lives in the coprocessor
    /// space `0xEC`/`0xED`/`0xEE`/`0xFE`. The load/store group and the
    /// register transfers are matched by their fixed bits; the arithmetic
    /// group by the opcode field once the register fields are masked out.
    /// Returns `None` when the halfwords are not a floating-point
    /// instruction, so the caller can report the encoding as undefined.
    fn execute_fpu<B: Bus>(
        &mut self,
        pc: u32,
        hw1: u16,
        hw2: u16,
        bus: &mut B,
    ) -> Result<Option<u32>, Fault> {
        // Single and doubleword loads, stores and block transfers. The
        // `0x0A`/`0x0B` selector picks `S` or `D` registers.
        if hw1 & 0x0e00 == 0x0c00 && matches!(hw2 & 0x0f00, 0x0a00 | 0x0b00) {
            self.control |= 4;
            return self.fpu_transfer(pc, hw1, hw2, bus).map(Some);
        }

        let is_e = hw1 & 0xff00 == 0xee00;
        let is_f = hw1 & 0xff00 == 0xfe00;

        // `VMOV` between a core register and a single-precision register.
        if is_e && matches!(hw1 & 0xfff0, 0xee00 | 0xee10) && hw2 & 0x0f1f == 0x0a10 {
            self.control |= 4;
            let rt = usize::from(hw2 >> 12);
            let vd = usize::from(((hw1 & 0xf) << 1) | ((hw2 >> 7) & 1));
            if hw1 & 0xfff0 == 0xee00 {
                self.s[vd] = f32::from_bits(self.r[rt]);
            } else {
                self.write_reg(rt, self.s[vd].to_bits());
            }
            return Ok(Some(3));
        }

        // `VMRS` and `VMSR`. The low nibble of the second halfword names the
        // special register; only `FPSCR` is writable here.
        if is_e && (hw1 == 0xeef1 || hw1 == 0xeee1) && hw2 & 0x0f7f == 0x0a10 {
            self.control |= 4;
            let rt = usize::from(hw2 >> 12);
            if hw1 == 0xeef1 {
                if rt == 15 {
                    let flags = (self.xpsr & !fpscr::NZCV) | (self.fpscr & fpscr::NZCV);
                    self.xpsr = flags;
                } else {
                    self.write_reg(rt, self.fpscr);
                }
            } else {
                self.fpscr = self.r[rt];
            }
            return Ok(Some(3));
        }

        // `MRC`/`MCR` to coprocessors 0-7. Arm leaves these
        // implementation-defined; the SDK's startup code enables CP4 and
        // reads it while identifying the core, and nothing depends on the
        // value that comes back.
        if is_e && matches!(hw1 & 0xfff0, 0xee00 | 0xee10) && (hw2 >> 8) & 0xf < 8 {
            let rt = usize::from(hw2 >> 12);
            if hw1 & 0xfff0 == 0xee10 && rt != 15 {
                self.write_reg(rt, 0);
            }
            return Ok(Some(3));
        }

        if !(is_e || is_f) || hw2 & 0x0f00 != 0x0a00 {
            return Ok(None);
        }

        let vd = usize::from(((hw2 >> 12) & 0xf) << 1 | ((hw1 >> 6) & 1));
        let vn = usize::from(((hw1 & 0xf) << 1) | ((hw2 >> 7) & 1));
        let vm = usize::from(((hw2 & 0xf) << 1) | ((hw2 >> 5) & 1));
        let bit6 = hw2 & 0x40 != 0;

        self.control |= 4;

        // Three-register operations. The low nibble of `hw1` is `Vn<4:1>`,
        // so it is masked out along with `Vd<0>`.
        let (d, n, m) = (self.s[vd], self.s[vn], self.s[vm]);
        match hw1 & 0xffb0 {
            0xee00 => {
                let product = self.fp_mul(n, m, false);
                self.s[vd] = self.fp_add(d, product, bit6);
                return Ok(Some(3));
            }
            0xee20 => {
                self.s[vd] = self.fp_mul(n, m, bit6);
                return Ok(Some(3));
            }
            0xee30 => {
                self.s[vd] = self.fp_add(n, m, bit6);
                return Ok(Some(3));
            }
            0xee80 => {
                self.s[vd] = self.fp_div(n, m);
                return Ok(Some(3));
            }
            0xeea0 => {
                self.s[vd] = self.fp_fma(n, m, d, bit6);
                return Ok(Some(3));
            }
            0xfe80 => {
                self.s[vd] = self.fp_max_min(n, m, !bit6);
                return Ok(Some(3));
            }
            _ => {}
        }

        // `VMOV.F32 Sd, #imm` shares the `0xB` row with the two-register
        // operations but has bit 6 of `hw2` clear; its two nibbles are the
        // halves of the eight-bit immediate.
        if hw1 & 0xffb0 == 0xeeb0 && !bit6 {
            let imm8 = (u32::from(hw1 & 0xf) << 4) | u32::from(hw2 & 0xf);
            self.s[vd] = f32::from_bits(expand_fp_imm(imm8));
            return Ok(Some(3));
        }

        // Two-register operations and the conversions. `Vd<0>` is `hw1` bit
        // 6, `Vm<4>` is `hw2` bit 5, and bit 7 of `hw2` separates the paired
        // forms (`VABS`/`VNEG`, `VCMP`/`VCMPE`, `VCVT`/`VCVTR`, ...).
        let odd = hw2 & 0x80 != 0;
        match hw1 & 0xffbf {
            0xeeb0 => {
                self.s[vd] = if odd {
                    // VABS is a sign-bit clear, not an arithmetic operation.
                    f32::from_bits(self.s[vm].to_bits() & 0x7fff_ffff)
                } else {
                    self.s[vm]
                };
                return Ok(Some(3));
            }
            0xeeb1 => {
                if odd {
                    let value = self.s[vm];
                    self.s[vd] = self.fp_sqrt(value);
                } else {
                    self.s[vd] = f32::from_bits(self.s[vm].to_bits() ^ 0x8000_0000);
                }
                return Ok(Some(3));
            }
            0xeeb4 | 0xeeb5 => {
                let value = if hw1 & 0xffbf == 0xeeb5 {
                    0.0
                } else {
                    self.s[vm]
                };
                self.fp_compare(self.s[vd], value, odd);
                return Ok(Some(3));
            }
            0xeeb8 => {
                let signed = odd;
                let bits = self.s[vm].to_bits();
                self.s[vd] = self.fp_from_int(bits, signed);
                return Ok(Some(3));
            }
            0xeebc => {
                let value = self.fp_input(self.s[vm]);
                let bits = self.fp_to_int(f64::from(value), false, !odd);
                self.s[vd] = f32::from_bits(bits);
                return Ok(Some(3));
            }
            0xeebd => {
                let value = self.fp_input(self.s[vm]);
                let bits = self.fp_to_int(f64::from(value), true, !odd);
                self.s[vd] = f32::from_bits(bits);
                return Ok(Some(3));
            }
            0xeeb6 => {
                let mode = if odd { 3 } else { 5 };
                let value = self.s[vm];
                self.s[vd] = self.fp_rint(value, mode);
                return Ok(Some(3));
            }
            0xeeb7 => {
                // VRINTX: the exact variant reports an inexact result.
                let value = self.s[vm];
                self.s[vd] = self.fp_rint(value, 6);
                return Ok(Some(3));
            }
            0xfeb8 => {
                let value = self.s[vm];
                self.s[vd] = self.fp_rint(value, 4);
                return Ok(Some(3));
            }
            0xfeb9 => {
                let value = self.s[vm];
                self.s[vd] = self.fp_rint(value, 0);
                return Ok(Some(3));
            }
            0xfeba => {
                let value = self.s[vm];
                self.s[vd] = self.fp_rint(value, 1);
                return Ok(Some(3));
            }
            0xfebb => {
                let value = self.s[vm];
                self.s[vd] = self.fp_rint(value, 2);
                return Ok(Some(3));
            }
            0xeeba | 0xeebb => {
                // Fixed-point to floating point: the integer is scaled down
                // by the number of fraction bits in the instruction.
                let fbits = fixed_bits(hw2);
                let bits = self.s[vm].to_bits();
                let wide = if hw1 & 0xffbf == 0xeeba {
                    f64::from(bits as i32)
                } else {
                    f64::from(bits)
                } / 2f64.powi(fbits);
                self.s[vd] = self.fp_round(wide, 0.0);
                return Ok(Some(3));
            }
            0xeebe | 0xeebf => {
                let value = self.fp_input(self.s[vm]);
                let scaled = f64::from(value) * 2f64.powi(fixed_bits(hw2));
                let bits = self.fp_to_int(scaled, hw1 & 0xffbf == 0xeebe, false);
                self.s[vd] = f32::from_bits(bits);
                return Ok(Some(3));
            }
            _ => {}
        }

        Ok(None)
    }

    /// Load and store instructions for `S` and `D` registers, including the
    /// block forms that `VPUSH`/`VPOP` are spelled with.
    fn fpu_transfer<B: Bus>(
        &mut self,
        pc: u32,
        hw1: u16,
        hw2: u16,
        bus: &mut B,
    ) -> Result<u32, Fault> {
        let rn = usize::from(hw1 & 0xf);
        let vd = (((hw2 >> 12) & 0xf) << 1 | ((hw1 >> 6) & 1)) as usize;
        let imm8 = u32::from(hw2 & 0xff);
        let double = hw2 & 0x0f00 == 0x0b00;
        let p = hw1 & 0x0100 != 0;
        let u = hw1 & 0x0080 != 0;
        let w = hw1 & 0x0020 != 0;
        let l = hw1 & 0x0010 != 0;
        let base = self.r[rn];

        // `P == U == 0` is the corner the block transfers leave free: the
        // two-word moves between a core register pair and `Dm`.
        if !p && !u {
            let rt = usize::from(hw2 >> 12);
            let rt2 = usize::from(hw1 & 0xf);
            let dm = usize::from(hw2 & 0xf);
            if !double {
                return Err(Fault::Undefined { pc, opcode: hw1 });
            }
            let lo = dm * 2;
            if l {
                self.write_reg(rt, self.s[lo].to_bits());
                self.write_reg(rt2, self.s[lo + 1].to_bits());
            } else {
                let low = self.r[rt];
                let high = self.r[rt2];
                self.s[lo] = f32::from_bits(low);
                self.s[lo + 1] = f32::from_bits(high);
            }
            return Ok(3);
        }

        // A single register with an unsigned eight-bit word offset.
        if p && !w {
            let offset = imm8 * 4;
            let addr = if u {
                base.wrapping_add(offset)
            } else {
                base.wrapping_sub(offset)
            };
            if double {
                // The register field already counts in words, so `vd` is the
                // first single register the doubleword occupies.
                let lo = vd;
                if lo + 1 >= 32 {
                    return Err(Fault::Undefined { pc, opcode: hw1 });
                }
                if l {
                    let low = load(bus, addr, 4)?;
                    let high = load(bus, addr.wrapping_add(4), 4)?;
                    self.s[lo] = f32::from_bits(low);
                    self.s[lo + 1] = f32::from_bits(high);
                } else {
                    store(bus, addr, self.s[lo].to_bits(), 4)?;
                    store(bus, addr.wrapping_add(4), self.s[lo + 1].to_bits(), 4)?;
                }
            } else if l {
                self.s[vd] = f32::from_bits(load(bus, addr, 4)?);
            } else {
                store(bus, addr, self.s[vd].to_bits(), 4)?;
            }
            return Ok(3);
        }

        // The block transfers. `P == 1` is decrement-before (the push form),
        // `P == 0` increment-after; the transfer count is in words.
        let count = imm8;
        let first = vd;
        if first as u32 + count > 32 {
            return Err(Fault::Undefined { pc, opcode: hw1 });
        }
        let size = count * 4;
        let start = if p { base.wrapping_sub(size) } else { base };
        let mut addr = start;
        for i in 0..count {
            let index = first + i as usize;
            if l {
                self.s[index] = f32::from_bits(load(bus, addr, 4)?);
            } else {
                store(bus, addr, self.s[index].to_bits(), 4)?;
            }
            addr = addr.wrapping_add(4);
        }
        if w {
            let final_sp = if p {
                base.wrapping_sub(size)
            } else {
                base.wrapping_add(size)
            };
            self.write_reg(rn, final_sp);
        }
        Ok(3)
    }

    /// Whether a value is one of the denormals. A zero exponent with a
    /// non-zero fraction is the whole test.
    fn fp_is_denormal(value: f32) -> bool {
        let bits = value.to_bits();
        bits >> 23 & 0xff == 0 && bits & 0x7f_ffff != 0
    }

    fn fp_is_nan(value: f32) -> bool {
        value.to_bits() >> 23 & 0xff == 0xff && value.to_bits() & 0x7f_ffff != 0
    }

    fn fp_is_signaling(value: f32) -> bool {
        Self::fp_is_nan(value) && value.to_bits() & 0x0040_0000 == 0
    }

    fn fp_default_nan() -> f32 {
        f32::from_bits(0x7fc0_0000)
    }

    /// Apply `FPSCR.FZ` to an operand: a denormal becomes a signed zero and
    /// records the input-denormal flag.
    fn fp_input(&mut self, value: f32) -> f32 {
        if Self::fp_is_denormal(value) && self.fpscr & fpscr::FZ != 0 {
            self.fpscr |= fpscr::IDC;
            return f32::from_bits(value.to_bits() & 0x8000_0000);
        }
        value
    }

    /// The result of an operation that has a NaN operand: the default NaN in
    /// default-NaN mode, otherwise the first NaN operand quieted. A signaling
    /// operand always raises the invalid-operation flag.
    fn fp_nan_result(&mut self, a: f32, b: f32) -> f32 {
        if Self::fp_is_signaling(a) || Self::fp_is_signaling(b) {
            self.fpscr |= fpscr::IOC;
        }
        if self.fpscr & fpscr::DN != 0 {
            return Self::fp_default_nan();
        }
        let nan = if Self::fp_is_nan(a) { a } else { b };
        f32::from_bits(nan.to_bits() | 0x0040_0000)
    }

    fn fp_add(&mut self, a: f32, b: f32, subtract: bool) -> f32 {
        let a = self.fp_input(a);
        let b = self.fp_input(b);
        if Self::fp_is_nan(a) || Self::fp_is_nan(b) {
            return self.fp_nan_result(a, b);
        }
        let wide = f64::from(a)
            + if subtract {
                -f64::from(b)
            } else {
                f64::from(b)
            };
        if wide.is_nan() {
            // Only an infinity meeting its opposite can land here.
            self.fpscr |= fpscr::IOC;
            return Self::fp_default_nan();
        }
        self.fp_round(wide, 0.0)
    }

    fn fp_mul(&mut self, a: f32, b: f32, negate: bool) -> f32 {
        let a = self.fp_input(a);
        let b = self.fp_input(b);
        if Self::fp_is_nan(a) || Self::fp_is_nan(b) {
            let result = self.fp_nan_result(a, b);
            return if negate {
                f32::from_bits(result.to_bits() ^ 0x8000_0000)
            } else {
                result
            };
        }
        if (a.is_infinite() && b == 0.0) || (b.is_infinite() && a == 0.0) {
            self.fpscr |= fpscr::IOC;
            return Self::fp_default_nan();
        }
        let wide = f64::from(a) * f64::from(b);
        self.fp_round(if negate { -wide } else { wide }, 0.0)
    }

    fn fp_div(&mut self, a: f32, b: f32) -> f32 {
        let a = self.fp_input(a);
        let b = self.fp_input(b);
        if Self::fp_is_nan(a) || Self::fp_is_nan(b) {
            return self.fp_nan_result(a, b);
        }
        if a.is_infinite() && b.is_infinite() {
            self.fpscr |= fpscr::IOC;
            return Self::fp_default_nan();
        }
        if b == 0.0 {
            if a == 0.0 {
                self.fpscr |= fpscr::IOC;
                return Self::fp_default_nan();
            }
            if !a.is_infinite() {
                self.fpscr |= fpscr::DZC;
            }
            let negative = a.is_sign_negative() != b.is_sign_negative();
            return if negative {
                f32::NEG_INFINITY
            } else {
                f32::INFINITY
            };
        }
        self.fp_round(f64::from(a) / f64::from(b), 0.0)
    }

    fn fp_sqrt(&mut self, value: f32) -> f32 {
        let value = self.fp_input(value);
        if Self::fp_is_nan(value) {
            return self.fp_nan_result(value, value);
        }
        if value < 0.0 {
            self.fpscr |= fpscr::IOC;
            return Self::fp_default_nan();
        }
        self.fp_round(f64::from(value).sqrt(), 0.0)
    }

    /// `VFMA`/`VFMS`: the multiply and the add are one rounding step, so the
    /// exact product is kept in binary64 and the addition's error term is
    /// handed to the rounder.
    fn fp_fma(&mut self, a: f32, b: f32, c: f32, subtract_product: bool) -> f32 {
        let a = self.fp_input(a);
        let b = self.fp_input(b);
        let c = self.fp_input(c);
        if Self::fp_is_nan(a) || Self::fp_is_nan(b) || Self::fp_is_nan(c) {
            let other = if Self::fp_is_nan(b) { b } else { c };
            return self.fp_nan_result(a, other);
        }
        if (a.is_infinite() && b == 0.0) || (b.is_infinite() && a == 0.0) {
            self.fpscr |= fpscr::IOC;
            return Self::fp_default_nan();
        }
        let product = f64::from(a) * f64::from(b);
        let product = if subtract_product { -product } else { product };
        let addend = f64::from(c);
        let sum = product + addend;
        if sum.is_nan() {
            self.fpscr |= fpscr::IOC;
            return Self::fp_default_nan();
        }
        if !product.is_finite() || !addend.is_finite() {
            return self.fp_round(sum, 0.0);
        }
        // Knuth's TwoSum: `sum + error` is exactly the product plus addend.
        let product_virtual = sum - addend;
        let addend_virtual = sum - product_virtual;
        let error = (product - product_virtual) + (addend - addend_virtual);
        self.fp_round(sum, error)
    }

    /// `VMAXNM`/`VMINNM`, the IEEE 754-2008 number forms: a quiet NaN
    /// operand is ignored in favour of the other value.
    fn fp_max_min(&mut self, a: f32, b: f32, max: bool) -> f32 {
        let a = self.fp_input(a);
        let b = self.fp_input(b);
        let a_nan = Self::fp_is_nan(a);
        let b_nan = Self::fp_is_nan(b);
        if a_nan || b_nan {
            if Self::fp_is_signaling(a) || Self::fp_is_signaling(b) {
                self.fpscr |= fpscr::IOC;
            }
            if a_nan && b_nan {
                return if self.fpscr & fpscr::DN != 0 {
                    Self::fp_default_nan()
                } else {
                    self.fp_nan_result(a, b)
                };
            }
            return if a_nan { b } else { a };
        }
        if a == b {
            if a == 0.0 {
                // The two zeros compare equal; the sign still picks the
                // result the IEEE operation names.
                return if max { 0.0 } else { -0.0 };
            }
            return a;
        }
        if max == (a > b) { a } else { b }
    }

    /// `VCMP`/`VCMPE`. The flags go straight into `FPSCR`, where a following
    /// `VMRS APSR_nzcv, FPSCR` picks them up for a conditional branch.
    fn fp_compare(&mut self, a: f32, b: f32, signal: bool) {
        let a = self.fp_input(a);
        let b = self.fp_input(b);
        let mut flags = 0;
        if Self::fp_is_nan(a) || Self::fp_is_nan(b) {
            if signal || Self::fp_is_signaling(a) || Self::fp_is_signaling(b) {
                flags |= fpscr::IOC;
            }
            // Unordered: C and V set, N and Z clear.
            flags |= fpscr::C | fpscr::V;
        } else if a < b {
            flags |= fpscr::N;
        } else if a == b {
            flags |= fpscr::Z | fpscr::C;
        } else {
            flags |= fpscr::C;
        }
        self.fpscr = (self.fpscr & !fpscr::NZCV) | flags;
    }

    /// A floating-point to integer conversion. `VCVT` rounds toward zero;
    /// `VCVTR` (and the fixed-point forms' scaled value) follows
    /// `FPSCR.RMode`. Out-of-range values saturate and raise the invalid
    /// flag, which is the ARMv8 behaviour.
    fn fp_to_int(&mut self, wide: f64, unsigned: bool, use_fpscr: bool) -> u32 {
        if wide.is_nan() {
            self.fpscr |= fpscr::IOC;
            return 0;
        }
        let rounded = if use_fpscr {
            match (self.fpscr & fpscr::RMODE_MASK) >> fpscr::RMODE_SHIFT {
                1 => wide.ceil(),
                2 => wide.floor(),
                3 => wide.trunc(),
                _ => wide.round_ties_even(),
            }
        } else {
            wide.trunc()
        };
        if unsigned {
            if rounded <= 0.0 {
                return 0;
            }
            if rounded >= 4_294_967_296.0 {
                self.fpscr |= fpscr::IOC;
                return u32::MAX;
            }
            rounded as u32
        } else if rounded < -2_147_483_648.0 {
            self.fpscr |= fpscr::IOC;
            i32::MIN as u32
        } else if rounded > 2_147_483_647.0 {
            self.fpscr |= fpscr::IOC;
            i32::MAX as u32
        } else {
            rounded as i32 as u32
        }
    }

    fn fp_from_int(&mut self, bits: u32, signed: bool) -> f32 {
        let wide = if signed {
            f64::from(bits as i32)
        } else {
            f64::from(bits)
        };
        self.fp_round(wide, 0.0)
    }

    /// `VRINT*`. `mode` selects the rounding: 0 nearest-even, 1 toward
    /// +infinity, 2 toward -infinity, 3 toward zero, 4 nearest away from
    /// zero, 5 the FPSCR mode, 6 the FPSCR mode with an inexact report.
    fn fp_rint(&mut self, value: f32, mode: u8) -> f32 {
        let value = self.fp_input(value);
        if Self::fp_is_nan(value) {
            return self.fp_nan_result(value, value);
        }
        let wide = f64::from(value);
        let rounded = match mode {
            0 => wide.round_ties_even(),
            1 => wide.ceil(),
            2 => wide.floor(),
            3 => wide.trunc(),
            4 => wide.round(),
            _ => match (self.fpscr & fpscr::RMODE_MASK) >> fpscr::RMODE_SHIFT {
                1 => wide.ceil(),
                2 => wide.floor(),
                3 => wide.trunc(),
                _ => wide.round_ties_even(),
            },
        };
        if mode == 6 && rounded != wide {
            self.fpscr |= fpscr::IXC;
        }
        self.fp_round(rounded, 0.0)
    }

    /// Round binary64 to single precision under the `FPSCR` rounding mode,
    /// setting the cumulative flags the operation raised.
    ///
    /// `extra` is the exact error of the finite value when the caller has
    /// one (the fused multiply-add); its sign only matters when the value
    /// falls exactly on a midpoint, which is precisely where the extra term
    /// decides the direction.
    fn fp_round(&mut self, value: f64, extra: f64) -> f32 {
        if value.is_infinite() {
            return if value.is_sign_negative() {
                f32::NEG_INFINITY
            } else {
                f32::INFINITY
            };
        }
        let mode = (self.fpscr & fpscr::RMODE_MASK) >> fpscr::RMODE_SHIFT;
        let bits = value.to_bits();
        let negative = bits >> 63 != 0;
        let exponent = ((bits >> 52) & 0x7ff) as i32;
        let fraction = bits & 0x000f_ffff_ffff_ffff;
        let (mantissa, exp2) = if exponent == 0 {
            (fraction, -1074)
        } else {
            (fraction | (1u64 << 52), exponent - 1075)
        };
        let sign = if negative { 0x8000_0000 } else { 0 };
        if mantissa == 0 {
            return f32::from_bits(sign);
        }
        // The value is `mantissa * 2^exp2`. Binary64 carries 53 significand
        // bits and single precision 24, so at least 29 low bits always go.
        let leading = mantissa.leading_zeros() as i32;
        let exp = (63 - leading) + exp2;
        let unbiased = exp.max(-126);
        let discard = (unbiased - 23) - exp2;
        let (mut n, guard, sticky) = if discard >= 64 {
            (0u64, false, true)
        } else {
            let shift = discard as u32;
            let n = mantissa >> shift;
            let guard = (mantissa >> (shift - 1)) & 1 != 0;
            let sticky = mantissa & ((1u64 << (shift - 1)) - 1) != 0;
            (n, guard, sticky)
        };
        let extra = if extra > 0.0 {
            1
        } else if extra < 0.0 {
            -1
        } else {
            0
        };
        let beyond = guard || sticky || extra != 0;
        let increment = match mode {
            1 => !negative && beyond,
            2 => negative && beyond,
            3 => false,
            _ => {
                if !guard {
                    false
                } else if sticky || extra > 0 {
                    true
                } else if extra < 0 {
                    false
                } else {
                    n & 1 != 0
                }
            }
        };
        if increment {
            n += 1;
        }
        let mut unbiased = unbiased;
        if n == 1 << 24 {
            n >>= 1;
            unbiased += 1;
        }
        if beyond {
            self.fpscr |= fpscr::IXC;
        }
        if unbiased > 127 {
            self.fpscr |= fpscr::OFC | fpscr::IXC;
            let finite = mode == 3 || (mode == 1 && negative) || (mode == 2 && !negative);
            let magnitude = if finite { f32::MAX } else { f32::INFINITY };
            return if negative { -magnitude } else { magnitude };
        }
        if n == 0 {
            return f32::from_bits(sign);
        }
        if n < 1 << 23 {
            // The result is a denormal, in units of 2^-149.
            if beyond {
                self.fpscr |= fpscr::UFC;
            }
            let result = f32::from_bits(sign | n as u32);
            return self.fp_flush(result);
        }
        let result =
            f32::from_bits(sign | ((unbiased + 127) as u32) << 23 | (n as u32 & 0x7f_ffff));
        self.fp_flush(result)
    }

    /// Apply `FPSCR.FZ` to a result that came out denormal.
    fn fp_flush(&mut self, value: f32) -> f32 {
        if self.fpscr & fpscr::FZ != 0 && Self::fp_is_denormal(value) {
            self.fpscr |= fpscr::UFC | fpscr::IXC;
            return f32::from_bits(value.to_bits() & 0x8000_0000);
        }
        value
    }

    /// Apply a data-processing opcode shared by the immediate and
    /// shifted-register forms.
    ///
    /// `shift_carry` is the carry-out of a shifted operand, which only reaches
    /// `C` when the instruction sets flags: an `AND.W` without `S` must leave
    /// `C` alone, and `ADC`/`SBC` read the flag from before their own operand
    /// was shifted. The firmware's `mp_setup_code_state_helper` branches on a
    /// `CMP` right after a flag-preserving `ADD.W` with a shifted operand, so
    /// leaking the shifter carry there turns `n_args > n_pos_args` false and
    /// every call raises `TypeError`.
    #[allow(clippy::too_many_arguments)]
    fn data_processing<B: Bus>(
        &mut self,
        op: u16,
        set_flags: bool,
        a: u32,
        b: u32,
        rd: usize,
        shift_carry: Option<bool>,
        _bus: &mut B,
        pc: u32,
    ) -> Result<u32, Fault> {
        let saved = self.xpsr & (psr::N | psr::Z | psr::C | psr::V);
        let carry_in = self.flag(psr::C);
        let value = match op {
            0 => a & b,
            1 => a & !b,
            2 => a | b,
            3 => a | !b,
            4 => a ^ b,
            8 => self.add_with_carry(a, b, false),
            10 => self.add_with_carry(a, b, carry_in),
            11 => self.add_with_carry(a, !b, carry_in),
            13 => self.sub_flags(a, b),
            14 => self.sub_flags(b, a),
            _ => {
                return Err(Fault::Undefined { pc, opcode: op });
            }
        };
        let compares = rd == 15;
        if compares || set_flags {
            if matches!(op, 0..=4) {
                self.set_nz(value);
                if let Some(carry) = shift_carry {
                    self.set_c(carry);
                }
            }
        } else {
            // The arithmetic forms set their flags unconditionally on the way
            // to the result; without `S` they are put back.
            self.xpsr = (self.xpsr & !(psr::N | psr::Z | psr::C | psr::V)) | saved;
        }
        if !compares {
            self.write_reg(rd, value);
        }
        Ok(3)
    }

    /// Read a general-purpose register, substituting `PC + 4` for `r[15]` the
    /// way a running instruction sees it.
    fn reg_or_pc(&self, index: usize, pc: u32) -> u32 {
        if index == 15 {
            pc.wrapping_add(4)
        } else {
            self.r[index]
        }
    }

    /// Write a general-purpose register, keeping the two stack banks coherent
    /// and forcing the PC into Thumb state.
    fn write_reg(&mut self, index: usize, value: u32) {
        match index {
            13 => {
                self.r[13] = value;
                self.sync_sp();
            }
            15 => self.r[15] = value & !1,
            _ => self.r[index] = value,
        }
    }

    /// Load a value into the PC, or, when the value is an `EXC_RETURN`, pop
    /// the stacked frame and resume the interrupted thread.
    ///
    /// Real firmware leaves a handler with any of `bx lr`, `pop {..., pc}` or
    /// `mov pc, lr`, so the check belongs on every path that writes the PC.
    /// Treating `0xffff_fff9` as a branch would send the next fetch into the
    /// reserved page at `0xffff_fff8` instead of returning.
    fn jump_or_return<B: Bus>(&mut self, bus: &mut B, target: u32) -> Result<(), Fault> {
        if is_exc_return(target) {
            self.return_from_exception(bus, target)
        } else {
            self.r[15] = target & !1;
            Ok(())
        }
    }

    /// Copy the active stack pointer back into whichever bank it belongs to.
    fn sync_sp(&mut self) {
        if self.control & 2 != 0 && !self.in_handler() {
            self.psp = self.r[13];
        } else {
            self.msp = self.r[13];
        }
    }

    fn flag(&self, mask: u32) -> bool {
        self.xpsr & mask != 0
    }

    fn set_flag(&mut self, mask: u32, on: bool) {
        if on {
            self.xpsr |= mask;
        } else {
            self.xpsr &= !mask;
        }
    }

    fn set_c(&mut self, on: bool) {
        self.set_flag(psr::C, on);
    }

    fn set_nz(&mut self, value: u32) {
        self.set_flag(psr::Z, value == 0);
        self.set_flag(psr::N, value & 0x8000_0000 != 0);
    }

    /// Add two operands and a carry, setting all four flags from the result.
    fn add_with_carry(&mut self, x: u32, y: u32, carry_in: bool) -> u32 {
        let (sum, carry1) = x.overflowing_add(y);
        let (result, carry2) = sum.overflowing_add(u32::from(carry_in));
        let overflow = ((x ^ result) & (y ^ result) & 0x8000_0000) != 0;
        self.set_flag(psr::C, carry1 || carry2);
        self.set_flag(psr::V, overflow);
        self.set_nz(result);
        result
    }

    /// Subtract by adding the complement with the carry set, which yields the
    /// architectural flag meanings (C set means no borrow).
    fn sub_flags(&mut self, x: u32, y: u32) -> u32 {
        self.add_with_carry(x, !y, true)
    }

    /// Apply a register-controlled shift and retire it into `rd`.
    fn write_shift(&mut self, rd: usize, value: u32, amount: u32, kind: Shift) {
        let (result, carry) = shift_reg(value, amount, kind);
        self.set_nz(result);
        if let Some(carry) = carry {
            self.set_c(carry);
        }
        self.write_reg(rd, result);
    }

    /// Whether a `B<cond>` condition holds, for condition codes 0 through 13.
    fn condition(&self, cond: u16) -> bool {
        let n = self.flag(psr::N);
        let z = self.flag(psr::Z);
        let c = self.flag(psr::C);
        let v = self.flag(psr::V);
        match cond {
            0 => z,
            1 => !z,
            2 => c,
            3 => !c,
            4 => n,
            5 => !n,
            6 => v,
            7 => !v,
            8 => c && !z,
            9 => !c || z,
            10 => n == v,
            11 => n != v,
            12 => !z && n == v,
            13 => z || n != v,
            _ => false,
        }
    }

    /// Enter `vector` as an exception: stack the thread context, set `IPSR`,
    /// leave `EXC_RETURN` in `LR` and branch to the handler.
    ///
    /// The stacked frame is the architectural one (`r0-r3, r12, lr, pc,
    /// xpsr`), aligned down to eight bytes with the alignment flag in `xPSR`
    /// bit 9 the way hardware records it. When the interrupted context had
    /// the FPU active, the frame grows to 0x68 bytes and carries `S0`-`S15`
    /// and `FPSCR` above the integer registers; `EXC_RETURN` bit 4 tells the
    /// handler which frame it is looking at.
    pub fn enter_exception<B: Bus>(&mut self, bus: &mut B, vector: u16) -> Result<(), Fault> {
        let mut frame = [
            self.r[0], self.r[1], self.r[2], self.r[3], self.r[12], self.r[14], self.r[15],
            self.xpsr,
        ];
        let fp = self.control & 4 != 0;
        // Always MSP in handler mode, and handler mode is what this call
        // establishes.
        let mut sp = self.msp;
        let adjusted = !sp.is_multiple_of(8);
        if adjusted {
            sp &= !7;
        }
        // The flag describes this entry, not the one before it: bit 9 of the
        // live xPSR survives an exception return, so copying it into the frame
        // would make an aligned entry claim that four bytes were taken when
        // they were not, and every such return would add four to SP.
        frame[7] = (frame[7] & !(1 << 9)) | if adjusted { 1 << 9 } else { 0 };
        // `ITSTATE` is part of the frame: hardware captures it there and
        // clears it, so the handler's first instructions are not predicated by
        // the `IT` block the interrupt landed in, and an exception return puts
        // the block back where it was.
        frame[7] = xpsr_with_it(frame[7], self.it);
        self.it = 0;
        self.xpsr = (self.xpsr & !(1 << 9)) | (frame[7] & (1 << 9));
        sp -= if fp { 0x68 } else { 32 };
        for (i, word) in frame.iter().enumerate() {
            bus.write32(sp + 4 * i as u32, *word)?;
        }
        if fp {
            for (i, value) in self.s.iter().take(16).enumerate() {
                bus.write32(sp + 0x20 + 4 * i as u32, value.to_bits())?;
            }
            bus.write32(sp + 0x60, self.fpscr)?;
            // The word above FPSCR is reserved and the hardware leaves it
            // alone; writing zero keeps a later frame pop from reading
            // whatever happened to be there.
            bus.write32(sp + 0x64, 0)?;
            // The handler starts with its own floating-point context.
            self.control &= !4;
        }
        self.msp = sp;
        self.r[13] = sp;
        self.r[14] = if fp {
            EXC_RETURN_MSP_FP
        } else {
            EXC_RETURN_MSP
        };
        self.exception = vector;
        self.xpsr = (self.xpsr & !psr::IPSR_MASK) | u32::from(vector & psr::IPSR_MASK as u16);
        self.xpsr |= psr::T;
        let vtor = bus.read32(0xe000_ed08)? & !3;
        self.r[15] = bus.read32(vtor + u32::from(vector) * 4)? & !1;
        self.waiting = false;
        Ok(())
    }

    /// Leave an exception through `EXC_RETURN`: pop the frame and resume the
    /// thread, or return to a nested handler.
    pub fn return_from_exception<B: Bus>(
        &mut self,
        bus: &mut B,
        exc_return: u32,
    ) -> Result<(), Fault> {
        // Bit 2 says the frame is on PSP; bit 3 clear means it returns to a
        // handler rather than to the thread. v1 has no nested handlers, so a
        // frame is always popped back to thread mode.
        let use_psp = exc_return & 0x4 != 0;
        // Bit 4 clear: the frame also holds S0-S15 and FPSCR.
        let fp = exc_return & 0x10 == 0;
        let mut sp = if use_psp { self.psp } else { self.msp };
        let base = sp;
        let mut frame = [0u32; 8];
        for (i, word) in frame.iter_mut().enumerate() {
            *word = bus.read32(sp + 4 * i as u32)?;
        }
        if fp {
            for (i, value) in self.s.iter_mut().take(16).enumerate() {
                *value = f32::from_bits(bus.read32(base + 0x20 + 4 * i as u32)?);
            }
            self.fpscr = bus.read32(base + 0x60)?;
            self.control |= 4;
        }
        sp += if fp { 0x68 } else { 32 } + if frame[7] & (1 << 9) != 0 { 4 } else { 0 };
        if use_psp {
            self.psp = sp;
        } else {
            self.msp = sp;
        }
        self.r[0] = frame[0];
        self.r[1] = frame[1];
        self.r[2] = frame[2];
        self.r[3] = frame[3];
        self.r[12] = frame[4];
        self.r[14] = frame[5];
        self.r[15] = frame[6] & !1;
        self.it = it_from_xpsr(frame[7]);
        self.xpsr = (frame[7] & !(psr::IPSR_MASK | IT_STATE_BITS)) | psr::T;
        self.exception = 0;
        self.r[13] = if self.control & 2 != 0 {
            self.psp
        } else {
            self.msp
        };
        Ok(())
    }
}

/// Whether a 16-bit encoding carries a fixed `S` bit, which ARM suppresses
/// inside an `IT` block. That covers the shift, add/subtract and
/// data-processing register groups in the `0x0000` block, the
/// `MOVS`/`ADDS`/`SUBS` immediates in `0x2000`-`0x3fff`, and the
/// data-processing register group at `0x4000`. The high-register group at
/// `0x4400` has no `S` bit at all, so it is outside this.
///
/// `CMP`, `CMN` and `TST` are the documented exceptions: they have no
/// flag-preserving form to fall back on, so an `IT` block leaves them setting
/// the flags. The comparison immediates are all of `0x2800`-`0x2fff`; the
/// register forms are the `TST`, `CMP` and `CMN` ops of the `0x4000` group.
fn it_suppresses_flags(hw: u16) -> bool {
    if (0x2800..0x3000).contains(&hw) {
        return false;
    }
    if (0x4000..0x4400).contains(&hw) {
        return !matches!((hw >> 6) & 0xf, 0b1000 | 0b1010 | 0b1011);
    }
    hw < 0x4400
}

/// The offset a wide branch encodes: `S`, the two inverted `J` bits and the
/// two immediate halves, sign-extended from bit 24 (or bit 20 for the 21-bit
/// conditional form).
fn branch_offset(s: u32, j1: u32, j2: u32, imm_high: u32, imm11: u32, low: u32) -> u32 {
    let i1 = 1 - (j1 ^ s);
    let i2 = 1 - (j2 ^ s);
    let imm = (s << 24) | (i1 << 23) | (i2 << 22) | (imm_high << 12) | (imm11 << 1) | low;
    sign_extend(imm, 25)
}

/// The number of fraction bits in a fixed-point `VCVT`: the five-bit
/// immediate counts significand bits, so the fraction is what is left of a
/// 32-bit word.
fn fixed_bits(hw2: u16) -> i32 {
    let imm5 = i32::from(((hw2 & 0xf) << 1) | ((hw2 >> 5) & 1));
    32 - imm5
}

/// Expand the eight-bit floating-point immediate of `VMOV.F32` into the bit
/// pattern it names: sign, a biased exponent built from one inverted and five
/// repeated bits, and the low fraction nibble.
fn expand_fp_imm(imm8: u32) -> u32 {
    let sign = (imm8 >> 7) & 1;
    let exponent_bit = (imm8 >> 6) & 1;
    let exponent = ((1 - exponent_bit) << 7) | ((0x1f * exponent_bit) << 2) | ((imm8 >> 4) & 3);
    (sign << 31) | (exponent << 23) | ((imm8 & 0xf) << 19)
}

/// Sign-extend the low `bits` of `value` to a full word.
fn sign_extend(value: u32, bits: u32) -> u32 {
    let shift = 32 - bits;
    ((value << shift) as i32 >> shift) as u32
}

/// `ThumbExpandImm`: the twelve-bit immediate a data-processing instruction
/// carries, either a repeated byte or `0x80|imm8` rotated right.
fn expand_imm(imm12: u32) -> u32 {
    let imm8 = imm12 & 0xff;
    if imm12 & 0xc00 == 0 {
        match (imm12 >> 8) & 3 {
            0 => imm8,
            1 => imm8 | (imm8 << 16),
            2 => (imm8 << 8) | (imm8 << 24),
            _ => imm8 * 0x0101_0101,
        }
    } else {
        // The rotation is `imm12<11:7>`: the `i` bit above `imm3`, then
        // `imm3`, then the top bit of `imm8`.
        (0x80 | imm8).rotate_right((imm12 >> 7) & 0x1f)
    }
}

/// Sign-extend a loaded byte or halfword.
fn sign(value: u32, width: u32) -> u32 {
    if width == 1 { sx8(value) } else { sx16(value) }
}

/// A field mask of `width` bits starting at `lsb`.
fn bit_mask(lsb: u32, width: u32) -> u32 {
    let field = if width >= 32 {
        u32::MAX
    } else {
        (1u32 << width) - 1
    };
    field << lsb
}

/// The four shifts a data-processing instruction can perform. The immediate
/// forms never use `Ror`, which has no immediate encoding in ARMv6-M.
#[derive(Clone, Copy)]
enum Shift {
    Lsl,
    Lsr,
    Asr,
    Ror,
}

/// Shift by an immediate, returning the result and the carry the instruction
/// should install (or `None` when the shift is defined to leave `C` alone).
fn shift_imm(value: u32, imm: u32, kind: Shift) -> (u32, Option<bool>) {
    match kind {
        Shift::Lsl => {
            if imm == 0 {
                (value, None)
            } else {
                (
                    value.wrapping_shl(imm),
                    Some((value >> (32 - imm)) & 1 != 0),
                )
            }
        }
        Shift::Lsr => {
            // An encoded shift of zero means thirty-two.
            let n = if imm == 0 { 32 } else { imm };
            if n == 32 {
                (0, Some(value & 0x8000_0000 != 0))
            } else {
                (value >> n, Some((value >> (n - 1)) & 1 != 0))
            }
        }
        Shift::Asr => {
            let n = if imm == 0 { 32 } else { imm };
            if n == 32 {
                (
                    ((value as i32) >> 31) as u32,
                    Some(value & 0x8000_0000 != 0),
                )
            } else {
                (
                    ((value as i32) >> n) as u32,
                    Some((value >> (n - 1)) & 1 != 0),
                )
            }
        }
        Shift::Ror => (value.rotate_right(imm & 31), None),
    }
}

/// Shift by a register's low byte. Shifts of zero leave the carry unchanged,
/// while shifts of thirty-two or more produce zero or the sign fill.
fn shift_reg(value: u32, amount: u32, kind: Shift) -> (u32, Option<bool>) {
    let n = amount & 0xff;
    match kind {
        Shift::Lsl => match n {
            0 => (value, None),
            1..=31 => (value << n, Some((value >> (32 - n)) & 1 != 0)),
            32 => (0, Some(value & 1 != 0)),
            _ => (0, Some(false)),
        },
        Shift::Lsr => match n {
            0 => (value, None),
            1..=31 => (value >> n, Some((value >> (n - 1)) & 1 != 0)),
            32 => (0, Some(value & 0x8000_0000 != 0)),
            _ => (0, Some(false)),
        },
        Shift::Asr => match n {
            0 => (value, None),
            1..=31 => (
                ((value as i32) >> n) as u32,
                Some((value >> (n - 1)) & 1 != 0),
            ),
            _ => (
                ((value as i32) >> 31) as u32,
                Some(value & 0x8000_0000 != 0),
            ),
        },
        Shift::Ror => {
            if n == 0 {
                (value, None)
            } else {
                (
                    value.rotate_right(n & 31),
                    Some((value >> ((n - 1) & 31)) & 1 != 0),
                )
            }
        }
    }
}

/// The bits of `xPSR` that hold `ITSTATE`: `IT[7:6]` in 26:25 and `IT[5:0]`
/// in 15:10.
const IT_STATE_BITS: u32 = 0x0600_0000 | 0x0000_fc00;

/// The `xPSR` an exception frame records: `ITSTATE` travels in the frame, not
/// in the live state, so a handler starts outside any `IT` block even when
/// the interrupt landed in the middle of one.
fn xpsr_with_it(xpsr: u32, it: u8) -> u32 {
    let it = u32::from(it);
    (xpsr & !IT_STATE_BITS) | ((it & 0xc0) << 19) | ((it & 0x3f) << 10)
}

/// `ITSTATE` out of a restored `xPSR`.
fn it_from_xpsr(xpsr: u32) -> u8 {
    ((((xpsr >> 19) & 3) << 6) | ((xpsr >> 10) & 0x3f)) as u8
}

/// The `EXC_RETURN` values ARMv6-M recognises as "return from exception".
fn is_exc_return(value: u32) -> bool {
    matches!(
        value,
        0xffff_ffe1 | 0xffff_ffe9 | 0xffff_ffed | 0xffff_fff1 | 0xffff_fff9 | 0xffff_fffd
    )
}

fn sx8(value: u32) -> u32 {
    (value as u8 as i8) as i32 as u32
}

fn sx16(value: u32) -> u32 {
    (value as u16 as i16) as i32 as u32
}

/// A load with the architectural alignment rule applied before the bus is
/// asked, so an unaligned word or halfword faults regardless of the backend.
fn load<B: Bus>(bus: &mut B, addr: u32, width: u32) -> Result<u32, Fault> {
    match width {
        1 => bus.read8(addr),
        2 => bus.read16(addr),
        4 => bus.read32(addr),
        _ => Err(Fault::Bus { addr, write: false }),
    }
}

fn store<B: Bus>(bus: &mut B, addr: u32, value: u32, width: u32) -> Result<(), Fault> {
    match width {
        1 => bus.write8(addr, value),
        2 => bus.write16(addr, value),
        4 => bus.write32(addr, value),
        _ => Err(Fault::Bus { addr, write: true }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOW_SIZE: usize = 0x0002_0000;
    const SRAM_BASE: u32 = 0x2000_0000;
    const SRAM_SIZE: usize = 0x0001_0000;
    const SIO_BASE: u32 = 0xd000_0000;

    /// Two flat regions, the low one for code and literal data and the high one
    /// for the stack, with the same alignment rules as the real bus. The SIO
    /// window is plain storage: these tests check the traffic the coprocessor
    /// puts on the bus, not what SIO does with it.
    struct TestBus {
        low: Vec<u8>,
        sram: Vec<u8>,
        sio: [u32; 0x1000 / 4],
    }

    impl TestBus {
        fn new() -> Self {
            Self {
                low: vec![0; LOW_SIZE],
                sram: vec![0; SRAM_SIZE],
                sio: [0; 0x1000 / 4],
            }
        }

        fn region(&self, addr: u32, len: usize) -> Option<&[u8]> {
            if (addr as usize) < LOW_SIZE {
                self.low.get(addr as usize..addr as usize + len)
            } else if (SRAM_BASE..SRAM_BASE + SRAM_SIZE as u32).contains(&addr) {
                let offset = (addr - SRAM_BASE) as usize;
                self.sram.get(offset..offset + len)
            } else {
                None
            }
        }

        fn region_mut(&mut self, addr: u32, len: usize) -> Option<&mut [u8]> {
            if (addr as usize) < LOW_SIZE {
                self.low.get_mut(addr as usize..addr as usize + len)
            } else if (SRAM_BASE..SRAM_BASE + SRAM_SIZE as u32).contains(&addr) {
                let offset = (addr - SRAM_BASE) as usize;
                self.sram.get_mut(offset..offset + len)
            } else {
                None
            }
        }

        fn place(&mut self, addr: u32, bytes: &[u8]) {
            let slice = self
                .region_mut(addr, bytes.len())
                .expect("placement inside mapped memory");
            slice.copy_from_slice(bytes);
        }
    }

    impl Bus for TestBus {
        fn read8(&mut self, addr: u32) -> Result<u32, Fault> {
            self.region(addr, 1)
                .map(|bytes| u32::from(bytes[0]))
                .ok_or(Fault::Bus { addr, write: false })
        }

        fn read16(&mut self, addr: u32) -> Result<u32, Fault> {
            if addr & 1 != 0 {
                return Err(Fault::Bus { addr, write: false });
            }
            let bytes = self
                .region(addr, 2)
                .ok_or(Fault::Bus { addr, write: false })?;
            Ok(u32::from(u16::from_le_bytes([bytes[0], bytes[1]])))
        }

        fn read32(&mut self, addr: u32) -> Result<u32, Fault> {
            // Exception entry reads VTOR from the private peripheral bus; this
            // harness puts the vector table at zero.
            if addr == 0xe000_ed08 {
                return Ok(0);
            }
            if (SIO_BASE..SIO_BASE + 0x1000).contains(&addr) {
                return Ok(self.sio[(addr - SIO_BASE) as usize / 4]);
            }
            if addr & 3 != 0 {
                return Err(Fault::Bus { addr, write: false });
            }
            let bytes = self
                .region(addr, 4)
                .ok_or(Fault::Bus { addr, write: false })?;
            Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }

        fn write8(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
            self.region_mut(addr, 1)
                .map(|bytes| bytes[0] = value as u8)
                .ok_or(Fault::Bus { addr, write: true })
        }

        fn write16(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
            if addr & 1 != 0 {
                return Err(Fault::Bus { addr, write: true });
            }
            let bytes = self
                .region_mut(addr, 2)
                .ok_or(Fault::Bus { addr, write: true })?;
            bytes.copy_from_slice(&(value as u16).to_le_bytes());
            Ok(())
        }

        fn write32(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
            if (SIO_BASE..SIO_BASE + 0x1000).contains(&addr) {
                self.sio[(addr - SIO_BASE) as usize / 4] = value;
                return Ok(());
            }
            if addr & 3 != 0 {
                return Err(Fault::Bus { addr, write: true });
            }
            let bytes = self
                .region_mut(addr, 4)
                .ok_or(Fault::Bus { addr, write: true })?;
            bytes.copy_from_slice(&value.to_le_bytes());
            Ok(())
        }
    }

    /// The little-endian bytes of one 16-bit instruction halfword.
    fn hw(x: u16) -> [u8; 2] {
        x.to_le_bytes()
    }

    fn core_at(pc: u32) -> Core {
        let mut core = Core::new();
        core.r[15] = pc;
        core
    }

    #[test]
    fn adds_produces_a_carry() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0x1888)); // adds r0, r1, r2
        let mut core = core_at(0x100);
        core.r[1] = 0xffff_ffff;
        core.r[2] = 1;

        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[0], 0);
        assert_ne!(core.xpsr & psr::C, 0, "carry out");
        assert_ne!(core.xpsr & psr::Z, 0, "zero result");
        assert_eq!(core.r[15], 0x102);
    }

    #[test]
    fn subs_produces_a_borrow() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0x1a88)); // subs r0, r1, r2
        let mut core = core_at(0x100);
        core.r[1] = 0;
        core.r[2] = 1;

        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[0], 0xffff_ffff);
        assert_eq!(core.xpsr & psr::C, 0, "borrow clears carry");
        assert_ne!(core.xpsr & psr::N, 0, "negative result");
        assert_eq!(core.xpsr & psr::Z, 0);
    }

    #[test]
    fn ldr_literal_is_pc_relative() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0x4801)); // ldr r0, [pc, #4]
        bus.place(0x108, &0xdead_beefu32.to_le_bytes());
        let mut core = core_at(0x100);

        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[0], 0xdead_beef);
        assert_eq!(core.r[15], 0x102);
    }

    #[test]
    fn push_and_pop_round_trip() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0xb403)); // push {r0, r1}
        bus.place(0x102, &hw(0xbc0c)); // pop {r2, r3}
        let mut core = core_at(0x100);
        core.msp = 0x2000_1000;
        core.r[13] = core.msp;
        core.r[0] = 0x1111_1111;
        core.r[1] = 0x2222_2222;

        assert_eq!(core.step(&mut bus), Ok(3)); // one cycle plus two registers
        assert_eq!(core.r[13], 0x2000_0ff8);
        assert_eq!(core.msp, 0x2000_0ff8, "the MSP bank tracks the active SP");
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[2], 0x1111_1111);
        assert_eq!(core.r[3], 0x2222_2222);
        assert_eq!(core.r[13], 0x2000_1000);
    }

    #[test]
    fn conditional_branch_taken_and_not_taken() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0xd002)); // beq +4
        let mut core = core_at(0x100);
        core.xpsr |= psr::Z;

        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(core.r[15], 0x108);

        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0xd002));
        let mut core = core_at(0x100);
        core.xpsr &= !psr::Z;

        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[15], 0x102);
    }

    #[test]
    fn bl_branches_and_sets_the_link_register() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0xf000));
        bus.place(0x102, &hw(0xf87e)); // bl 0x200
        let mut core = core_at(0x100);

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[15], 0x200);
        assert_eq!(core.r[14], 0x105, "return address carries the Thumb bit");
    }

    #[test]
    fn muls_is_single_cycle() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0x4348)); // muls r0, r1
        let mut core = core_at(0x100);
        core.r[0] = 6;
        core.r[1] = 7;

        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[0], 42);
        assert_eq!(core.xpsr & psr::Z, 0);
    }

    #[test]
    fn rev_reverses_bytes() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0xba08)); // rev r0, r1
        let mut core = core_at(0x100);
        core.r[1] = 0x1122_3344;

        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[0], 0x4433_2211);
    }

    #[test]
    fn cbz_branches_only_on_zero() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0xb110)); // cbz r0, +4
        let mut core = core_at(0x100);
        core.r[0] = 0;

        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(core.r[15], 0x108);

        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0xb110));
        let mut core = core_at(0x100);
        core.r[0] = 1;

        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[15], 0x102);
    }

    #[test]
    fn undefined_encoding_is_reported() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0xde00)); // UDF #0
        let mut core = core_at(0x100);

        assert_eq!(
            core.step(&mut bus),
            Err(Fault::Undefined {
                pc: 0x100,
                opcode: 0xde00
            })
        );
    }

    #[test]
    fn sp_write_targets_the_selected_bank() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0x4685)); // mov sp, r0
        let mut core = core_at(0x100);
        core.msp = 0x2000_1000;
        core.psp = 0x2000_2000;
        core.control = 2; // SPSEL = PSP in thread mode
        core.r[13] = core.psp;
        core.r[0] = 0x2000_3000;

        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[13], 0x2000_3000);
        assert_eq!(core.psp, 0x2000_3000, "PSP is the active bank");
        assert_eq!(core.msp, 0x2000_1000, "MSP is untouched");
    }

    #[test]
    fn bx_lr_pops_an_exception_frame() {
        let mut bus = TestBus::new();
        let handler: u32 = 0x200;
        // Vector 11 (SVC) points at the handler; the handler returns with
        // `bx lr`, where the core left `EXC_RETURN` on entry.
        bus.place(0x2c, &handler.to_le_bytes());
        bus.place(handler, &hw(0x4770)); // bx lr

        let mut core = core_at(0x100);
        core.msp = 0x2000_1000;
        core.r[13] = core.msp;
        core.r[0] = 0x1111_1111;
        core.r[1] = 0x2222_2222;
        core.r[2] = 0x3333_3333;
        core.r[3] = 0x4444_4444;
        core.r[12] = 0x5555_5555;
        core.r[14] = 0x6666_6666;

        let pc = core.r[15];
        let sp = core.r[13];
        let xpsr = core.xpsr;

        core.enter_exception(&mut bus, 11).unwrap();
        assert_eq!(core.r[15], handler);
        assert_eq!(core.r[14], EXC_RETURN_MSP);
        assert!(core.in_handler());

        // `bx lr` with LR holding EXC_RETURN is a frame pop, not a branch into
        // the reserved 0xfffffff0 page.
        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(core.r[15], pc);
        assert_eq!(core.r[13], sp);
        assert_eq!(core.msp, sp);
        assert_eq!(core.xpsr, xpsr);
        assert!(!core.in_handler());
        assert_eq!(core.r[0], 0x1111_1111);
        assert_eq!(core.r[12], 0x5555_5555);
        assert_eq!(core.r[14], 0x6666_6666);
    }

    #[test]
    fn an_exception_inside_an_it_block_does_not_predicate_the_handler() {
        let mut bus = TestBus::new();
        let handler: u32 = 0x200;
        bus.place(0x2c, &handler.to_le_bytes());
        // `adr r1, #0` then return: the SDK's shared-handler thunks open this
        // way to seed the slot pointer, so a skipped `adr` sends the chain
        // through a null handler.
        bus.place(handler, &hw(0xa100));
        bus.place(handler + 2, &hw(0x4770)); // bx lr

        let mut core = core_at(0x100);
        core.msp = 0x2000_1000;
        core.r[13] = core.msp;
        core.r[1] = 0x1111_1111;
        // `it eq` with `Z` clear: the interrupted block's slot does not
        // execute, and neither may the handler's first instruction.
        core.it = 0x08;
        core.set_nz(1);

        core.enter_exception(&mut bus, 11).unwrap();
        assert_eq!(core.it, 0, "the handler starts outside the IT block");
        assert_eq!(
            bus.read32(core.msp + 28).unwrap() & IT_STATE_BITS,
            0x2000,
            "the frame carries ITSTATE for the return"
        );

        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[1], 0x204, "the handler's `adr` ran");
        assert_eq!(core.r[15], handler + 2);

        assert_eq!(core.step(&mut bus), Ok(2)); // bx lr
        assert_eq!(core.r[15], 0x100);
        assert_eq!(core.it, 0x08, "the interrupted IT block resumes");
    }

    /// Put a `bx lr` handler on vector 11 and return the core positioned at
    /// `0x100` with `msp` as the active stack.
    fn svc_core(msp: u32) -> (Core, TestBus) {
        let mut bus = TestBus::new();
        let handler: u32 = 0x200;
        bus.place(0x2c, &handler.to_le_bytes());
        bus.place(handler, &hw(0x4770)); // bx lr
        let mut core = core_at(0x100);
        core.msp = msp;
        core.r[13] = msp;
        (core, bus)
    }

    #[test]
    fn an_exception_landing_on_an_aligned_stack_restores_the_same_sp() {
        let (mut core, mut bus) = svc_core(0x2000_1000);

        for round in 0..4 {
            core.enter_exception(&mut bus, 11).unwrap();
            let stacked = bus.read32(core.msp + 28).unwrap();
            assert_eq!(
                stacked & (1 << 9),
                0,
                "round {round}: no alignment adjustment was made"
            );
            assert_eq!(core.step(&mut bus), Ok(2)); // bx lr
            assert_eq!(core.msp, 0x2000_1000, "round {round}: SP is unchanged");
            assert_eq!(core.r[13], 0x2000_1000);
        }
    }

    #[test]
    fn the_alignment_flag_describes_each_entry_not_the_one_before() {
        let (mut core, mut bus) = svc_core(0x2000_1004);

        // An unaligned entry takes four bytes and gives them back.
        core.enter_exception(&mut bus, 11).unwrap();
        let unaligned = bus.read32(core.msp + 28).unwrap();
        assert_ne!(unaligned & (1 << 9), 0);
        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(core.msp, 0x2000_1004);

        // The next entry is still unaligned, so it must also take four bytes;
        // the flag left in the live xPSR must not make an aligned entry claim
        // an adjustment it did not make.
        core.enter_exception(&mut bus, 11).unwrap();
        assert_eq!(core.msp, 0x2000_0fe0);
        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(core.r[13], 0x2000_1004);

        // And an aligned entry now stacks without the flag and leaves SP
        // alone, which is where the drift used to show up.
        core.msp = 0x2000_1000;
        core.r[13] = core.msp;
        core.enter_exception(&mut bus, 11).unwrap();
        let aligned = bus.read32(core.msp + 28).unwrap();
        assert_eq!(aligned & (1 << 9), 0);
        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(core.msp, 0x2000_1000);
    }

    #[test]
    fn pop_pc_pops_an_exception_frame() {
        let mut bus = TestBus::new();
        let handler: u32 = 0x200;
        bus.place(0x2c, &handler.to_le_bytes());
        // The pattern gcc emits: save LR on entry, restore it into PC to
        // return, so the `EXC_RETURN` arrives through POP rather than BX.
        bus.place(handler, &hw(0xb500)); // push {lr}
        bus.place(handler + 2, &hw(0xbd00)); // pop {pc}

        let mut core = core_at(0x100);
        core.msp = 0x2000_1000;
        core.r[13] = core.msp;
        core.r[0] = 0x1111_1111;
        core.r[1] = 0x2222_2222;
        core.r[2] = 0x3333_3333;
        core.r[3] = 0x4444_4444;
        core.r[12] = 0x5555_5555;
        core.r[14] = 0x6666_6666;

        let pc = core.r[15];
        let sp = core.r[13];
        let xpsr = core.xpsr;

        core.enter_exception(&mut bus, 11).unwrap();
        assert_eq!(core.step(&mut bus), Ok(2)); // push {lr}
        assert!(core.in_handler());

        assert_eq!(core.step(&mut bus), Ok(2)); // pop {pc} is the return
        assert_eq!(core.r[15], pc);
        assert_eq!(core.r[13], sp);
        assert_eq!(core.msp, sp);
        assert_eq!(core.xpsr, xpsr);
        assert!(!core.in_handler());
        assert_eq!(core.r[0], 0x1111_1111);
        assert_eq!(core.r[14], 0x6666_6666);
    }
    fn insn32(bus: &mut TestBus, addr: u32, hw1: u16, hw2: u16) {
        bus.place(addr, &hw(hw1));
        bus.place(addr + 2, &hw(hw2));
    }

    #[test]
    fn a_shifted_operand_only_reaches_carry_through_s() {
        let mut bus = TestBus::new();
        // `add.w fp, r8, r3, lsl #2` as MicroPython's
        // `mp_setup_code_state_helper` runs it, followed by the `bcs` that
        // reads the `CMP` before it.
        insn32(&mut bus, 0x100, 0xeb08, 0x0b83);
        insn32(&mut bus, 0x104, 0xd269, 0x0000); // bcs.n +0xd2
        let mut core = core_at(0x100);
        core.r[8] = 0x2008_1f04;
        core.r[3] = 0;
        core.set_c(true);

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[11], 0x2008_1f04);
        assert_ne!(core.xpsr & psr::C, 0, "add.w without S keeps the carry");
        // `lsl #2` of zero yields no carry, but nothing may take it.
        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(core.r[15], 0x104 + 4 + 0xd2);
    }

    #[test]
    fn a_shifted_operand_sets_carry_when_s_is_set() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xea10, 0x0f83); // tst.w r0, r3, lsl #2
        let mut core = core_at(0x100);
        core.r[0] = 0;
        core.r[3] = 0x4000_0000; // bit 30 shifts out, so C = 1

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_ne!(core.xpsr & psr::C, 0);
        assert_ne!(core.xpsr & psr::Z, 0);
    }

    #[test]
    fn adc_reads_the_carry_from_before_its_shifted_operand() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xeb41, 0x0082); // adc.w r0, r1, r2, lsl #2
        let mut core = core_at(0x100);
        core.r[1] = 1;
        core.r[2] = 0;
        core.set_c(true);

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], 2);
        assert_ne!(core.xpsr & psr::C, 0);
    }

    #[test]
    fn movw_and_movt_build_a_word() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xf241, 0x2034); // movw r0, #0x1234
        insn32(&mut bus, 0x104, 0xf2c1, 0x2034); // movt r0, #0x1234
        let mut core = core_at(0x100);

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], 0x1234);
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], 0x1234_1234);
    }

    #[test]
    fn wide_loads_and_stores_take_a_twelve_bit_offset() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xf8d4, 0x3008); // ldr.w r3, [r4, #8]
        insn32(&mut bus, 0x104, 0xf8c4, 0x3008); // str.w r3, [r4, #8]
        bus.place(0x2000_0108, &0xdead_beefu32.to_le_bytes());
        let mut core = core_at(0x100);
        core.r[4] = 0x2000_0100;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[3], 0xdead_beef);

        core.r[3] = 0x1234_5678;
        assert_eq!(core.step(&mut bus), Ok(3));
        let mut read = TestBus::new();
        read.place(0x2000_0108, &0x1234_5678u32.to_le_bytes());
        assert_eq!(
            bus.region(0x2000_0108, 4).unwrap(),
            read.region(0x2000_0108, 4).unwrap()
        );
    }

    #[test]
    fn modified_immediates_and_flags() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xf001, 0x00ff); // and.w r0, r1, #0xff
        insn32(&mut bus, 0x104, 0xf1b0, 0x0f01); // cmp.w r0, #1
        let mut core = core_at(0x100);
        core.r[1] = 0x1234_56ff;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], 0xff);
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.xpsr & psr::Z, 0, "0xff - 1 is not zero");
    }

    #[test]
    fn shifted_register_data_processing() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xeb01, 0x00c2); // add.w r0, r1, r2, lsl #3
        let mut core = core_at(0x100);
        core.r[1] = 5;
        core.r[2] = 3;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], 5 + (3 << 3));
    }

    #[test]
    fn multiply_and_divide() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xfb01, 0xf002); // mul r0, r1, r2
        insn32(&mut bus, 0x104, 0xfb91, 0xf0f2); // sdiv r0, r1, r2
        let mut core = core_at(0x100);
        core.r[1] = 7;
        core.r[2] = 3;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], 21);
        core.r[1] = (-21i32) as u32;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], (-7i32) as u32);
    }

    #[test]
    fn a_wide_branch_moves_pc_by_its_offset() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xf000, 0xb802); // b.w +4
        let mut core = core_at(0x100);

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[15], 0x108);
    }

    #[test]
    fn an_it_block_predicates_without_branching() {
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0xbf0c)); // ite eq
        bus.place(0x102, &hw(0x4608)); // mov r0, r1 (leaves the flags alone)
        bus.place(0x104, &hw(0x4610)); // mov r0, r2
        let mut core = core_at(0x100);
        core.r[1] = 5;
        core.r[2] = 7;
        core.xpsr |= psr::Z;

        assert_eq!(core.step(&mut bus), Ok(1)); // the IT itself
        assert_eq!(core.step(&mut bus), Ok(1)); // executes
        assert_eq!(core.r[0], 5);
        assert_eq!(core.step(&mut bus), Ok(1)); // predicated out
        assert_eq!(core.r[0], 5, "the else slot did not run");
        assert_eq!(core.it, 0, "the block ended");
    }

    #[test]
    fn bitfield_extracts_and_inserts() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xf3c1, 0x1007); // ubfx r0, r1, #4, #8
        let mut core = core_at(0x100);
        core.r[1] = 0x0000_0ab0;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], 0xab);
    }

    #[test]
    fn floating_point_arithmetic_reaches_a_core_register() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xeeb7, 0x0a00); // vmov.f32 s0, #1.0
        insn32(&mut bus, 0x104, 0xeef0, 0x0a04); // vmov.f32 s1, #2.5
        insn32(&mut bus, 0x108, 0xee30, 0x1a20); // vadd.f32 s2, s0, s1
        insn32(&mut bus, 0x10c, 0xee71, 0x1a40); // vsub.f32 s3, s2, s0
        insn32(&mut bus, 0x110, 0xee21, 0x2a01); // vmul.f32 s4, s2, s2
        insn32(&mut bus, 0x114, 0xeec2, 0x2a20); // vdiv.f32 s5, s4, s1
        insn32(&mut bus, 0x118, 0xeeb1, 0x3ae2); // vsqrt.f32 s6, s5
        insn32(&mut bus, 0x11c, 0xeefd, 0x3ac3); // vcvt.s32.f32 s7, s6
        insn32(&mut bus, 0x120, 0xee13, 0x0a90); // vmov r0, s7
        let mut core = core_at(0x100);

        for _ in 0..9 {
            assert_eq!(core.step(&mut bus), Ok(3));
        }
        assert_eq!(core.s[0], 1.0);
        assert_eq!(core.s[1], 2.5);
        assert_eq!(core.s[2], 3.5);
        assert_eq!(core.s[3], 2.5);
        assert_eq!(core.s[4], 12.25);
        assert_eq!(core.s[5], 4.9);
        assert_eq!(core.r[0], 2, "sqrt(4.9) truncates to 2");
        assert_ne!(core.fpscr & fpscr::IXC, 0, "the square root was not exact");
    }

    #[test]
    fn a_float_comparison_moves_its_flags_into_apsr() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xeeb7, 0x0a08); // vmov.f32 s0, #1.5
        insn32(&mut bus, 0x104, 0xeef7, 0x0a08); // vmov.f32 s1, #1.5
        insn32(&mut bus, 0x108, 0xeeb4, 0x0a60); // vcmp.f32 s0, s1
        insn32(&mut bus, 0x10c, 0xeef1, 0xfa10); // vmrs APSR_nzcv, fpscr
        let mut core = core_at(0x100);
        core.xpsr = psr::T | psr::V;

        for _ in 0..4 {
            assert_eq!(core.step(&mut bus), Ok(3));
        }
        assert_ne!(core.xpsr & psr::Z, 0, "equal compares set Z");
        assert_ne!(core.xpsr & psr::C, 0, "equal compares set C");
        assert_eq!(core.xpsr & psr::N, 0);
        assert_eq!(core.xpsr & psr::V, 0, "the integer V flag was replaced");

        // Ordering the other way sets only N.
        insn32(&mut bus, 0x110, 0xeeb6, 0x1a00); // vmov.f32 s2, #0.5
        insn32(&mut bus, 0x114, 0xeeb4, 0x1a60); // vcmp.f32 s2, s1
        let mut core = core_at(0x110);
        core.s[1] = 1.5;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_ne!(core.fpscr & fpscr::N, 0, "0.5 is less than 1.5");
        assert_eq!(core.fpscr & (fpscr::Z | fpscr::C | fpscr::V), 0);
    }

    #[test]
    fn floating_point_loads_stores_and_block_transfers() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xed82, 0x4a01); // vstr s8, [r2, #4]
        insn32(&mut bus, 0x104, 0xedd2, 0x4a01); // vldr s9, [r2, #4]
        insn32(&mut bus, 0x108, 0xed2d, 0x0a04); // vpush {s0-s3}
        let mut core = core_at(0x100);
        core.r[2] = 0x2000_0100;
        core.msp = 0x2000_1000;
        core.r[13] = core.msp;
        core.s[8] = 1.25;
        core.s[0] = 1.0;
        core.s[1] = 2.0;
        core.s[2] = 3.0;
        core.s[3] = 4.0;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.s[9], 1.25);
        assert_eq!(bus.read32(0x2000_0104), Ok(1.25f32.to_bits()));

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[13], 0x2000_0ff0, "four registers went to the stack");
        assert_eq!(bus.read32(0x2000_0ff0), Ok(1.0f32.to_bits()));
        assert_eq!(bus.read32(0x2000_0ffc), Ok(4.0f32.to_bits()));

        insn32(&mut bus, 0x10c, 0xecbd, 0x0a04); // vpop {s0-s3}
        core.s[0] = 9.0;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.s[0], 1.0, "the register came back from the stack");
        assert_eq!(core.r[13], 0x2000_1000);
    }

    #[test]
    fn the_core_moves_words_into_and_out_of_the_fpu() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xee04, 0x1a10); // vmov s8, r1
        insn32(&mut bus, 0x104, 0xee16, 0x3a90); // vmov r3, s13
        let mut core = core_at(0x100);
        core.r[1] = 3.5f32.to_bits();

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.s[8], 3.5);
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[3], 0);
    }

    #[test]
    fn an_active_fp_context_adds_to_the_exception_frame() {
        let (mut core, mut bus) = svc_core(0x2000_1000);
        core.control |= 4;
        core.s[0] = 1.5;
        core.s[15] = -2.25;
        core.fpscr = fpscr::FZ | fpscr::IXC;

        core.enter_exception(&mut bus, 11).unwrap();
        assert_eq!(core.r[14], EXC_RETURN_MSP_FP);
        let sp = core.msp;
        assert_eq!(sp, 0x2000_1000 - 0x68, "the extended frame is 104 bytes");
        assert_eq!(bus.read32(sp + 0x20), Ok(1.5f32.to_bits()));
        assert_eq!(bus.read32(sp + 0x5c), Ok((-2.25f32).to_bits()));
        assert_eq!(bus.read32(sp + 0x60), Ok(fpscr::FZ | fpscr::IXC));
        assert_eq!(core.control & 4, 0, "the handler starts with its own state");

        // A handler that clobbers the registers must not disturb the thread.
        core.s[0] = 9.0;
        assert_eq!(core.step(&mut bus), Ok(2)); // bx lr
        assert_eq!(core.s[0], 1.5);
        assert_eq!(core.s[15], -2.25);
        assert_eq!(core.fpscr, fpscr::FZ | fpscr::IXC);
        assert_eq!(core.msp, 0x2000_1000);
        assert_ne!(
            core.control & 4,
            0,
            "the thread's FP context is active again"
        );
    }

    #[test]
    fn fpscr_selects_the_rounding_mode_and_flushes_denormals() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xeebd, 0x0a60); // vcvtr.s32.f32 s0, s1
        insn32(&mut bus, 0x104, 0xeebd, 0x0a60); // vcvtr.s32.f32 s0, s1
        insn32(&mut bus, 0x108, 0xee30, 0x1a20); // vadd.f32 s2, s0, s1
        let mut core = core_at(0x100);
        core.s[1] = 2.5;

        // Toward +infinity, then toward zero. The converted integer lives in
        // the raw bits of the S register.
        core.fpscr = 1 << fpscr::RMODE_SHIFT;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.s[0].to_bits(), 3);
        core.fpscr = 3 << fpscr::RMODE_SHIFT;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.s[0].to_bits(), 2);

        // Flush to zero turns the smallest denormal into an input denormal.
        let mut core = core_at(0x108);
        core.s[0] = f32::from_bits(1);
        core.s[1] = 0.0;
        core.fpscr = fpscr::FZ;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.s[2], 0.0);
        assert_ne!(core.fpscr & fpscr::IDC, 0);
    }

    #[test]
    fn vmrs_returns_the_whole_fpscr_and_vmsr_takes_it_back() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xeef1, 0x0a10); // vmrs r0, fpscr
        insn32(&mut bus, 0x104, 0xeee1, 0x1a10); // vmsr fpscr, r1
        let mut core = core_at(0x100);
        core.fpscr = fpscr::DN | fpscr::FZ | (1 << fpscr::RMODE_SHIFT);

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], fpscr::DN | fpscr::FZ | (1 << fpscr::RMODE_SHIFT));
        core.r[1] = fpscr::IXC | fpscr::UFC;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.fpscr, fpscr::IXC | fpscr::UFC);
    }

    #[test]
    fn an_it_block_keeps_the_flags_the_guarding_test_produced() {
        // newlib's word-at-a-time `strlen` is the reason this rule matters:
        // `ands.w` sets Z, then `itt eq`/`ldreq`/`addeq` run, and the `beq`
        // that closes the loop still has to see that Z.
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0x2300)); // movs r3, #0        Z = 1
        bus.place(0x102, &hw(0xbf08)); // it eq
        bus.place(0x104, &hw(0x3004)); // addeq r0, #4       must not touch Z
        bus.place(0x106, &hw(0xd003)); // beq.n 0x110
        bus.place(0x108, &hw(0x2201)); // movs r2, #1        the untaken path
        bus.place(0x10a, &hw(0xbf00));
        bus.place(0x10c, &hw(0xbf00));
        bus.place(0x10e, &hw(0xbf00));
        bus.place(0x110, &hw(0x2202)); // movs r2, #2
        let mut core = core_at(0x100);

        assert_eq!(core.step(&mut bus), Ok(1)); // movs
        assert_eq!(core.step(&mut bus), Ok(1)); // it
        assert_eq!(core.step(&mut bus), Ok(1)); // addeq
        assert_eq!(core.step(&mut bus), Ok(2)); // beq taken
        assert_eq!(core.r[0], 4);
        assert_eq!(core.r[15], 0x110);
        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[2], 2);

        // The same arithmetic outside an IT block does set the flags, so the
        // branch falls through.
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0x2300)); // movs r3, #0
        bus.place(0x102, &hw(0xbf00)); // nop
        bus.place(0x104, &hw(0x3004)); // adds r0, #4        Z = 0
        bus.place(0x106, &hw(0xd003)); // beq.n 0x110
        bus.place(0x108, &hw(0x2201));
        let mut core = core_at(0x100);
        for _ in 0..4 {
            assert_eq!(core.step(&mut bus), Ok(1));
        }
        // Not taken: the next instruction is the fall-through marker.
        assert_eq!(core.r[15], 0x108);
        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[2], 1);

        // `CMN` exists only for its flags, so it keeps setting them inside an
        // IT block — both the immediate form and the register one. The
        // encodings are what `arm-none-eabi-as` writes for
        // `it ne` / `cmnne.w r1, #0` / `cmnne r1, r0`.
        let mut bus = TestBus::new();
        bus.place(0x100, &hw(0x2301)); // movs r3, #1        Z = 0
        bus.place(0x102, &hw(0xbf18)); // it ne
        insn32(&mut bus, 0x104, 0xf111, 0x0f00); // cmnne.w r1, #0   Z = 1
        bus.place(0x108, &hw(0xd005)); // beq.n 0x116
        bus.place(0x10a, &hw(0x2201)); // movs r2, #1        the untaken path
        bus.place(0x10c, &hw(0xbf00));
        bus.place(0x10e, &hw(0xbf00));
        bus.place(0x110, &hw(0xbf00));
        bus.place(0x112, &hw(0xbf00));
        bus.place(0x114, &hw(0xbf00));
        bus.place(0x116, &hw(0x2202)); // movs r2, #2
        let mut core = core_at(0x100);
        core.r[1] = 0;

        assert_eq!(core.step(&mut bus), Ok(1)); // movs
        assert_eq!(core.step(&mut bus), Ok(1)); // it
        assert_eq!(core.step(&mut bus), Ok(3)); // cmn.w, three cycles as a wide op
        assert_eq!(core.step(&mut bus), Ok(2)); // beq taken
        assert_eq!(core.r[15], 0x116);

        let mut bus = TestBus::new();
        bus.place(0x200, &hw(0x2301)); // movs r3, #1        Z = 0
        bus.place(0x202, &hw(0xbf18)); // it ne
        bus.place(0x204, &hw(0x42c1)); // cmnne r1, r0       Z = 1
        bus.place(0x206, &hw(0xd004)); // beq.n 0x212
        bus.place(0x208, &hw(0x2201)); // movs r2, #1        the untaken path
        bus.place(0x20a, &hw(0xbf00));
        bus.place(0x20c, &hw(0xbf00));
        bus.place(0x20e, &hw(0xbf00));
        bus.place(0x210, &hw(0xbf00));
        bus.place(0x212, &hw(0x2202)); // movs r2, #2
        let mut core = core_at(0x200);
        core.r[0] = 0;

        assert_eq!(core.step(&mut bus), Ok(1)); // movs
        assert_eq!(core.step(&mut bus), Ok(1)); // it
        assert_eq!(core.step(&mut bus), Ok(1)); // cmn
        assert_eq!(core.step(&mut bus), Ok(2)); // beq taken
        assert_eq!(core.r[15], 0x212);
    }

    #[test]
    fn a_table_branch_lands_on_the_case_its_index_selects() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xe8df, 0xf012); // tbh [pc, r2, lsl #1]
        bus.place(0x104, &0x0002u16.to_le_bytes());
        bus.place(0x106, &0x0004u16.to_le_bytes());
        bus.place(0x108, &hw(0x2201)); // movs r2, #1
        bus.place(0x10a, &hw(0xbf00));
        bus.place(0x10c, &hw(0x2202)); // movs r2, #2
        bus.place(0x10e, &hw(0xbf00));
        let mut core = core_at(0x100);
        core.r[2] = 1;

        assert_eq!(core.step(&mut bus), Ok(3));
        // The table sits at the instruction's PC and each entry is a
        // halfword distance from it, so entry 1 of {2, 4} is 0x10c.
        assert_eq!(core.r[15], 0x10c);
        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[2], 2);

        // The byte form measures in bytes rather than halfwords.
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x120, 0xe8df, 0xf002); // tbb [pc, r2]
        bus.place(0x124, &[0x00, 0x04]);
        bus.place(0x12c, &hw(0x2203)); // movs r2, #3
        let mut core = core_at(0x120);
        core.r[2] = 1;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[15], 0x12c);
    }

    #[test]
    fn a_wide_block_load_returns_through_a_pc_in_its_list() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xe8bd, 0x8090); // ldmia.w sp!, {r4, r7, pc}
        bus.place(0x2000_0100, &0x1111_1111u32.to_le_bytes());
        bus.place(0x2000_0104, &0x7777_7777u32.to_le_bytes());
        bus.place(0x2000_0108, &0x2000_0201u32.to_le_bytes());
        let mut core = core_at(0x100);
        core.r[13] = 0x2000_0100;

        assert_eq!(core.step(&mut bus), Ok(6));
        assert_eq!(core.r[4], 0x1111_1111);
        assert_eq!(core.r[7], 0x7777_7777);
        assert_eq!(core.r[13], 0x2000_010c);
        assert_eq!(core.r[15], 0x2000_0200);
    }

    #[test]
    fn a_register_offset_load_scales_its_index() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xf854, 0x3021); // ldr.w r3, [r4, r1, lsl #2]
        bus.place(0x2000_010c, &0xdead_beefu32.to_le_bytes());
        let mut core = core_at(0x100);
        core.r[4] = 0x2000_0100;
        core.r[1] = 3;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[3], 0xdead_beef);
    }

    #[test]
    fn ldrd_and_strd_move_a_pair_at_a_scaled_offset() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xe9d4, 0x0102); // ldrd r0, r1, [r4, #8]
        insn32(&mut bus, 0x104, 0xe9c4, 0x2302); // strd r2, r3, [r4, #8]
        bus.place(0x2000_0108, &0xaaaa_aaaau32.to_le_bytes());
        bus.place(0x2000_010c, &0xbbbb_bbbbu32.to_le_bytes());
        let mut core = core_at(0x100);
        core.r[4] = 0x2000_0100;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], 0xaaaa_aaaa);
        assert_eq!(core.r[1], 0xbbbb_bbbb);
        core.r[2] = 0x1234_5678;
        core.r[3] = 0x9abc_def0;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(
            bus.region(0x2000_0108, 4).unwrap(),
            &0x1234_5678u32.to_le_bytes()
        );
        assert_eq!(
            bus.region(0x2000_010c, 4).unwrap(),
            &0x9abc_def0u32.to_le_bytes()
        );
    }

    #[test]
    fn a_coprocessor_transfer_outside_the_fpu_reads_zero() {
        // Firmware probes unimplemented coprocessors and treats the zero as
        // "not present"; without the decoder it faults instead.
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xee10, 0x0410); // mrc p4, 0, r0, c0, c0, 0
        insn32(&mut bus, 0x104, 0xee00, 0x0410); // mcr p4, 0, r0, c0, c0, 0
        let mut core = core_at(0x100);
        core.r[0] = 0xdead_beef;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], 0);
        core.r[0] = 0x1234_5678;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], 0x1234_5678);
    }

    #[test]
    fn the_gpio_coprocessor_puts_one_bit_from_a_pair_of_registers() {
        // `machine_pin_call` lowers `pin.value(1)` to the SDK's
        // `gpioc_bit_out_put(pin, val)`: `mcrr p0, #4, Rt(pin), Rt2(val), c0`,
        // which sets or clears the pin's bit in the matching OUT register.
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xec40, 0x3040); // mcrr p0, #4, r3, r0, c0
        let mut core = core_at(0x100);
        core.r[3] = 15;
        core.r[0] = 1;

        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(bus.sio[0x018 / 4], 1 << 15, "GPIO_OUT_SET");
        assert_eq!(core.r[15], 0x104);

        // A false value clears instead.
        core.r[0] = 0;
        core.r[15] = 0x100;
        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(bus.sio[0x020 / 4], 1 << 15, "GPIO_OUT_CLR");
    }

    #[test]
    fn the_gpio_coprocessor_writes_the_whole_register_and_its_enables() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xee00, 0x1010); // mcr p0, #0, r1, c0, c0
        insn32(&mut bus, 0x104, 0xee40, 0x2014); // mcr p0, #2, r2, c0, c4
        let mut core = core_at(0x100);
        core.r[1] = 0x00ff_00ff;
        core.r[2] = 0x8000_0001;

        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(bus.sio[0x010 / 4], 0x00ff_00ff, "GPIO_OUT put");
        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(bus.sio[0x038 / 4], 0x8000_0001, "GPIO_OE_SET");
    }

    #[test]
    fn the_gpio_coprocessor_reaches_the_high_bank_by_pin_number() {
        // The single-bit forms take the pin in a register, so the same
        // instruction drives GPIO 0-31 or 32-63 depending on its value.
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xeec0, 0x0010); // mcr p0, #6, r0, c0, c0
        let mut core = core_at(0x100);
        core.r[0] = 40;

        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(bus.sio[0x01c / 4], 1 << 8, "GPIO_HI_OUT_SET");
    }

    #[test]
    fn the_gpio_coprocessor_transfers_sixty_four_pins_at_once() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xec41, 0x0000); // mcrr p0, #0, r0, r1, c0
        insn32(&mut bus, 0x104, 0xec40, 0x2080); // mcrr p0, #8, r2, r0, c0
        let mut core = core_at(0x100);
        core.r[0] = 0xdead_beef;
        core.r[1] = 0xcafe_f00d;

        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(bus.sio[0x010 / 4], 0xdead_beef, "GPIO_OUT");
        assert_eq!(bus.sio[0x014 / 4], 0xcafe_f00d, "GPIO_HI_OUT");

        // The indexed form picks the bank from a register at run time.
        core.r[0] = 1;
        core.r[2] = 0x0123_4567;
        core.r[15] = 0x104;
        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(bus.sio[0x014 / 4], 0x0123_4567, "GPIO_HI_OUT again");
    }

    #[test]
    fn the_gpio_coprocessor_reads_the_input_register() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xee10, 0x0018); // mrc p0, #0, r0, c0, c8
        insn32(&mut bus, 0x104, 0xec51, 0x0008); // mrrc p0, #0, r0, r1, c8
        bus.sio[0x004 / 4] = 0xabcd_1234;
        bus.sio[0x008 / 4] = 0x0000_00ff;
        let mut core = core_at(0x100);

        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(core.r[0], 0xabcd_1234, "GPIO_IN");
        assert_eq!(core.step(&mut bus), Ok(2));
        assert_eq!(core.r[0], 0xabcd_1234, "GPIO_IN");
        assert_eq!(core.r[1], 0x0000_00ff, "GPIO_HI_IN");
    }

    #[test]
    fn sxtb_applies_its_rotation_before_the_sign_extension() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xfa4f, 0xf091); // sxtb.w r0, r1, ror #8
        insn32(&mut bus, 0x104, 0xfa5f, 0xf2a3); // uxtb.w r2, r3, ror #16
        let mut core = core_at(0x100);
        core.r[1] = 0x0000_8000;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[0], 0xffff_ff80);
        core.r[3] = 0x00ff_0000;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[2], 0xff);
    }

    #[test]
    fn a_wide_conditional_branch_uses_the_t3_offset_layout() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xf47f, 0xaff8); // bne.w 0xf4
        bus.place(0xf4, &hw(0x2201)); // movs r2, #1
        let mut core = core_at(0x100);
        core.xpsr &= !psr::Z;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[15], 0xf4);

        let mut core = core_at(0x100);
        core.xpsr |= psr::Z;
        assert_eq!(core.step(&mut bus), Ok(1));
        assert_eq!(core.r[15], 0x104);
    }

    #[test]
    fn the_multiply_and_divide_group() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xfbb3, 0xf2f4); // udiv r2, r3, r4
        insn32(&mut bus, 0x104, 0xfb93, 0xf2f4); // sdiv r2, r3, r4
        let mut core = core_at(0x100);
        core.r[3] = 100;
        core.r[4] = 7;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[2], 14);
        core.r[3] = (-100i32) as u32;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[2], (-14i32) as u32);

        // A zero divisor yields zero rather than a fault.
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xfbb3, 0xf2f4); // udiv r2, r3, r4
        let mut core = core_at(0x100);
        core.r[3] = 100;
        core.r[4] = 0;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[2], 0);
    }

    #[test]
    fn the_wide_products_fill_a_register_pair() {
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xfba4, 0x2300); // umull r2, r3, r4, r0
        insn32(&mut bus, 0x104, 0xfbe4, 0x2360); // umaal r2, r3, r4, r0
        insn32(&mut bus, 0x108, 0xfb03, 0x5204); // mla r2, r3, r4, r5
        insn32(&mut bus, 0x10c, 0xfb03, 0x5214); // mls r2, r3, r4, r5
        insn32(&mut bus, 0x110, 0xfb03, 0xf204); // mul.w r2, r3, r4
        let mut core = core_at(0x100);
        core.r[0] = 0xffff_ffff;
        core.r[4] = 0xffff_ffff;

        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!((core.r[3], core.r[2]), (0xffff_fffe, 1));

        let mut core = core_at(0x104);
        core.r[0] = 3;
        core.r[4] = 5;
        core.r[2] = 7;
        core.r[3] = 11;
        assert_eq!(core.step(&mut bus), Ok(3));
        // UMAAL adds the product into the low word and both (zero) carries
        // into the high one.
        assert_eq!((core.r[3], core.r[2]), (11, 7 + 15));

        let mut core = core_at(0x108);
        core.r[3] = 6;
        core.r[4] = 7;
        core.r[5] = 2;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[2], 44);
        core.r[5] = 2;
        core.r[2] = 0;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[2], (-40i32) as u32);
        core.r[3] = 6;
        core.r[4] = 7;
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[2], 42);
    }

    #[test]
    fn a_load_into_r13_moves_the_stack_pointer() {
        // `vldr d8, [r0, #48]` programs the address from a base register and
        // is unrelated to r13; only the load may change the pointer, and the
        // banked msp has to follow it so exception entry stacks where the
        // thread left off.
        let mut bus = TestBus::new();
        insn32(&mut bus, 0x100, 0xf8d0, 0xd02c); // ldr.w sp, [r0, #44]
        insn32(&mut bus, 0x104, 0xed90, 0x8b0c); // vldr d8, [r0, #48]
        let mut core = core_at(0x100);
        core.r[13] = 0x2000_1000;
        core.msp = 0x2000_1000;
        core.r[0] = 0x2000_2000;
        bus.place(0x2000_202c, &0x2000_3000u32.to_le_bytes());
        bus.place(0x2000_2030, &[0u8; 8]);
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[13], 0x2000_3000, "ldr.w sp loads the stack pointer");
        assert_eq!(core.msp, 0x2000_3000, "the banked MSP follows");
        assert_eq!(core.step(&mut bus), Ok(3));
        assert_eq!(core.r[13], 0x2000_3000, "vldr leaves sp alone");
    }
}
