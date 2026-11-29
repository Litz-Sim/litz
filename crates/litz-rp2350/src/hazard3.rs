//! The Hazard3 RISC-V core.
//!
//! The RP2350 can put a pair of Hazard3 harts in the two processor sockets
//! instead of the Cortex-M33s, selected at reset by `OTP.ARCHSEL`. The core is
//! RV32IMAC: the base integer set, `M` multiply/divide, `A` atomics and the
//! 16-bit `C` encodings, plus the bit-manipulation extensions Hazard3 ships
//! (`Zba`, `Zbb`, `Zbs`), the `Zicsr` CSR instructions and machine mode with
//! `mtvec`, `mepc`, `mcause` and `mret`.
//!
//! Hazard3 also carries the Xh3irq external interrupt controller: an array of
//! 52 level-sensitive inputs, each with an enable, a pending bit, a force bit
//! and a four-bit priority, addressed through the windowed `h3.meiea`,
//! `h3.meipa`, `h3.meifa`, `h3.meipra`, `h3.meinext` and `h3.meicontext`
//! CSRs. Its external interrupt is `mip.meip`; the platform timer and the
//! cross-hart doorbell are `mip.mtip` and `mip.msip`.
//!
//! The split with the chip is the same as the Cortex-M33's: the core owns the
//! register file, CSRs, traps and the interrupt controller; bytes move through
//! [`Bus`], so the machine decides what a physical address means.

use crate::cpu::{Bus, Fault};

/// The instruction set string reported in `misa`: RV32 with `A`, `C`, `I`,
/// `M` and the non-standard-extension bit Hazard3 sets for Xh3irq.
pub const MISA_VALUE: u32 = 0x4080_1105;

/// The number of external interrupt inputs Xh3irq sees. It matches the
/// RP2350's NVIC input count, because the same peripheral lines feed both.
pub const IRQ_COUNT: usize = 52;

pub mod mstatus {
    pub const MIE: u32 = 1 << 3;
    pub const MPIE: u32 = 1 << 7;
    pub const MPP: u32 = 3 << 11;
    pub const MPRV: u32 = 1 << 17;
    /// The fields this core implements and software may write.
    pub const WRITABLE: u32 = MIE | MPIE | MPP | MPRV;
}

pub mod mie {
    pub const MSIE: u32 = 1 << 3;
    pub const MTIE: u32 = 1 << 7;
    pub const MEIE: u32 = 1 << 11;
    pub const WRITABLE: u32 = MSIE | MTIE | MEIE;
}

pub mod mip {
    pub const MSIP: u32 = 1 << 3;
    pub const MTIP: u32 = 1 << 7;
    pub const MEIP: u32 = 1 << 11;
}

pub mod cause {
    pub const INSTRUCTION_MISALIGNED: u32 = 0;
    pub const INSTRUCTION_ACCESS: u32 = 1;
    pub const ILLEGAL_INSTRUCTION: u32 = 2;
    pub const BREAKPOINT: u32 = 3;
    pub const LOAD_MISALIGNED: u32 = 4;
    pub const LOAD_ACCESS: u32 = 5;
    pub const STORE_MISALIGNED: u32 = 6;
    pub const STORE_ACCESS: u32 = 7;
    pub const ECALL_FROM_M: u32 = 11;
    pub const MACHINE_TIMER: u32 = 7;
    pub const MACHINE_SOFTWARE: u32 = 3;
    pub const MACHINE_EXTERNAL: u32 = 11;
    pub const INTERRUPT: u32 = 1 << 31;
}

pub mod csr {
    pub const MSTATUS: u16 = 0x300;
    pub const MISA: u16 = 0x301;
    pub const MIE: u16 = 0x304;
    pub const MTVEC: u16 = 0x305;
    pub const MSTATUSH: u16 = 0x310;
    pub const MCOUNTINHIBIT: u16 = 0x320;
    pub const MSCRATCH: u16 = 0x340;
    pub const MEPC: u16 = 0x341;
    pub const MCAUSE: u16 = 0x342;
    pub const MTVAL: u16 = 0x343;
    pub const MIP: u16 = 0x344;
    pub const PMPCFG0: u16 = 0x3a0;
    pub const PMPADDR0: u16 = 0x3b0;
    pub const MCYCLE: u16 = 0xb00;
    pub const MINSTRET: u16 = 0xb02;
    pub const MCYCLEH: u16 = 0xb80;
    pub const MINSTRETH: u16 = 0xb82;
    pub const MVENDORID: u16 = 0xf11;
    pub const MARCHID: u16 = 0xf12;
    pub const MIMPID: u16 = 0xf13;
    pub const MHARTID: u16 = 0xf14;
    pub const MEIEA: u16 = 0xbe0;
    pub const MEIPA: u16 = 0xbe1;
    pub const MEIFA: u16 = 0xbe2;
    pub const MEIPRA: u16 = 0xbe3;
    pub const MEINEXT: u16 = 0xbe4;
    pub const MEICONTEXT: u16 = 0xbe5;
}

/// `h3.meicontext` bits. The preemption stack is three levels deep; `mret`
/// restores it when the frame came from the external interrupt vector.
pub mod meicontext {
    pub const MRETEIRQ: u32 = 1 << 0;
    pub const CLEARTS: u32 = 1 << 1;
    pub const MTIESAVE: u32 = 1 << 3;
    pub const MSIESAVE: u32 = 1 << 2;
    pub const IRQ_SHIFT: u32 = 4;
    pub const IRQ_MASK: u32 = 0x1ff << IRQ_SHIFT;
    pub const NOIRQ: u32 = 1 << 15;
    pub const PREEMPT_SHIFT: u32 = 16;
    pub const PREEMPT_MASK: u32 = 0x1f << PREEMPT_SHIFT;
    pub const PPREEMPT_SHIFT: u32 = 24;
    pub const PPREEMPT_MASK: u32 = 0xf << PPREEMPT_SHIFT;
    pub const PPPREEMPT_SHIFT: u32 = 28;
    pub const PPPREEMPT_MASK: u32 = 0xf << PPPREEMPT_SHIFT;
}

fn sext(value: u32, bits: u32) -> u32 {
    let shift = 32 - bits;
    (((value << shift) as i32) >> shift) as u32
}

/// The Hazard3 hart.
#[derive(Clone, Debug)]
pub struct Core {
    /// `x0` is kept at zero; every write goes through [`Core::write_rd`].
    pub x: [u32; 32],
    pub pc: u32,
    pub mstatus: u32,
    pub mie: u32,
    pub mtvec: u32,
    pub mscratch: u32,
    pub mepc: u32,
    pub mcause: u32,
    pub mtval: u32,
    pub mcountinhibit: u32,
    pub mcycle: u64,
    pub minstret: u64,
    pub pmpcfg: [u32; 4],
    pub pmpaddr: [u32; 16],
    /// One bit per external interrupt input, as asserted by the platform.
    pub irq_pending: [u32; 2],
    /// `h3.meiea`: one enable bit per input.
    pub irq_enable: [u32; 2],
    /// `h3.meifa`: software-forced pending bits.
    pub irq_force: [u32; 2],
    /// Four-bit priority per input, from `h3.meipra`.
    pub irq_priority: [u8; IRQ_COUNT],
    /// `h3.meicontext`, with its preemption stack and current-IRQ tracker.
    pub meicontext: u32,
    /// `mip.mtip`, driven by the platform timer's `mtime`/`mtimecmp`.
    pub timer_pending: bool,
    /// `mip.msip`, driven by the platform's cross-hart doorbell.
    pub soft_pending: bool,
    /// A load reservation for `lr.w`/`sc.w`.
    pub reservation: Option<u32>,
    /// `mhartid`.
    pub hart: u32,
    /// `WFI` parks the hart until an enabled interrupt appears.
    pub waiting: bool,
}

impl Default for Core {
    fn default() -> Self {
        Self::new()
    }
}

impl Core {
    pub fn new() -> Self {
        Self::with_hart(0)
    }

    pub fn with_hart(hart: u32) -> Self {
        Core {
            x: [0; 32],
            pc: 0,
            mstatus: mstatus::MPP,
            mie: 0,
            mtvec: 0,
            mscratch: 0,
            mepc: 0,
            mcause: 0,
            mtval: 0,
            mcountinhibit: 0,
            mcycle: 0,
            minstret: 0,
            pmpcfg: [0; 4],
            pmpaddr: [0; 16],
            irq_pending: [0; 2],
            irq_enable: [0; 2],
            irq_force: [0; 2],
            irq_priority: [0; IRQ_COUNT],
            meicontext: meicontext::NOIRQ,
            timer_pending: false,
            soft_pending: false,
            reservation: None,
            hart,
            waiting: false,
        }
    }

    /// The word `misa` reports: MXL=1, X, I, M, A, C.
    pub fn misa(&self) -> u32 {
        MISA_VALUE
    }

    /// The value `mip` currently presents.
    pub fn mip(&self) -> u32 {
        let mut value = 0;
        if self.soft_pending {
            value |= mip::MSIP;
        }
        if self.timer_pending {
            value |= mip::MTIP;
        }
        if self.external_pending(self.preempt()) {
            value |= mip::MEIP;
        }
        value
    }

    /// Drive one of the 52 external interrupt inputs.
    pub fn set_irq(&mut self, irq: u16, asserted: bool) {
        let irq = usize::from(irq);
        if irq >= IRQ_COUNT {
            return;
        }
        let bit = 1u32 << (irq % 32);
        if asserted {
            self.irq_pending[irq / 32] |= bit;
        } else {
            self.irq_pending[irq / 32] &= !bit;
        }
    }

    /// Drive all 52 inputs at once, as the machine's interrupt matrix does.
    pub fn set_irq_mask(&mut self, mask: u64) {
        self.irq_pending[0] = mask as u32;
        self.irq_pending[1] = (mask >> 32) as u32 & 0x000f_ffff;
    }

    pub fn irq_mask(&self) -> u64 {
        u64::from(self.irq_pending[0]) | (u64::from(self.irq_pending[1]) << 32)
    }

    pub fn set_timer_pending(&mut self, pending: bool) {
        self.timer_pending = pending;
    }

    pub fn set_soft_pending(&mut self, pending: bool) {
        self.soft_pending = pending;
    }

    /// Whether any enabled interrupt is asserted at or above `threshold`.
    fn external_pending(&self, threshold: u32) -> bool {
        (0..IRQ_COUNT).any(|irq| {
            let asserted = self.irq_asserted(irq);
            let enabled = self.irq_enabled(irq);
            asserted && enabled && u32::from(self.irq_priority[irq]) >= threshold
        })
    }

    fn irq_asserted(&self, irq: usize) -> bool {
        let bit = 1u32 << (irq % 32);
        (self.irq_pending[irq / 32] | self.irq_force[irq / 32]) & bit != 0
    }

    fn irq_enabled(&self, irq: usize) -> bool {
        self.irq_enable[irq / 32] & (1u32 << (irq % 32)) != 0
    }

    /// The highest-priority enabled pending input at or above `threshold`.
    /// Ties go to the lowest-numbered input.
    fn next_irq(&self, threshold: u32) -> Option<usize> {
        let mut best: Option<(u32, usize)> = None;
        for irq in 0..IRQ_COUNT {
            if !(self.irq_asserted(irq) && self.irq_enabled(irq)) {
                continue;
            }
            let priority = u32::from(self.irq_priority[irq]);
            if priority < threshold {
                continue;
            }
            match best {
                Some((best_priority, _)) if best_priority >= priority => {}
                _ => best = Some((priority, irq)),
            }
        }
        best.map(|(_, irq)| irq)
    }

    fn preempt(&self) -> u32 {
        (self.meicontext & meicontext::PREEMPT_MASK) >> meicontext::PREEMPT_SHIFT
    }

    fn ppreempt(&self) -> u32 {
        (self.meicontext & meicontext::PPREEMPT_MASK) >> meicontext::PPREEMPT_SHIFT
    }

    /// Save the preemption stack and mark the frame as an external-interrupt
    /// one, so `mret` restores it.
    fn save_context(&mut self, irq: Option<usize>) {
        let ppreempt = self.ppreempt();
        let preempt = self.preempt();
        self.meicontext &= !(meicontext::PPPREEMPT_MASK
            | meicontext::PPREEMPT_MASK
            | meicontext::PREEMPT_MASK
            | meicontext::IRQ_MASK
            | meicontext::NOIRQ);
        // ppreempt receives the old preempt, pppreempt the old ppreempt, and
        // the old pppreempt falls off the bottom: the stack is three deep.
        self.meicontext |= (preempt & 0xf) << meicontext::PPREEMPT_SHIFT;
        self.meicontext |= (ppreempt & 0xf) << meicontext::PPPREEMPT_SHIFT;
        match irq {
            Some(irq) => {
                let priority = u32::from(self.irq_priority[irq]);
                self.meicontext |= (priority + 1).min(31) << meicontext::PREEMPT_SHIFT;
                self.meicontext |= (irq as u32) << meicontext::IRQ_SHIFT;
            }
            None => {
                self.meicontext |= 16 << meicontext::PREEMPT_SHIFT;
                self.meicontext |= meicontext::NOIRQ;
            }
        }
        self.meicontext |= meicontext::MRETEIRQ;
    }

    fn restore_context(&mut self) {
        let pppreempt =
            (self.meicontext & meicontext::PPPREEMPT_MASK) >> meicontext::PPPREEMPT_SHIFT;
        let ppreempt = (self.meicontext & meicontext::PPREEMPT_MASK) >> meicontext::PPREEMPT_SHIFT;
        self.meicontext &=
            !(meicontext::PPPREEMPT_MASK | meicontext::PPREEMPT_MASK | meicontext::PREEMPT_MASK);
        self.meicontext |= pppreempt << meicontext::PPREEMPT_SHIFT;
        self.meicontext |= ppreempt << meicontext::PREEMPT_SHIFT;
        self.meicontext &= !meicontext::MRETEIRQ;
    }

    /// Update `h3.meicontext` from the next visible interrupt, the way a
    /// write to `h3.meinext.update` asks the hardware to.
    fn update_context(&mut self) {
        let next = self.next_irq(self.ppreempt());
        self.meicontext &= !(meicontext::NOIRQ | meicontext::IRQ_MASK | meicontext::PREEMPT_MASK);
        match next {
            Some(irq) => {
                self.meicontext |= (irq as u32) << meicontext::IRQ_SHIFT;
                let priority = u32::from(self.irq_priority[irq]);
                self.meicontext |= (priority + 1).min(31) << meicontext::PREEMPT_SHIFT;
            }
            None => {
                self.meicontext |= meicontext::NOIRQ;
                self.meicontext |= 16 << meicontext::PREEMPT_SHIFT;
            }
        }
    }

    fn csr_window(word: &[u32; 2], index: usize) -> u32 {
        let bit = index * 16;
        (word[bit / 32] >> (bit % 32)) & 0xffff
    }

    fn set_csr_window(word: &mut [u32; 2], index: usize, value: u32) {
        let bit = index * 16;
        let mask = 0xffffu32 << (bit % 32);
        word[bit / 32] = (word[bit / 32] & !mask) | ((value & 0xffff) << (bit % 32));
    }

    fn priority_window(&self, index: usize) -> u32 {
        let first = index * 4;
        let mut window = 0u32;
        for slot in 0..4 {
            let irq = first + slot;
            if irq < IRQ_COUNT {
                window |= u32::from(self.irq_priority[irq] & 0xf) << (slot * 4);
            }
        }
        window
    }

    fn set_priority_window(&mut self, index: usize, value: u32) {
        let first = index * 4;
        for slot in 0..4 {
            let irq = first + slot;
            if irq < IRQ_COUNT {
                self.irq_priority[irq] = ((value >> (slot * 4)) & 0xf) as u8;
            }
        }
    }

    /// Read a CSR. `write` carries the value the same instruction is about to
    /// write, because the Xh3irq window CSRs take their array index from it.
    fn csr_read(&mut self, address: u16, write: Option<u32>) -> Result<u32, ()> {
        match address {
            csr::MSTATUS => Ok(self.mstatus),
            csr::MISA => Ok(self.misa()),
            csr::MIE => Ok(self.mie),
            csr::MTVEC => Ok(self.mtvec),
            csr::MSTATUSH => Ok(0),
            csr::MCOUNTINHIBIT => Ok(self.mcountinhibit),
            csr::MSCRATCH => Ok(self.mscratch),
            csr::MEPC => Ok(self.mepc),
            csr::MCAUSE => Ok(self.mcause),
            csr::MTVAL => Ok(self.mtval),
            csr::MIP => Ok(self.mip()),
            csr::PMPCFG0..=0x3a3 => Ok(self.pmpcfg[usize::from(address - csr::PMPCFG0)]),
            csr::PMPADDR0..=0x3bf => Ok(self.pmpaddr[usize::from(address - csr::PMPADDR0)]),
            csr::MCYCLE => Ok(self.mcycle as u32),
            csr::MINSTRET => Ok(self.minstret as u32),
            csr::MCYCLEH => Ok((self.mcycle >> 32) as u32),
            csr::MINSTRETH => Ok((self.minstret >> 32) as u32),
            csr::MVENDORID => Ok(0),
            csr::MARCHID => Ok(0),
            csr::MIMPID => Ok(0),
            csr::MHARTID => Ok(self.hart),
            csr::MEIEA => {
                let index = write.map_or(0, |value| (value & 0x1f) as usize);
                Ok(Self::csr_window(&self.irq_enable, index) << 16)
            }
            csr::MEIPA => {
                let index = write.map_or(0, |value| (value & 0x1f) as usize);
                let pending = [
                    self.irq_pending[0] | self.irq_force[0],
                    self.irq_pending[1] | self.irq_force[1],
                ];
                Ok(Self::csr_window(&pending, index) << 16)
            }
            csr::MEIFA => {
                let index = write.map_or(0, |value| (value & 0x1f) as usize);
                Ok(Self::csr_window(&self.irq_force, index) << 16)
            }
            csr::MEIPRA => {
                let index = write.map_or(0, |value| (value & 0x7f) as usize);
                Ok(self.priority_window(index) << 16)
            }
            csr::MEINEXT => {
                let next = self.next_irq(self.ppreempt());
                if let Some(irq) = next {
                    let bit = 1u32 << (irq % 32);
                    self.irq_force[irq / 32] &= !bit;
                    Ok((irq as u32) << 2)
                } else {
                    Ok(1 << 31)
                }
            }
            csr::MEICONTEXT => Ok(self.meicontext),
            _ => Err(()),
        }
    }

    fn csr_write(&mut self, address: u16, value: u32) -> Result<(), ()> {
        match address {
            csr::MSTATUS => self.mstatus = value & mstatus::WRITABLE,
            csr::MISA => {}
            csr::MIE => self.mie = value & mie::WRITABLE,
            csr::MTVEC => self.mtvec = value,
            csr::MSTATUSH => {}
            csr::MCOUNTINHIBIT => self.mcountinhibit = value & 0b101,
            csr::MSCRATCH => self.mscratch = value,
            csr::MEPC => self.mepc = value & !1,
            csr::MCAUSE => self.mcause = value,
            csr::MTVAL => self.mtval = value,
            csr::MIP => {}
            csr::PMPCFG0..=0x3a3 => self.pmpcfg[usize::from(address - csr::PMPCFG0)] = value,
            csr::PMPADDR0..=0x3bf => self.pmpaddr[usize::from(address - csr::PMPADDR0)] = value,
            csr::MCYCLE => self.mcycle = (self.mcycle & 0xffff_ffff_0000_0000) | u64::from(value),
            csr::MINSTRET => {
                self.minstret = (self.minstret & 0xffff_ffff_0000_0000) | u64::from(value)
            }
            csr::MCYCLEH => self.mcycle = (self.mcycle & 0xffff_ffff) | (u64::from(value) << 32),
            csr::MINSTRETH => {
                self.minstret = (self.minstret & 0xffff_ffff) | (u64::from(value) << 32)
            }
            csr::MVENDORID | csr::MARCHID | csr::MIMPID | csr::MHARTID => {}
            csr::MEIEA => {
                let index = (value & 0x1f) as usize;
                Self::set_csr_window(&mut self.irq_enable, index, value >> 16);
            }
            csr::MEIPA => {}
            csr::MEIFA => {
                let index = (value & 0x1f) as usize;
                Self::set_csr_window(&mut self.irq_force, index, value >> 16);
            }
            csr::MEIPRA => {
                let index = (value & 0x7f) as usize;
                self.set_priority_window(index, value >> 16);
            }
            csr::MEINEXT => {
                if value & 1 != 0 {
                    self.update_context();
                }
            }
            csr::MEICONTEXT => {
                let clearts = value & meicontext::CLEARTS != 0;
                let kept = self.meicontext & meicontext::MRETEIRQ;
                self.meicontext = (value & !meicontext::CLEARTS & !meicontext::MRETEIRQ) | kept;
                if clearts {
                    let saved_timer = self.mie & mie::MTIE;
                    let saved_soft = self.mie & mie::MSIE;
                    self.mie &= !(mie::MTIE | mie::MSIE);
                    if saved_timer != 0 {
                        self.meicontext |= meicontext::MTIESAVE;
                    }
                    if saved_soft != 0 {
                        self.meicontext |= meicontext::MSIESAVE;
                    }
                } else {
                    self.meicontext &= !(meicontext::MTIESAVE | meicontext::MSIESAVE);
                }
            }
            _ => return Err(()),
        }
        Ok(())
    }

    fn write_rd(&mut self, rd: u32, value: u32) {
        if rd != 0 {
            self.x[rd as usize] = value;
        }
    }

    fn read_rs(&self, rs: u32) -> u32 {
        self.x[rs as usize]
    }

    /// Take a synchronous trap. `pc` is the faulting instruction's address;
    /// `pc` was already advanced past it before execution began.
    pub fn trap(&mut self, pc: u32, cause: u32, tval: u32) {
        self.mepc = pc;
        self.mcause = cause;
        self.mtval = tval;
        let enabled = self.mstatus & mstatus::MIE != 0;
        self.mstatus &= !(mstatus::MIE | mstatus::MPIE | mstatus::MPP);
        self.mstatus |= mstatus::MPP;
        if enabled {
            self.mstatus |= mstatus::MPIE;
        }
        self.pc = self.vector(cause);
        self.waiting = false;
    }

    fn vector(&self, cause: u32) -> u32 {
        let base = self.mtvec & !3;
        if self.mtvec & 3 == 1 && cause & cause::INTERRUPT != 0 {
            base.wrapping_add(4 * (cause & 0x1f))
        } else {
            base
        }
    }

    /// The interrupt the hart should take now, if any.
    pub fn pending_interrupt(&self) -> Option<u32> {
        if self.mstatus & mstatus::MIE == 0 {
            return None;
        }
        let mip = self.mip();
        if mip & self.mie & mip::MEIP != 0 {
            return Some(cause::INTERRUPT | cause::MACHINE_EXTERNAL);
        }
        if mip & self.mie & mip::MSIP != 0 {
            return Some(cause::INTERRUPT | cause::MACHINE_SOFTWARE);
        }
        if mip & self.mie & mip::MTIP != 0 {
            return Some(cause::INTERRUPT | cause::MACHINE_TIMER);
        }
        None
    }

    fn take_interrupt(&mut self, cause: u32) {
        let pc = self.pc;
        self.mepc = pc;
        self.mcause = cause;
        self.mtval = 0;
        let enabled = self.mstatus & mstatus::MIE != 0;
        self.mstatus &= !(mstatus::MIE | mstatus::MPIE | mstatus::MPP);
        self.mstatus |= mstatus::MPP;
        if enabled {
            self.mstatus |= mstatus::MPIE;
        }
        if cause & 0x1f == cause::MACHINE_EXTERNAL {
            let next = self.next_irq(self.preempt());
            self.save_context(next);
        }
        self.pc = self.vector(cause);
        self.waiting = false;
    }

    /// Execute one instruction. The returned count is the cycles the
    /// instruction costs in this model: one for a compressed encoding, two
    /// for a 32-bit one.
    pub fn step(&mut self, bus: &mut impl Bus) -> Result<u32, Fault> {
        if self.waiting {
            if self.mip() & self.mie != 0 {
                self.waiting = false;
            } else {
                return Ok(1);
            }
        }
        if let Some(cause) = self.pending_interrupt() {
            self.take_interrupt(cause);
            return Ok(1);
        }
        let pc = self.pc;
        let Some((instruction, len)) = self.fetch(bus, pc)? else {
            return Ok(1);
        };
        self.pc = pc.wrapping_add(len);
        self.execute(bus, instruction, pc, len)?;
        self.mcycle = self.mcycle.wrapping_add(1);
        if self.mcountinhibit & 0b100 == 0 {
            self.minstret = self.minstret.wrapping_add(1);
        }
        Ok(if len == 2 { 1 } else { 2 })
    }

    fn fetch(&mut self, bus: &mut impl Bus, pc: u32) -> Result<Option<(u32, u32)>, Fault> {
        if pc & 1 != 0 {
            self.trap(pc, cause::INSTRUCTION_MISALIGNED, pc);
            return Ok(None);
        }
        let low = match bus.read16(pc) {
            Ok(value) => value & 0xffff,
            Err(Fault::Bus { .. }) => {
                self.trap(pc, cause::INSTRUCTION_ACCESS, pc);
                return Ok(None);
            }
            Err(fault) => return Err(fault),
        };
        if low & 3 != 3 {
            return Ok(Some((low, 2)));
        }
        let high = match bus.read16(pc.wrapping_add(2)) {
            Ok(value) => value & 0xffff,
            Err(Fault::Bus { .. }) => {
                self.trap(pc, cause::INSTRUCTION_ACCESS, pc);
                return Ok(None);
            }
            Err(fault) => return Err(fault),
        };
        Ok(Some((low | (high << 16), 4)))
    }

    fn execute(
        &mut self,
        bus: &mut impl Bus,
        instruction: u32,
        pc: u32,
        len: u32,
    ) -> Result<(), Fault> {
        if len == 2 {
            self.execute16(bus, instruction & 0xffff, pc);
        } else {
            self.execute32(bus, instruction, pc);
        }
        Ok(())
    }

    fn execute32(&mut self, bus: &mut impl Bus, instruction: u32, pc: u32) {
        let opcode = instruction & 0x7f;
        let rd = (instruction >> 7) & 0x1f;
        let funct3 = (instruction >> 12) & 7;
        let rs1 = (instruction >> 15) & 0x1f;
        let rs2 = (instruction >> 20) & 0x1f;
        let funct7 = instruction >> 25;
        let immediate_i = ((instruction as i32) >> 20) as u32;
        let immediate_s = sign_extend(((instruction >> 25) << 5) | ((instruction >> 7) & 0x1f), 12);
        let immediate_b = sign_extend(
            ((instruction >> 31) & 1) << 12
                | ((instruction >> 7) & 1) << 11
                | ((instruction >> 25) & 0x3f) << 5
                | ((instruction >> 8) & 0xf) << 1,
            13,
        );
        let immediate_u = instruction & 0xffff_f000;
        let immediate_j = sign_extend(
            ((instruction >> 31) & 1) << 20
                | ((instruction >> 12) & 0xff) << 12
                | ((instruction >> 20) & 1) << 11
                | ((instruction >> 21) & 0x3ff) << 1,
            21,
        );

        match opcode {
            0x37 => self.write_rd(rd, immediate_u),
            0x17 => self.write_rd(rd, pc.wrapping_add(immediate_u)),
            0x6f => {
                let target = pc.wrapping_add(immediate_j);
                self.write_rd(rd, self.pc);
                self.pc = target & !1;
            }
            0x67 => {
                let target = self.read_rs(rs1).wrapping_add(immediate_i) & !1;
                self.write_rd(rd, self.pc);
                self.pc = target;
            }
            0x63 => {
                let a = self.read_rs(rs1);
                let b = self.read_rs(rs2);
                let taken = match funct3 {
                    0 => a == b,
                    1 => a != b,
                    4 => (a as i32) < (b as i32),
                    5 => (a as i32) >= (b as i32),
                    6 => a < b,
                    7 => a >= b,
                    _ => {
                        self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                        return;
                    }
                };
                if taken {
                    self.pc = pc.wrapping_add(immediate_b) & !1;
                }
            }
            0x03 => {
                let address = self.read_rs(rs1).wrapping_add(immediate_i);
                let (size, signed) = match funct3 {
                    0 => (1, true),
                    1 => (2, true),
                    2 => (4, false),
                    4 => (1, false),
                    5 => (2, false),
                    _ => {
                        self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                        return;
                    }
                };
                if let Some(value) = self.load(bus, address, size, signed, pc) {
                    self.write_rd(rd, value);
                }
            }
            0x23 => {
                let address = self.read_rs(rs1).wrapping_add(immediate_s);
                let value = self.read_rs(rs2);
                let size = match funct3 {
                    0 => 1,
                    1 => 2,
                    2 => 4,
                    _ => {
                        self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                        return;
                    }
                };
                self.store(bus, address, size, value, pc);
            }
            0x13 => self.op_imm(rd, rs1, funct3, funct7, immediate_i, instruction, pc),
            0x33 => self.op(rd, rs1, rs2, funct3, funct7, instruction, pc),
            0x0f => {
                // FENCE and FENCE.I have no effect on this in-order model.
            }
            0x73 => self.system(bus, instruction, rd, funct3, rs1, rs2, funct7, pc),
            0x2f => self.atomic(bus, instruction, rd, funct3, rs1, rs2, funct7, pc),
            _ => self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn op_imm(
        &mut self,
        rd: u32,
        rs1: u32,
        funct3: u32,
        funct7: u32,
        immediate: u32,
        instruction: u32,
        pc: u32,
    ) {
        let a = self.read_rs(rs1);
        let shamt = immediate & 0x1f;
        let value = match funct3 {
            0 => a.wrapping_add(immediate),
            2 => ((a as i32) < (immediate as i32)) as u32,
            3 => (a < immediate) as u32,
            4 => a ^ immediate,
            6 => a | immediate,
            7 => a & immediate,
            1 => {
                if funct7 == 0 {
                    a << shamt
                } else {
                    match self.op_imm_bitmanip(a, immediate) {
                        Some(value) => value,
                        None => {
                            self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                            return;
                        }
                    }
                }
            }
            5 => match funct7 {
                0 => a >> shamt,
                0x20 => ((a as i32) >> shamt) as u32,
                0x30 => a.rotate_right(shamt),
                0x24 => (a >> shamt) & 1,
                0x14 if immediate == 0x287 => {
                    let mut out = 0u32;
                    for byte in a.to_le_bytes() {
                        out = (out << 8) | if byte == 0 { 0 } else { 0xff };
                    }
                    out
                }
                0x34 if immediate == 0x698 => a.swap_bytes(),
                _ => {
                    self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                    return;
                }
            },
            _ => {
                self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                return;
            }
        };
        self.write_rd(rd, value);
    }

    /// The `OP-IMM` half of Zba/Zbb/Zbs: `clz`, `ctz`, `cpop`, `sext.b`,
    /// `sext.h`, `rev8`, `orc.b`, `bseti`, `bclri` and `binvi`.
    fn op_imm_bitmanip(&self, a: u32, immediate: u32) -> Option<u32> {
        Some(match immediate {
            0x600 => a.leading_zeros(),
            0x601 => a.trailing_zeros(),
            0x602 => a.count_ones(),
            0x604 => (a as i8 as i32) as u32,
            0x605 => (a as i16 as i32) as u32,
            0x698 => a.swap_bytes(),
            0x287 => {
                let mut out = 0u32;
                for byte in a.to_le_bytes() {
                    out = (out << 8) | if byte == 0 { 0 } else { 0xff };
                }
                out
            }
            _ => {
                let shamt = immediate & 0x1f;
                match immediate >> 5 {
                    0x14 => a | (1 << shamt),
                    0x24 => a & !(1 << shamt),
                    0x34 => a ^ (1 << shamt),
                    _ => return None,
                }
            }
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn op(
        &mut self,
        rd: u32,
        rs1: u32,
        rs2: u32,
        funct3: u32,
        funct7: u32,
        instruction: u32,
        pc: u32,
    ) {
        let a = self.read_rs(rs1);
        let b = self.read_rs(rs2);
        let value = match funct7 {
            0x00 => match funct3 {
                0 => a.wrapping_add(b),
                1 => a << (b & 0x1f),
                2 => ((a as i32) < (b as i32)) as u32,
                3 => (a < b) as u32,
                4 => a ^ b,
                5 => a >> (b & 0x1f),
                6 => a | b,
                7 => a & b,
                _ => unreachable!(),
            },
            0x20 => match funct3 {
                0 => a.wrapping_sub(b),
                4 => !(a ^ b),
                5 => ((a as i32) >> (b & 0x1f)) as u32,
                6 => a | !b,
                7 => a & !b,
                _ => {
                    self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                    return;
                }
            },
            0x01 => match funct3 {
                0 => a.wrapping_mul(b),
                1 => {
                    let product = i64::from(a as i32) * i64::from(b as i32);
                    (product >> 32) as u32
                }
                2 => {
                    let product = i128::from(a as i32) * i128::from(b);
                    (product >> 32) as u32
                }
                3 => {
                    let product = u64::from(a) * u64::from(b);
                    (product >> 32) as u32
                }
                // Division by zero returns all ones, and the overflow case
                // (`INT_MIN / -1`) returns the dividend, as the ISA defines.
                4 => match (a as i32).checked_div(b as i32) {
                    Some(quotient) => quotient as u32,
                    None if b == 0 => 0xffff_ffff,
                    None => a,
                },
                5 => a.checked_div(b).unwrap_or(0xffff_ffff),
                6 => match (a as i32).checked_rem(b as i32) {
                    Some(remainder) => remainder as u32,
                    None if b == 0 => a,
                    None => 0,
                },
                7 => a.checked_rem(b).unwrap_or(a),
                _ => unreachable!(),
            },
            0x10 => match funct3 {
                2 => (a << 1).wrapping_add(b),
                4 => (a << 2).wrapping_add(b),
                6 => (a << 3).wrapping_add(b),
                _ => {
                    self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                    return;
                }
            },
            0x05 => match funct3 {
                4 => (a as i32).min(b as i32) as u32,
                5 => a.min(b),
                6 => (a as i32).max(b as i32) as u32,
                7 => a.max(b),
                _ => {
                    self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                    return;
                }
            },
            0x30 => match funct3 {
                1 => a.rotate_left(b & 0x1f),
                5 => a.rotate_right(b & 0x1f),
                _ => {
                    self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                    return;
                }
            },
            0x04 => match funct3 {
                4 if rs2 == 0 => a & 0xffff,
                _ => {
                    self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                    return;
                }
            },
            0x14 => match funct3 {
                1 => a | (1 << (b & 0x1f)),
                _ => {
                    self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                    return;
                }
            },
            0x24 => match funct3 {
                1 => a & !(1 << (b & 0x1f)),
                5 => (a >> (b & 0x1f)) & 1,
                _ => {
                    self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                    return;
                }
            },
            0x34 => match funct3 {
                1 => a ^ (1 << (b & 0x1f)),
                _ => {
                    self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                    return;
                }
            },
            _ => {
                self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                return;
            }
        };
        self.write_rd(rd, value);
    }

    #[allow(clippy::too_many_arguments)]
    fn system(
        &mut self,
        _bus: &mut impl Bus,
        instruction: u32,
        rd: u32,
        funct3: u32,
        rs1: u32,
        _rs2: u32,
        funct7: u32,
        pc: u32,
    ) {
        if funct3 == 0 {
            match instruction {
                0x0000_0073 => self.trap(pc, cause::ECALL_FROM_M, 0),
                0x0010_0073 => self.trap(pc, cause::BREAKPOINT, pc),
                0x3020_0073 => self.mret(),
                0x1050_0073 => self.waiting = true,
                _ if funct7 == 0x09 => {}
                _ => self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction),
            }
            return;
        }
        let address = (instruction >> 20) as u16;
        let immediate = rs1;
        let source = match funct3 {
            1..=3 => self.read_rs(rs1),
            5..=7 => immediate,
            _ => 0,
        };
        let (is_write, write_value) = match funct3 {
            1 => (true, Some(source)),
            2 => (source != 0, Some(source)),
            3 => (source != 0, Some(source)),
            5 => (true, Some(source)),
            6 => (source != 0, Some(source)),
            7 => (source != 0, Some(source)),
            _ => (false, None),
        };
        let old = match self.csr_read(address, write_value) {
            Ok(value) => value,
            Err(()) => {
                self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                return;
            }
        };
        if is_write {
            let new = match funct3 {
                1 | 5 => write_value.unwrap_or(0),
                2 | 6 => old | write_value.unwrap_or(0),
                3 | 7 => old & !write_value.unwrap_or(0),
                _ => old,
            };
            if self.csr_write(address, new).is_err() {
                self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                return;
            }
        }
        if rd != 0 {
            self.write_rd(rd, old);
        }
    }

    fn mret(&mut self) {
        let mpie = self.mstatus & mstatus::MPIE != 0;
        self.mstatus &= !(mstatus::MIE | mstatus::MPIE | mstatus::MPP);
        self.mstatus |= mstatus::MPP;
        if mpie {
            self.mstatus |= mstatus::MIE;
        }
        if self.meicontext & meicontext::MRETEIRQ != 0 {
            self.restore_context();
        }
        self.pc = self.mepc & !1;
    }

    fn load(
        &mut self,
        bus: &mut impl Bus,
        address: u32,
        size: u32,
        signed: bool,
        pc: u32,
    ) -> Option<u32> {
        if !address.is_multiple_of(size) {
            self.trap(pc, cause::LOAD_MISALIGNED, address);
            return None;
        }
        let result = match size {
            1 => bus.read8(address),
            2 => bus.read16(address),
            _ => bus.read32(address),
        };
        match result {
            Ok(value) => Some(match (size, signed) {
                (1, true) => (value as u8 as i8 as i32) as u32,
                (2, true) => (value as u16 as i16 as i32) as u32,
                _ => value,
            }),
            Err(_) => {
                self.trap(pc, cause::LOAD_ACCESS, address);
                None
            }
        }
    }

    fn store(&mut self, bus: &mut impl Bus, address: u32, size: u32, value: u32, pc: u32) {
        if !address.is_multiple_of(size) {
            self.trap(pc, cause::STORE_MISALIGNED, address);
            return;
        }
        self.reservation = None;
        let result = match size {
            1 => bus.write8(address, value),
            2 => bus.write16(address, value),
            _ => bus.write32(address, value),
        };
        if result.is_err() {
            self.trap(pc, cause::STORE_ACCESS, address);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn atomic(
        &mut self,
        bus: &mut impl Bus,
        instruction: u32,
        rd: u32,
        funct3: u32,
        rs1: u32,
        rs2: u32,
        funct7: u32,
        pc: u32,
    ) {
        if funct3 != 2 {
            self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
            return;
        }
        let address = self.read_rs(rs1);
        if address & 3 != 0 {
            self.trap(pc, cause::LOAD_MISALIGNED, address);
            return;
        }
        let funct5 = funct7 >> 2;
        match funct5 {
            0x02 => match bus.read32(address) {
                Ok(value) => {
                    self.reservation = Some(address);
                    self.write_rd(rd, value);
                }
                Err(_) => self.trap(pc, cause::LOAD_ACCESS, address),
            },
            0x03 => {
                let success = self.reservation == Some(address);
                self.reservation = None;
                if success {
                    if bus.write32(address, self.read_rs(rs2)).is_err() {
                        self.trap(pc, cause::STORE_ACCESS, address);
                        return;
                    }
                    self.write_rd(rd, 0);
                } else {
                    self.write_rd(rd, 1);
                }
            }
            _ => {
                let old = match bus.read32(address) {
                    Ok(value) => value,
                    Err(_) => {
                        self.trap(pc, cause::LOAD_ACCESS, address);
                        return;
                    }
                };
                let operand = self.read_rs(rs2);
                let value = match funct5 {
                    0x00 => old.wrapping_add(operand),
                    0x01 => operand,
                    0x04 => old ^ operand,
                    0x08 => old | operand,
                    0x0c => old & operand,
                    0x10 => (old as i32).min(operand as i32) as u32,
                    0x14 => (old as i32).max(operand as i32) as u32,
                    0x18 => old.min(operand),
                    0x1c => old.max(operand),
                    _ => {
                        self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                        return;
                    }
                };
                if bus.write32(address, value).is_err() {
                    self.trap(pc, cause::STORE_ACCESS, address);
                    return;
                }
                self.write_rd(rd, old);
            }
        }
    }

    fn execute16(&mut self, bus: &mut impl Bus, instruction: u32, pc: u32) {
        let quadrant = instruction & 3;
        let rd = (instruction >> 7) & 0x1f;
        let rs2 = (instruction >> 2) & 0x1f;
        match quadrant {
            0 => {
                let funct3 = (instruction >> 13) & 7;
                let rd_p = 8 + ((instruction >> 2) & 7);
                let rs1_p = 8 + ((instruction >> 7) & 7);
                match funct3 {
                    0 => {
                        let immediate = ((instruction >> 7) & 0xf) << 6
                            | ((instruction >> 11) & 3) << 4
                            | ((instruction >> 5) & 1) << 3
                            | ((instruction >> 6) & 1) << 2;
                        if immediate == 0 {
                            self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                        } else {
                            self.write_rd(rd_p, self.x[2].wrapping_add(immediate));
                        }
                    }
                    2 | 6 => {
                        let immediate = ((instruction >> 5) & 1) << 6
                            | ((instruction >> 10) & 7) << 3
                            | ((instruction >> 6) & 1) << 2;
                        let address = self.x[rs1_p as usize].wrapping_add(immediate);
                        if funct3 == 2 {
                            if let Some(value) = self.load(bus, address, 4, false, pc) {
                                self.write_rd(rd_p, value);
                            }
                        } else {
                            self.store(bus, address, 4, self.x[rd_p as usize], pc);
                        }
                    }
                    _ => self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction),
                }
            }
            1 => {
                let funct3 = (instruction >> 13) & 7;
                let immediate6 = ((instruction >> 12) & 1) << 5 | ((instruction >> 2) & 0x1f);
                let immediate6 = sext(immediate6, 6);
                match funct3 {
                    0 => self.write_rd(rd, self.read_rs(rd).wrapping_add(immediate6)),
                    1 => {
                        self.write_rd(1, self.pc);
                        self.pc = pc.wrapping_add(sext(self.cj_immediate(instruction), 12)) & !1;
                    }
                    2 => self.write_rd(rd, immediate6),
                    3 => {
                        if rd == 2 {
                            let immediate = ((instruction >> 12) & 1) << 9
                                | ((instruction >> 6) & 1) << 4
                                | ((instruction >> 5) & 1) << 6
                                | ((instruction >> 3) & 3) << 7
                                | ((instruction >> 2) & 1) << 5;
                            let immediate = sext(immediate, 10);
                            self.write_rd(2, self.x[2].wrapping_add(immediate));
                        } else if rd != 0 {
                            self.write_rd(rd, immediate6 << 12);
                        } else {
                            self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                        }
                    }
                    4 => {
                        let funct2 = (instruction >> 10) & 3;
                        let rd_p = 8 + ((instruction >> 7) & 7);
                        match funct2 {
                            0 | 1 => {
                                let shamt =
                                    ((instruction >> 2) & 0x1f) | (((instruction >> 12) & 1) << 5);
                                let value = if funct2 == 0 {
                                    self.x[rd_p as usize] >> shamt
                                } else {
                                    ((self.x[rd_p as usize] as i32) >> shamt) as u32
                                };
                                self.write_rd(rd_p, value);
                            }
                            2 => {
                                let value = self.x[rd_p as usize] & immediate6;
                                self.write_rd(rd_p, value);
                            }
                            _ => {
                                let sub = (instruction >> 12) & 1 != 0;
                                let which = (instruction >> 5) & 3;
                                if sub {
                                    self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                                    return;
                                }
                                let rs2_p = 8 + ((instruction >> 2) & 7);
                                let a = self.x[rd_p as usize];
                                let b = self.x[rs2_p as usize];
                                let value = match which {
                                    0 => a.wrapping_sub(b),
                                    1 => a ^ b,
                                    2 => a | b,
                                    _ => a & b,
                                };
                                self.write_rd(rd_p, value);
                            }
                        }
                    }
                    5 => {
                        let target = pc.wrapping_add(sext(self.cj_immediate(instruction), 12)) & !1;
                        self.pc = target;
                    }
                    6 | 7 => {
                        let rs1_p = 8 + ((instruction >> 7) & 7);
                        let offset = sext(self.cb_immediate(instruction), 9);
                        let a = self.x[rs1_p as usize];
                        let taken = if funct3 == 6 { a == 0 } else { a != 0 };
                        if taken {
                            self.pc = pc.wrapping_add(offset) & !1;
                        }
                    }
                    _ => self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction),
                }
            }
            2 => {
                let funct3 = (instruction >> 13) & 7;
                match funct3 {
                    0 => {
                        let shamt = ((instruction >> 2) & 0x1f) | (((instruction >> 12) & 1) << 5);
                        if rd != 0 {
                            self.write_rd(rd, self.x[rd as usize] << shamt);
                        }
                    }
                    2 => {
                        if rd == 0 {
                            self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                            return;
                        }
                        let immediate = ((instruction >> 12) & 1) << 5
                            | ((instruction >> 4) & 7) << 2
                            | ((instruction >> 2) & 3) << 6;
                        let address = self.x[2].wrapping_add(immediate);
                        if let Some(value) = self.load(bus, address, 4, false, pc) {
                            self.write_rd(rd, value);
                        }
                    }
                    4 => {
                        let bit12 = (instruction >> 12) & 1 != 0;
                        let rs1 = (instruction >> 7) & 0x1f;
                        if !bit12 {
                            if rs2 == 0 {
                                if rs1 == 0 {
                                    self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction);
                                } else {
                                    self.pc = self.x[rs1 as usize] & !1;
                                }
                            } else {
                                self.write_rd(rs1, self.read_rs(rs2));
                            }
                        } else if rs1 == 0 && rs2 == 0 {
                            self.trap(pc, cause::BREAKPOINT, pc);
                        } else if rs2 == 0 {
                            let target = self.x[rs1 as usize] & !1;
                            self.write_rd(1, self.pc);
                            self.pc = target;
                        } else {
                            self.write_rd(rs1, self.read_rs(rs1).wrapping_add(self.read_rs(rs2)));
                        }
                    }
                    6 => {
                        let immediate =
                            ((instruction >> 9) & 0xf) << 2 | ((instruction >> 7) & 3) << 6;
                        let address = self.x[2].wrapping_add(immediate);
                        self.store(bus, address, 4, self.read_rs(rs2), pc);
                    }
                    _ => self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction),
                }
            }
            _ => self.trap(pc, cause::ILLEGAL_INSTRUCTION, instruction),
        }
    }

    fn cj_immediate(&self, instruction: u32) -> u32 {
        ((instruction >> 12) & 1) << 11
            | ((instruction >> 11) & 1) << 4
            | ((instruction >> 9) & 3) << 8
            | ((instruction >> 8) & 1) << 10
            | ((instruction >> 7) & 1) << 6
            | ((instruction >> 6) & 1) << 7
            | ((instruction >> 3) & 7) << 1
            | ((instruction >> 2) & 1) << 5
    }

    fn cb_immediate(&self, instruction: u32) -> u32 {
        ((instruction >> 12) & 1) << 8
            | ((instruction >> 10) & 3) << 3
            | ((instruction >> 5) & 3) << 6
            | ((instruction >> 3) & 3) << 1
            | ((instruction >> 2) & 1) << 5
    }
}

/// A textual RISC-V disassembly, shaped like [`crate::thumb::decode`] so the
/// debug surface can show either architecture's instructions.
pub fn disassemble(bus: &mut impl Bus, addr: u32, count: usize) -> String {
    let mut text = String::new();
    let mut pc = addr;
    for _ in 0..count {
        let low = match bus.read16(pc) {
            Ok(value) => value & 0xffff,
            Err(_) => break,
        };
        let (instruction, len) = if low & 3 == 3 {
            match bus.read16(pc.wrapping_add(2)) {
                Ok(high) => (low | ((high & 0xffff) << 16), 4),
                Err(_) => break,
            }
        } else {
            (low, 2)
        };
        text.push_str(&format!(
            "{pc:#010x}: {instruction:08x}  {}\n",
            mnemonic(instruction, pc, len)
        ));
        pc = pc.wrapping_add(len);
    }
    text
}

fn register(index: u32) -> &'static str {
    const NAMES: [&str; 32] = [
        "zero", "ra", "sp", "gp", "tp", "t0", "t1", "t2", "s0", "s1", "a0", "a1", "a2", "a3", "a4",
        "a5", "a6", "a7", "s2", "s3", "s4", "s5", "s6", "s7", "s8", "s9", "s10", "s11", "t3", "t4",
        "t5", "t6",
    ];
    NAMES[(index & 0x1f) as usize]
}

/// Widen a `bits`-wide immediate field to 32 bits, keeping its sign. The
/// branch and jump fields are scattered across the instruction, so their sign
/// bit is not bit 31 of the raw value and a plain `as i32` would turn every
/// backwards branch into a large forwards one.
fn sign_extend(value: u32, bits: u32) -> u32 {
    let shift = 32 - bits;
    (((value << shift) as i32) >> shift) as u32
}

fn mnemonic(instruction: u32, pc: u32, len: u32) -> String {
    if len == 2 {
        return compressed_mnemonic(instruction, pc);
    }
    let opcode = instruction & 0x7f;
    let rd = (instruction >> 7) & 0x1f;
    let funct3 = (instruction >> 12) & 7;
    let rs1 = (instruction >> 15) & 0x1f;
    let rs2 = (instruction >> 20) & 0x1f;
    let funct7 = instruction >> 25;
    let immediate_i = ((instruction as i32) >> 20) as u32;
    let immediate_s = sign_extend(((instruction >> 25) << 5) | ((instruction >> 7) & 0x1f), 12);
    let immediate_b = sign_extend(
        ((instruction >> 31) & 1) << 12
            | ((instruction >> 7) & 1) << 11
            | ((instruction >> 25) & 0x3f) << 5
            | ((instruction >> 8) & 0xf) << 1,
        13,
    );
    let immediate_u = instruction & 0xffff_f000;
    let immediate_j = sign_extend(
        ((instruction >> 31) & 1) << 20
            | ((instruction >> 12) & 0xff) << 12
            | ((instruction >> 20) & 1) << 11
            | ((instruction >> 21) & 0x3ff) << 1,
        21,
    );
    match opcode {
        0x37 => format!("lui {}, {:#x}", register(rd), immediate_u >> 12),
        0x17 => format!("auipc {}, {:#x}", register(rd), immediate_u >> 12),
        0x6f => format!("jal {}, {:#x}", register(rd), pc.wrapping_add(immediate_j)),
        0x67 => format!(
            "jalr {}, {}({})",
            register(rd),
            immediate_i as i32,
            register(rs1)
        ),
        0x63 => {
            let name = match funct3 {
                0 => "beq",
                1 => "bne",
                4 => "blt",
                5 => "bge",
                6 => "bltu",
                7 => "bgeu",
                _ => "?",
            };
            format!(
                "{name} {}, {}, {:#x}",
                register(rs1),
                register(rs2),
                pc.wrapping_add(immediate_b)
            )
        }
        0x03 => {
            let name = match funct3 {
                0 => "lb",
                1 => "lh",
                2 => "lw",
                4 => "lbu",
                5 => "lhu",
                _ => "?",
            };
            format!(
                "{name} {}, {}({})",
                register(rd),
                immediate_i as i32,
                register(rs1)
            )
        }
        0x23 => {
            let name = match funct3 {
                0 => "sb",
                1 => "sh",
                2 => "sw",
                _ => "?",
            };
            format!(
                "{name} {}, {}({})",
                register(rs2),
                immediate_s as i32,
                register(rs1)
            )
        }
        0x13 | 0x33 => {
            let name = data_name(funct3, funct7, instruction);
            if opcode == 0x13 && funct3 == 1 && funct7 == 0 {
                format!(
                    "slli {}, {}, {}",
                    register(rd),
                    register(rs1),
                    immediate_i & 0x1f
                )
            } else if opcode == 0x13 && funct3 == 5 && funct7 == 0x20 {
                format!(
                    "srai {}, {}, {}",
                    register(rd),
                    register(rs1),
                    immediate_i & 0x1f
                )
            } else if opcode == 0x33 {
                format!(
                    "{name} {}, {}, {}",
                    register(rd),
                    register(rs1),
                    register(rs2)
                )
            } else {
                format!(
                    "{name} {}, {}, {}",
                    register(rd),
                    register(rs1),
                    immediate_i as i32
                )
            }
        }
        0x0f => "fence".into(),
        0x73 => match instruction {
            0x0000_0073 => "ecall".into(),
            0x0010_0073 => "ebreak".into(),
            0x3020_0073 => "mret".into(),
            0x1050_0073 => "wfi".into(),
            _ => {
                let address = (instruction >> 20) as u16;
                match funct3 {
                    1 => format!("csrrw {}, {:#x}, {}", register(rd), address, register(rs1)),
                    2 => format!("csrrs {}, {:#x}, {}", register(rd), address, register(rs1)),
                    3 => format!("csrrc {}, {:#x}, {}", register(rd), address, register(rs1)),
                    5 => format!("csrrwi {}, {:#x}, {}", register(rd), address, rs1),
                    6 => format!("csrrsi {}, {:#x}, {}", register(rd), address, rs1),
                    7 => format!("csrrci {}, {:#x}, {}", register(rd), address, rs1),
                    _ => "c.illegal".into(),
                }
            }
        },
        0x2f => {
            let funct5 = funct7 >> 2;
            let name = match funct5 {
                0x02 => "lr.w",
                0x03 => "sc.w",
                0x00 => "amoadd.w",
                0x01 => "amoswap.w",
                0x04 => "amoxor.w",
                0x08 => "amoor.w",
                0x0c => "amoand.w",
                0x10 => "amomin.w",
                0x14 => "amomax.w",
                0x18 => "amominu.w",
                0x1c => "amomaxu.w",
                _ => "?",
            };
            format!(
                "{name} {}, {}, ({})",
                register(rd),
                register(rs2),
                register(rs1)
            )
        }
        _ => format!(".word {instruction:#010x}"),
    }
}

fn data_name(funct3: u32, funct7: u32, instruction: u32) -> &'static str {
    if instruction & 0x7f == 0x33 {
        match (funct7, funct3) {
            (0x00, 0) => "add",
            (0x00, 1) => "sll",
            (0x00, 2) => "slt",
            (0x00, 3) => "sltu",
            (0x00, 4) => "xor",
            (0x00, 5) => "srl",
            (0x00, 6) => "or",
            (0x00, 7) => "and",
            (0x20, 0) => "sub",
            (0x20, 5) => "sra",
            (0x01, 0) => "mul",
            (0x01, 1) => "mulh",
            (0x01, 2) => "mulhsu",
            (0x01, 3) => "mulhu",
            (0x01, 4) => "div",
            (0x01, 5) => "divu",
            (0x01, 6) => "rem",
            (0x01, 7) => "remu",
            (0x10, 2) => "sh1add",
            (0x10, 4) => "sh2add",
            (0x10, 6) => "sh3add",
            (0x20, 4) => "xnor",
            (0x20, 6) => "orn",
            (0x20, 7) => "andn",
            (0x05, 4) => "minu",
            (0x05, 5) => "maxu",
            (0x05, 6) => "min",
            (0x05, 7) => "max",
            (0x30, 1) => "rol",
            (0x30, 5) => "ror",
            (0x04, 4) => "zext.h",
            (0x14, 1) => "bset",
            (0x24, 1) => "bclr",
            (0x24, 5) => "bext",
            (0x34, 1) => "binv",
            _ => "?",
        }
    } else {
        match funct3 {
            0 => "addi",
            2 => "slti",
            3 => "sltiu",
            4 => "xori",
            6 => "ori",
            7 => "andi",
            1 => match funct7 {
                0x30 => "clz",
                0x14 => "bseti",
                0x24 => "bclri",
                0x34 => "binvi",
                _ => "slli",
            },
            5 => match funct7 {
                0x20 => "srai",
                0x30 => "rori",
                0x24 => "bexti",
                _ => "srli",
            },
            _ => "?",
        }
    }
}

fn compressed_mnemonic(instruction: u32, pc: u32) -> String {
    let quadrant = instruction & 3;
    let rd = (instruction >> 7) & 0x1f;
    let rs2 = (instruction >> 2) & 0x1f;
    match quadrant {
        0 => {
            let funct3 = (instruction >> 13) & 7;
            let rd_p = 8 + ((instruction >> 2) & 7);
            let rs1_p = 8 + ((instruction >> 7) & 7);
            match funct3 {
                0 => "c.addi4spn".into(),
                2 => format!(
                    "c.lw {}, {}({})",
                    register(rd_p),
                    (((instruction >> 5) & 1) << 6
                        | ((instruction >> 10) & 7) << 3
                        | ((instruction >> 6) & 1) << 2),
                    register(rs1_p)
                ),
                6 => format!(
                    "c.sw {}, {}({})",
                    register(rd_p),
                    (((instruction >> 5) & 1) << 6
                        | ((instruction >> 10) & 7) << 3
                        | ((instruction >> 6) & 1) << 2),
                    register(rs1_p)
                ),
                _ => "c.illegal".into(),
            }
        }
        1 => {
            let funct3 = (instruction >> 13) & 7;
            let immediate = sext(
                ((instruction >> 12) & 1) << 5 | ((instruction >> 2) & 0x1f),
                6,
            ) as i32;
            match funct3 {
                0 => format!("c.addi {}, {}", register(rd), immediate),
                2 => format!("c.li {}, {}", register(rd), immediate),
                3 if rd == 2 => "c.addi16sp".into(),
                3 => format!("c.lui {}, {:#x}", register(rd), (immediate as u32) << 12),
                4 => match (instruction >> 10) & 3 {
                    0 => "c.srli".into(),
                    1 => "c.srai".into(),
                    2 => "c.andi".into(),
                    _ => match (instruction >> 5) & 3 {
                        0 => "c.sub".into(),
                        1 => "c.xor".into(),
                        2 => "c.or".into(),
                        _ => "c.and".into(),
                    },
                },
                5 => format!("c.j {:#x}", pc.wrapping_add(sext(cj_of(instruction), 12))),
                _ => format!(
                    "{} {}, {:#x}",
                    if funct3 == 6 { "c.beqz" } else { "c.bnez" },
                    register(8 + ((instruction >> 7) & 7)),
                    pc.wrapping_add(sext(cb_of(instruction), 9))
                ),
            }
        }
        2 => {
            let funct3 = (instruction >> 13) & 7;
            match funct3 {
                0 => format!("c.slli {}, {}", register(rd), (instruction >> 2) & 0x1f),
                2 => format!("c.lwsp {}, (sp)", register(rd)),
                4 => {
                    let bit12 = (instruction >> 12) & 1 != 0;
                    if !bit12 {
                        if rs2 == 0 {
                            format!("c.jr {}", register(rd))
                        } else {
                            format!("c.mv {}, {}", register(rd), register(rs2))
                        }
                    } else if rd == 0 && rs2 == 0 {
                        "c.ebreak".into()
                    } else if rs2 == 0 {
                        format!("c.jalr {}", register(rd))
                    } else {
                        format!("c.add {}, {}", register(rd), register(rs2))
                    }
                }
                6 => format!("c.swsp {}, (sp)", register(rs2)),
                _ => "c.illegal".into(),
            }
        }
        _ => "c.illegal".into(),
    }
}

fn cj_of(instruction: u32) -> u32 {
    ((instruction >> 12) & 1) << 11
        | ((instruction >> 11) & 1) << 4
        | ((instruction >> 9) & 3) << 8
        | ((instruction >> 8) & 1) << 10
        | ((instruction >> 7) & 1) << 6
        | ((instruction >> 6) & 1) << 7
        | ((instruction >> 3) & 7) << 1
        | ((instruction >> 2) & 1) << 5
}

fn cb_of(instruction: u32) -> u32 {
    ((instruction >> 12) & 1) << 8
        | ((instruction >> 10) & 3) << 3
        | ((instruction >> 5) & 3) << 6
        | ((instruction >> 3) & 3) << 1
        | ((instruction >> 2) & 1) << 5
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Ram {
        bytes: Vec<u8>,
    }

    impl Ram {
        fn new(size: usize) -> Self {
            Ram {
                bytes: vec![0; size],
            }
        }

        fn load(&mut self, addr: usize, words: &[u32]) {
            for (index, word) in words.iter().enumerate() {
                let at = addr + index * 4;
                self.bytes[at..at + 4].copy_from_slice(&word.to_le_bytes());
            }
        }

        fn load16(&mut self, addr: usize, words: &[u16]) {
            for (index, word) in words.iter().enumerate() {
                let at = addr + index * 2;
                self.bytes[at..at + 2].copy_from_slice(&word.to_le_bytes());
            }
        }
    }

    impl Bus for Ram {
        fn read8(&mut self, addr: u32) -> Result<u32, Fault> {
            self.bytes
                .get(addr as usize)
                .map(|byte| u32::from(*byte))
                .ok_or(Fault::Bus { addr, write: false })
        }

        fn read16(&mut self, addr: u32) -> Result<u32, Fault> {
            let a = self.read8(addr)?;
            let b = self.read8(addr.wrapping_add(1))?;
            Ok(a | (b << 8))
        }

        fn read32(&mut self, addr: u32) -> Result<u32, Fault> {
            let a = self.read16(addr)?;
            let b = self.read16(addr.wrapping_add(2))?;
            Ok(a | (b << 16))
        }

        fn write8(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
            match self.bytes.get_mut(addr as usize) {
                Some(slot) => {
                    *slot = value as u8;
                    Ok(())
                }
                None => Err(Fault::Bus { addr, write: true }),
            }
        }

        fn write16(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
            self.write8(addr, value & 0xff)?;
            self.write8(addr.wrapping_add(1), value >> 8)
        }

        fn write32(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
            self.write16(addr, value & 0xffff)?;
            self.write16(addr.wrapping_add(2), value >> 16)
        }
    }

    fn run(core: &mut Core, bus: &mut Ram, steps: usize) {
        for _ in 0..steps {
            core.step(bus).unwrap();
        }
    }

    fn addi(rd: u32, rs1: u32, imm: i32) -> u32 {
        ((imm as u32) << 20) | (rs1 << 15) | (rd << 7) | 0x13
    }

    fn add(rd: u32, rs1: u32, rs2: u32) -> u32 {
        (rs2 << 20) | (rs1 << 15) | (rd << 7) | 0x33
    }

    fn sub(rd: u32, rs1: u32, rs2: u32) -> u32 {
        (0x20 << 25) | (rs2 << 20) | (rs1 << 15) | (rd << 7) | 0x33
    }

    fn muldiv(funct3: u32) -> u32 {
        (1 << 25) | (12 << 20) | (11 << 15) | (funct3 << 12) | (10 << 7) | 0x33
    }

    fn branch(rs1: u32, rs2: u32, funct3: u32, offset: u32) -> u32 {
        ((offset >> 12) & 1) << 31
            | ((offset >> 5) & 0x3f) << 25
            | (rs2 << 20)
            | (rs1 << 15)
            | (funct3 << 12)
            | ((offset >> 1) & 0xf) << 8
            | ((offset >> 11) & 1) << 7
            | 0x63
    }

    fn sw(rs2: u32, rs1: u32, immediate: u32) -> u32 {
        ((immediate >> 5) & 0x7f) << 25
            | (rs2 << 20)
            | (rs1 << 15)
            | (2 << 12)
            | (immediate & 0x1f) << 7
            | 0x23
    }

    fn lw(rd: u32, rs1: u32, immediate: u32) -> u32 {
        (immediate << 20) | (rs1 << 15) | (2 << 12) | (rd << 7) | 0x03
    }

    #[test]
    fn integer_arithmetic_and_loads_and_stores() {
        let mut bus = Ram::new(0x100);
        // addi a0, zero, 5; addi a1, zero, 7; add a2, a0, a1; sub t0, a2, a0;
        // sw a2, 0(sp); lw t1, 0(sp); beq t1, a2, +4; addi a3, zero, 1;
        // addi a3, zero, 2; jal zero, 0.
        bus.load(
            0,
            &[
                addi(10, 0, 5),
                addi(11, 0, 7),
                add(12, 10, 11),
                sub(5, 12, 10),
                sw(12, 2, 0),
                lw(6, 2, 0),
                branch(6, 12, 0, 8),
                addi(15, 0, 1),
                addi(15, 0, 2),
                0x0000_006f,
            ],
        );
        let mut core = Core::new();
        core.x[2] = 0x80;
        run(&mut core, &mut bus, 8);
        assert_eq!(core.x[10], 5);
        assert_eq!(core.x[11], 7);
        assert_eq!(core.x[12], 12);
        assert_eq!(core.x[5], 7);
        assert_eq!(core.x[6], 12);
        assert_eq!(bus.read32(0x80).unwrap(), 12);
        assert_eq!(core.x[15], 2, "the taken branch skipped the first addi");
        assert_eq!(core.pc, 0x24);
    }

    #[test]
    fn compressed_instructions_decode_the_way_llvm_assembles_them() {
        let mut bus = Ram::new(0x100);
        // c.li a0, 5; c.addi a0, 1; c.mv a1, a0; c.add a2, a1;
        // c.swsp a2, 4(sp); c.lwsp a3, 4(sp); c.j +2; c.nop
        bus.load16(0, &[0x4515, 0x0505, 0x85aa, 0x962e, 0xc232, 0x4692]);
        let mut core = Core::new();
        core.x[2] = 0x80;
        run(&mut core, &mut bus, 6);
        assert_eq!(core.x[10], 6);
        assert_eq!(core.x[11], 6);
        assert_eq!(core.x[12], 6);
        assert_eq!(core.x[13], 6);
        assert_eq!(bus.read32(0x84).unwrap(), 6);
        assert_eq!(core.pc, 0x0c);
    }

    #[test]
    fn compressed_branches_use_the_signed_cb_immediate() {
        let mut bus = Ram::new(0x100);
        // c.beqz a0,+2; nop; c.bnez a0,+2; nop; c.j +2; nop; c.beqz a0,-2
        let program = [
            0xc109u16, 0x0001, 0xe109, 0x0001, 0xa009, 0x0001, 0xdd7d, 0x0001,
        ];
        bus.load16(0x10, &program);

        let mut core = Core::new();
        core.pc = 0x10;
        core.x[10] = 0;
        run(&mut core, &mut bus, 7);
        assert_eq!(core.pc, 0x1a, "the backward c.beqz was taken");

        core.pc = 0x10;
        core.x[10] = 1;
        run(&mut core, &mut bus, 7);
        assert_eq!(core.pc, 0x1e, "the backward c.beqz fell through");
    }

    #[test]
    fn multiply_and_divide_follow_the_riscv_edge_cases() {
        let mut bus = Ram::new(0x100);
        // mul a0,a1,a2; div; rem; divu
        bus.load(0, &[muldiv(0), muldiv(4), muldiv(6), muldiv(5)]);
        let mut core = Core::new();
        core.x[11] = 0xffff_fffb; // -5
        core.x[12] = 3;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0xffff_fff1);
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], (-1i32) as u32, "-5 / 3 truncates toward zero");
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], (-2i32) as u32);
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0x5555_5553, "-5 /u 3");

        core.pc = 0;
        core.x[11] = 7;
        core.x[12] = 0;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0, "the mul at offset 0 ran first");
        core.pc = 4;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0xffff_ffff);
        core.pc = 8;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 7, "rem by zero returns the dividend");
        core.pc = 12;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0xffff_ffff);
    }

    #[test]
    fn atomics_reserve_and_commit() {
        let mut bus = Ram::new(0x100);
        let amo =
            |funct5: u32| (funct5 << 27) | (12 << 20) | (11 << 15) | (2 << 12) | (10 << 7) | 0x2f;
        // lr.w a0,(a1); sc.w a0,a2,(a1); sc.w a0,a2,(a1); amoswap.w a0,a2,(a1)
        bus.load(0, &[amo(0x02), amo(0x03), amo(0x03), amo(0x01)]);
        bus.write32(0x40, 0x1234).unwrap();
        let mut core = Core::new();
        core.x[11] = 0x40;
        core.x[12] = 0x99;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0x1234);
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0, "the reservation matched");
        assert_eq!(bus.read32(0x40).unwrap(), 0x99);
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 1, "the reservation was consumed");
        core.x[12] = 0xaa;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0x99);
        assert_eq!(bus.read32(0x40).unwrap(), 0xaa);
    }

    #[test]
    fn bit_manipulation_matches_the_verified_encodings() {
        let mut bus = Ram::new(0x100);
        // andn a0,a1,a2; clz a0,a1; max a0,a1,a2; rori a0,a1,5;
        // bset a0,a1,a2; sext.b a0,a1; rev8 a0,a1; zext.h a0,a1
        bus.load(
            0,
            &[
                0x40c5f533, 0x60059513, 0x0ac5e533, 0x6055d513, 0x28c59533, 0x60459513, 0x6985d513,
                0x0805c533,
            ],
        );
        let mut core = Core::new();
        core.x[11] = 0x00f0_0000;
        core.x[12] = 0x0ff0_0000;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0);
        core.pc = 4;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 8);
        core.pc = 8;
        core.x[11] = 3;
        core.x[12] = 9;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 9);
        core.pc = 12;
        core.x[11] = 0x8000_0021;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0x0c00_0001);
        core.pc = 16;
        core.x[11] = 1;
        core.x[12] = 4;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0x11);
        core.pc = 20;
        core.x[11] = 0x80;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0xffff_ff80);
        core.pc = 24;
        core.x[11] = 0x1122_3344;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0x4433_2211);
        core.pc = 28;
        core.x[11] = 0xffff_abcd;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.x[10], 0x0000_abcd);
    }

    #[test]
    fn csrs_traps_and_mret_round_trip() {
        let mut bus = Ram::new(0x100);
        // addi a0, zero, 7; csrrw t0, mscratch, a0; csrr t1, mscratch;
        // ecall; mret
        bus.load(
            0,
            &[
                addi(10, 0, 7),
                (0x340 << 20) | (10 << 15) | (1 << 12) | (5 << 7) | 0x73,
                (0x340 << 20) | (6 << 7) | (2 << 12) | 0x73,
                0x0000_0073,
                0x3020_0073,
            ],
        );
        let handler = 0x80;
        let mut core = Core::new();
        core.mtvec = handler;
        core.mstatus |= mstatus::MIE;
        run(&mut core, &mut bus, 3);
        assert_eq!(core.x[5], 0);
        assert_eq!(core.x[6], 7);
        run(&mut core, &mut bus, 1);
        assert_eq!(core.pc, handler);
        assert_eq!(core.mepc, 0x0c);
        assert_eq!(core.mcause, cause::ECALL_FROM_M);
        assert_eq!(core.mstatus & mstatus::MIE, 0);
        assert_ne!(core.mstatus & mstatus::MPIE, 0);
        core.pc = 0x10;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.pc, 0x0c);
        assert_ne!(core.mstatus & mstatus::MIE, 0);
    }

    #[test]
    fn external_interrupts_route_through_xh3irq_and_vector_to_the_handler() {
        let mut bus = Ram::new(0x100);
        // addi a0, zero, 1; wfi; addi a0, a0, 1; mret
        bus.load(
            0,
            &[addi(10, 0, 1), 0x1050_0073, addi(10, 10, 1), 0x3020_0073],
        );
        let mut core = Core::new();
        core.mtvec = 0x40 | 1; // vectored
        core.mstatus |= mstatus::MIE;
        core.mie = mie::MEIE;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.pc, 4, "the first instruction ran with the line low");
        // Enable IRQ 33 through window 2 (bits 32..47).
        core.irq_enable[1] |= 1 << (33 - 32);
        core.set_irq(33, true);
        assert_ne!(core.mip() & mip::MEIP, 0);
        run(&mut core, &mut bus, 1);
        assert_eq!(core.pc, 0x40 + 4 * cause::MACHINE_EXTERNAL);
        assert_eq!(core.mcause, cause::INTERRUPT | cause::MACHINE_EXTERNAL);
        assert_eq!(core.mepc, 4, "the interrupt was taken before the wfi");
        assert_ne!(core.meicontext & meicontext::MRETEIRQ, 0);
        assert_eq!(
            (core.meicontext & meicontext::IRQ_MASK) >> meicontext::IRQ_SHIFT,
            33
        );
        core.set_irq(33, false);
        core.pc = 0x0c;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.pc, 4);
        assert_eq!(core.meicontext & meicontext::MRETEIRQ, 0);
    }

    #[test]
    fn priority_prevents_a_lower_level_interrupt_from_preempting() {
        let mut core = Core::new();
        core.mie = mie::MEIE;
        core.irq_enable[0] = (1 << 4) | (1 << 9);
        core.irq_priority[4] = 3;
        core.irq_priority[9] = 7;
        core.set_irq(4, true);
        core.set_irq(9, true);
        assert_eq!(core.next_irq(core.preempt()), Some(9));
        core.meicontext = 4 << meicontext::PREEMPT_SHIFT;
        assert_eq!(core.next_irq(core.preempt()), Some(9));
        core.meicontext = 8 << meicontext::PREEMPT_SHIFT;
        assert_eq!(core.next_irq(core.preempt()), None);
    }

    #[test]
    fn the_interrupt_enable_array_is_windowed_by_the_write_data() {
        let mut core = Core::new();
        // csrrw a0, meiea, a1 with a1 = (0xa5a5 << 16) | 2 selects IRQs 32..47.
        let value = 0xa5a5_0002;
        core.csr_write(csr::MEIEA, value).unwrap();
        let read = core
            .csr_read(csr::MEIEA, Some(value))
            .expect("meiea exists");
        assert_eq!(read >> 16, 0xa5a5);
        assert_eq!(core.irq_enable[1], 0xa5a5);
    }

    #[test]
    fn a_misaligned_store_traps_without_writing() {
        let mut bus = Ram::new(0x100);
        // sw a0, 1(sp)
        bus.load(0, &[sw(10, 2, 1)]);
        let mut core = Core::new();
        core.x[10] = 0x1122_3344;
        core.x[2] = 0x80;
        core.mtvec = 0x60;
        run(&mut core, &mut bus, 1);
        assert_eq!(core.pc, 0x60);
        assert_eq!(core.mcause, cause::STORE_MISALIGNED);
        assert_eq!(core.mtval, 0x81);
        assert_eq!(bus.read32(0x80).unwrap(), 0);
    }

    #[test]
    fn the_disassembler_names_the_instructions_it_executes() {
        let mut bus = Ram::new(0x100);
        bus.load(
            0,
            &[
                addi(10, 0, 5),
                add(11, 10, 10),
                0x00a5_05b3,
                0x0000_0073,
                0x1050_0073,
            ],
        );
        let text = disassemble(&mut bus, 0, 4);
        assert!(text.contains("addi a0, zero, 5"), "{text}");
        assert!(text.contains("add a1, a0, a0"), "{text}");
        assert!(text.contains("ecall"), "{text}");
    }
}
