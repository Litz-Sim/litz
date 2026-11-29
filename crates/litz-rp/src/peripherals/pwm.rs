//! The 8-slice PWM block with 16 channels and the wrap interrupt.
//!
//! Each slice has a counter that runs at the system clock divided by
//! `CSR.DIV` (an 8-bit integer) and `CHx_DIV` (12.4 fixed point). The counter
//! wraps at `TOP`, raising that slice's bit in `INTR`. Two output channels per
//! slice compare the counter against `CC.A`/`CC.B`; [`Pwm::level`] turns that
//! comparison into the level the machine publishes on a pin.
//!
//! Phase-correct mode is treated as the same up-counter: a firmware that
//! enables it still gets a level at the programmed duty, it just does not see
//! the symmetric count direction. The B channel's phase advance is applied by
//! offsetting its comparison, which is the observable part.

use super::RegisterFile;

/// Register offsets from the PWM base.
pub mod reg {
    /// Slice register stride.
    pub const SLICE_STRIDE: u32 = 0x14;
    pub const EN: u32 = 0xa0;
    pub const INTR: u32 = 0xa4;
    pub const INTE: u32 = 0xa8;
    pub const INTF: u32 = 0xac;
    pub const INTS: u32 = 0xb0;

    pub const CSR: u32 = 0x00;
    pub const DIV: u32 = 0x04;
    pub const CTR: u32 = 0x08;
    pub const CC: u32 = 0x0c;
    pub const TOP: u32 = 0x10;

    pub fn slice(offset: u32, index: usize) -> u32 {
        offset + SLICE_STRIDE * index as u32
    }
}

/// `CHx_CSR` bits.
pub mod csr {
    pub const EN: u32 = 1 << 0;
    pub const PH_CORRECT: u32 = 1 << 1;
    pub const A_INV: u32 = 1 << 2;
    pub const B_INV: u32 = 1 << 3;
    pub const DIV_SHIFT: u32 = 4;
    pub const DIV_MASK: u32 = 0xff << DIV_SHIFT;
    pub const B_PHASE_ADVANCE: u32 = 1 << 12;
}

pub const SLICES: usize = 8;
pub const CHANNELS: usize = 16;

/// The RP2350's second interrupt line's register block, relative to `INTR`.
pub mod reg2350 {
    pub const IRQ0_INTE: u32 = 0x08;
    pub const IRQ0_INTF: u32 = 0x0c;
    pub const IRQ0_INTS: u32 = 0x10;
    pub const IRQ1_INTE: u32 = 0x14;
    pub const IRQ1_INTF: u32 = 0x18;
    pub const IRQ1_INTS: u32 = 0x1c;
}

#[derive(Clone, Copy, Debug)]
struct Slice {
    csr: u32,
    div: u32,
    ctr: u32,
    cc: u32,
    top: u32,
    /// Fractional PWM clocks not yet spent, in sixteenths.
    phase: u64,
}

impl Default for Slice {
    fn default() -> Self {
        Slice {
            csr: 0,
            // 12.4 fixed point, 1.0.
            div: 1 << 4,
            ctr: 0,
            cc: 0,
            top: 0xffff,
            phase: 0,
        }
    }
}

#[derive(Debug)]
pub struct Pwm {
    slices: Vec<Slice>,
    intr: u32,
    /// One enable and force bank per interrupt line. The RP2040 has one line
    /// at the legacy offsets; the RP2350 has two.
    inte: [u32; 2],
    forced: [u32; 2],
    split_irq: bool,
    regs: RegisterFile,
}

impl Default for Pwm {
    fn default() -> Self {
        Self::new()
    }
}

impl Pwm {
    pub fn new() -> Self {
        Self::with_slices(SLICES)
    }

    /// A block with `slices` slices. The RP2040 has eight; the RP2350 twelve.
    pub fn with_slices(slices: usize) -> Self {
        Pwm {
            slices: vec![Slice::default(); slices],
            intr: 0,
            inte: [0; 2],
            forced: [0; 2],
            split_irq: false,
            regs: RegisterFile::new(0x200 / 4),
        }
    }

    /// The RP2350's block: twelve slices and two interrupt lines.
    pub fn rp2350() -> Self {
        let mut pwm = Self::with_slices(12);
        pwm.split_irq = true;
        pwm
    }

    /// The offset of `EN`, which follows the last slice.
    fn en(&self) -> u32 {
        reg::SLICE_STRIDE * self.slices.len() as u32
    }

    /// A mask with one bit per slice.
    fn slice_mask(&self) -> u32 {
        if self.slices.len() >= 32 {
            u32::MAX
        } else {
            (1 << self.slices.len()) - 1
        }
    }

    /// `EN` mirrors the per-slice enable bits.
    fn enabled_mask(&self) -> u32 {
        let mut mask = 0;
        for (index, slice) in self.slices.iter().enumerate() {
            if slice.csr & csr::EN != 0 {
                mask |= 1 << index;
            }
        }
        mask
    }

    fn split(&self, off: u32) -> Option<(usize, u32)> {
        if off >= self.en() {
            return None;
        }
        let index = (off / reg::SLICE_STRIDE) as usize;
        let field = off % reg::SLICE_STRIDE;
        (index < self.slices.len() && field <= reg::TOP).then_some((index, field))
    }

    pub fn read(&mut self, off: u32) -> u32 {
        if let Some((index, field)) = self.split(off) {
            let slice = &self.slices[index];
            return match field {
                reg::CSR => slice.csr,
                reg::DIV => slice.div,
                reg::CTR => slice.ctr,
                reg::CC => slice.cc,
                reg::TOP => slice.top,
                _ => 0,
            };
        }
        let en = self.en();
        if off == en {
            return self.enabled_mask();
        }
        if off == en + 4 {
            return self.intr;
        }
        if self.split_irq {
            match off {
                x if x == en + reg2350::IRQ0_INTE => return self.inte[0],
                x if x == en + reg2350::IRQ1_INTE => return self.inte[1],
                x if x == en + reg2350::IRQ0_INTF => return self.forced[0],
                x if x == en + reg2350::IRQ1_INTF => return self.forced[1],
                x if x == en + reg2350::IRQ0_INTS => {
                    return (self.intr | self.forced[0]) & self.inte[0];
                }
                x if x == en + reg2350::IRQ1_INTS => {
                    return (self.intr | self.forced[1]) & self.inte[1];
                }
                _ => {}
            }
            return self.regs.read(off);
        }
        match off {
            reg::INTE => self.inte[0],
            reg::INTF => self.forced[0],
            reg::INTS => (self.intr | self.forced[0]) & self.inte[0],
            off => self.regs.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        if let Some((index, field)) = self.split(off) {
            let slice = &mut self.slices[index];
            match field {
                reg::CSR => slice.csr = value,
                reg::DIV => slice.div = value & 0xffff,
                reg::CTR => slice.ctr = value & 0xffff,
                reg::CC => slice.cc = value,
                reg::TOP => slice.top = value & 0xffff,
                _ => {}
            }
            return;
        }
        let en = self.en();
        if off == en {
            // Writing EN is an alias for the per-slice CSR enable bits;
            // reading it reports the aggregate.
            for (index, slice) in self.slices.iter_mut().enumerate() {
                if value & (1 << index) != 0 {
                    slice.csr |= csr::EN;
                } else {
                    slice.csr &= !csr::EN;
                }
            }
            return;
        }
        if off == en + 4 {
            self.intr &= !value;
            return;
        }
        let mask = self.slice_mask();
        if self.split_irq {
            match off {
                x if x == en + reg2350::IRQ0_INTE => self.inte[0] = value & mask,
                x if x == en + reg2350::IRQ1_INTE => self.inte[1] = value & mask,
                x if x == en + reg2350::IRQ0_INTF => self.forced[0] = value & mask,
                x if x == en + reg2350::IRQ1_INTF => self.forced[1] = value & mask,
                x if x == en + reg2350::IRQ0_INTS || x == en + reg2350::IRQ1_INTS => {}
                _ => self.regs.write(off, value),
            }
            return;
        }
        match off {
            reg::INTE => self.inte[0] = value & mask,
            reg::INTF => self.forced[0] = value & mask,
            reg::INTS => {}
            off => self.regs.write(off, value),
        }
    }

    /// The effective divider in sixteenths: the CSR integer divider times the
    /// 12.4 `DIV` register.
    fn divisor16(csr: u32, div: u32) -> u64 {
        let csr_div = u64::from((csr & csr::DIV_MASK) >> csr::DIV_SHIFT);
        let csr_div = if csr_div == 0 { 1 } else { csr_div };
        let integer = u64::from(div >> 4);
        let fraction = u64::from(div & 0xf);
        let fractional = integer * 16 + fraction;
        let fractional = if fractional == 0 { 16 } else { fractional };
        (csr_div * fractional).max(1)
    }

    pub fn tick(&mut self, cycles: u64) {
        for index in 0..self.slices.len() {
            let slice = &mut self.slices[index];
            if slice.csr & csr::EN == 0 {
                continue;
            }
            let divisor = Self::divisor16(slice.csr, slice.div);
            slice.phase += cycles * 16;
            let increments = slice.phase / divisor;
            slice.phase %= divisor;
            if increments == 0 {
                continue;
            }
            let period = u64::from(slice.top) + 1;
            let moved = u64::from(slice.ctr) + increments;
            if moved / period > 0 {
                self.intr |= 1 << index;
            }
            slice.ctr = (moved % period) as u32;
        }
    }

    pub fn irq(&self) -> bool {
        self.irq_line(0)
    }

    /// Whether interrupt line `line` is asserted.
    pub fn irq_line(&self, line: usize) -> bool {
        let Some(enabled) = self.inte.get(line) else {
            return false;
        };
        (self.intr | self.forced[line]) & enabled != 0
    }

    /// The fraction of its period channel `channel` spends high, or `None`
    /// when the slice is stopped. The counter runs 0..=TOP, so a compare value
    /// of `TOP + 1` is all high and 0 is all low; an inverted channel swaps
    /// the two.
    pub fn duty(&self, channel: usize) -> Option<f64> {
        if channel >= self.slices.len() * 2 {
            return None;
        }
        let slice = &self.slices[channel / 2];
        if slice.csr & csr::EN == 0 {
            return None;
        }
        let is_b = channel % 2 == 1;
        let cc = if is_b {
            slice.cc >> 16
        } else {
            slice.cc & 0xffff
        };
        let invert = if is_b {
            slice.csr & csr::B_INV != 0
        } else {
            slice.csr & csr::A_INV != 0
        };
        let period = f64::from(slice.top) + 1.0;
        let high = (f64::from(cc) / period).clamp(0.0, 1.0);
        Some(if invert { 1.0 - high } else { high })
    }

    /// The level channel `channel` drives: channel 0 is slice 0's A output,
    /// channel 1 slice 0's B output, and so on. `None` when the slice is
    /// stopped, which lets the machine stop driving the pin.
    pub fn level(&self, channel: usize) -> Option<bool> {
        if channel >= self.slices.len() * 2 {
            return None;
        }
        let index = channel / 2;
        let slice = &self.slices[index];
        if slice.csr & csr::EN == 0 {
            return None;
        }
        let is_b = channel % 2 == 1;
        let mut position = slice.ctr;
        let mut cc = slice.cc & 0xffff;
        let mut invert = slice.csr & csr::A_INV != 0;
        if is_b {
            cc = slice.cc >> 16;
            invert = slice.csr & csr::B_INV != 0;
            if slice.csr & csr::B_PHASE_ADVANCE != 0 {
                // Inferred: the advance is the B channel seeing a counter that
                // is one step earlier.
                position = position.saturating_sub(1);
            }
        }
        let high = position < cc;
        Some(high != invert)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(slice: usize) -> u32 {
        reg::slice(reg::CSR, slice)
    }

    #[test]
    fn counter_wraps_at_top_and_raises_the_interrupt() {
        let mut pwm = Pwm::new();
        let base = run(0);
        pwm.write(base + reg::CSR, csr::EN);
        pwm.write(base + reg::TOP, 3);
        pwm.write(reg::EN, 1);
        pwm.write(reg::INTE, 1);
        pwm.tick(3);
        assert_eq!(pwm.read(base + reg::CTR), 3);
        assert!(!pwm.irq(), "no wrap yet: the period is TOP + 1");
        pwm.tick(1);
        assert_eq!(pwm.read(base + reg::CTR), 0);
        assert!(pwm.irq());
        assert_ne!(pwm.read(reg::INTS) & 1, 0);
        pwm.write(reg::INTR, 1);
        assert!(!pwm.irq());
    }

    #[test]
    fn compare_levels_drive_a_channel() {
        let mut pwm = Pwm::new();
        let base = run(0);
        pwm.write(base + reg::CSR, csr::EN);
        pwm.write(base + reg::TOP, 7);
        pwm.write(base + reg::CC, (5 << 16) | 2);
        pwm.write(reg::EN, 1);

        assert_eq!(pwm.level(0), Some(true), "counter 0 is below CC.A 2");
        assert_eq!(pwm.level(1), Some(true), "counter 0 is below CC.B 5");
        pwm.tick(2);
        assert_eq!(pwm.level(0), Some(false), "counter 2 is not below 2");
        assert_eq!(pwm.level(1), Some(true));
        pwm.tick(3);
        assert_eq!(pwm.level(1), Some(false));
        assert_eq!(pwm.level(2), None, "slice 1 is stopped");
        assert_eq!(pwm.level(16), None);
    }

    #[test]
    fn a_channel_reports_the_duty_its_compare_holds() {
        let mut pwm = Pwm::new();
        let base = run(0);
        pwm.write(base + reg::TOP, 99);
        pwm.write(base + reg::CC, (75 << 16) | 25);
        pwm.write(base + reg::CSR, csr::EN);
        assert_eq!(pwm.duty(0), Some(0.25));
        assert_eq!(pwm.duty(1), Some(0.75));
        assert_eq!(pwm.duty(2), None, "slice 1 is stopped");

        // An inverted channel spends the complement high.
        pwm.write(base + reg::CSR, csr::EN | csr::A_INV | csr::B_INV);
        assert_eq!(pwm.duty(0), Some(0.75));
        assert_eq!(pwm.duty(1), Some(0.25));
    }

    #[test]
    fn divider_slows_the_counter() {
        let mut pwm = Pwm::new();
        let base = run(1);
        pwm.write(base + reg::CSR, csr::EN | (2 << csr::DIV_SHIFT));
        pwm.write(reg::EN, 1 << 1);
        pwm.tick(8);
        assert_eq!(pwm.read(base + reg::CTR), 4);
    }
}
