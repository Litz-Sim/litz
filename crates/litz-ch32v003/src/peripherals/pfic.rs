//! The PFIC: the QingKe programmable fast interrupt controller.
//!
//! The CH32V003 numbers its peripheral lines 16 through 38, exactly as
//! `ch32v00x.h` does: 16 is the window watchdog and 38 is TIM2. Sources below
//! 16 are the RISC-V core exceptions and never appear here — SysTick is
//! exception 12 and the machine delivers it through the core, not through this
//! block.
//!
//! The status and control registers are eight words wide in hardware
//! (`ISR[8]`, `IPR[8]`, `IENR[8]`, …), one bit per source. `ISR` (0x000) and
//! `IPR` (0x020) are the read-only views, `ISR` reporting enable and `IPR`
//! reporting pending; the aliases `IENR` (0x100), `IRER` (0x180), `IPSR`
//! (0x200) and `IPRR` (0x280) set or clear those bits, which is what WCH's
//! `NVIC_EnableIRQ` and friends write. `IPRIOR` is one byte per source at
//! 0x400 + n, with the pre-emption priority in bit 7 and the subpriority in bit
//! 6. `ITHRESDR` holds the threshold in the same two bits.
//!
//! # Nested delivery
//!
//! A handler runs with `mstatus.MIE` clear, so nesting only happens when it
//! sets `MIE` itself. When it does, [`Pfic::best_pending`] refuses a source
//! whose priority is not strictly better than the one executing; priority 0 is
//! the most urgent. The threshold register (`ITHRESDR`) masks everything at or
//! below the level written, with zero meaning "mask nothing", the same
//! convention as ARM's base priority.

use super::RegisterFile;

/// Interrupt source numbers, as the WCH header defines them.
pub mod irq {
    pub const WWDG: u16 = 16;
    pub const PVD: u16 = 17;
    pub const FLASH: u16 = 18;
    pub const RCC: u16 = 19;
    pub const EXTI7_0: u16 = 20;
    pub const AWU: u16 = 21;
    pub const DMA1_CHANNEL1: u16 = 22;
    pub const DMA1_CHANNEL2: u16 = 23;
    pub const DMA1_CHANNEL3: u16 = 24;
    pub const DMA1_CHANNEL4: u16 = 25;
    pub const DMA1_CHANNEL5: u16 = 26;
    pub const DMA1_CHANNEL6: u16 = 27;
    pub const DMA1_CHANNEL7: u16 = 28;
    pub const ADC1: u16 = 29;
    pub const I2C1_EV: u16 = 30;
    pub const I2C1_ER: u16 = 31;
    pub const USART1: u16 = 32;
    pub const SPI1: u16 = 33;
    pub const TIM1_BRK: u16 = 34;
    pub const TIM1_UP: u16 = 35;
    pub const TIM1_TRG_COM: u16 = 36;
    pub const TIM1_CC: u16 = 37;
    pub const TIM2: u16 = 38;

    /// The first and last peripheral source.
    pub const FIRST: u16 = WWDG;
    pub const LAST: u16 = TIM2;
}

/// Register offsets from the PFIC base.
pub mod reg {
    pub const ISR: u32 = 0x000;
    pub const IPR: u32 = 0x020;
    pub const ITHRESDR: u32 = 0x040;
    pub const IENR: u32 = 0x100;
    pub const IRER: u32 = 0x180;
    pub const IPSR: u32 = 0x200;
    pub const IPRR: u32 = 0x280;
    /// Interrupt-active view: set while a source's handler is running.
    pub const IACTR: u32 = 0x300;
    pub const IPRIOR: u32 = 0x400;

    /// Bytes in one of the bit-register arrays.
    pub const WORDS: u32 = 0x20;
}

/// Words needed to hold the model's sources.
const SOURCE_WORDS: usize = 2;
/// `IPRIOR` is a byte per source, so it covers 256 lines.
const PRIORITY_BYTES: usize = 256;

#[derive(Debug)]
pub struct Pfic {
    regs: RegisterFile,
    /// Pending flag per source, one bit per source across the words.
    pending: [u32; SOURCE_WORDS],
    /// Enabled bit per source.
    enabled: [u32; SOURCE_WORDS],
    /// In-service bit per source, the hardware's active-interrupt view.
    active: [u32; SOURCE_WORDS],
    /// The priority byte per source, pre-emption in bit 7 and subpriority in
    /// bit 6, as `NVIC_SetPriority` writes it.
    priority: [u8; PRIORITY_BYTES],
    threshold: u8,
}

impl Default for Pfic {
    fn default() -> Self {
        Self::new()
    }
}

impl Pfic {
    pub fn new() -> Self {
        Pfic {
            regs: RegisterFile::new(0x500 / 4),
            pending: [0; SOURCE_WORDS],
            enabled: [0; SOURCE_WORDS],
            active: [0; SOURCE_WORDS],
            priority: [0; PRIORITY_BYTES],
            threshold: 0,
        }
    }

    /// The word and bit a source lives in.
    fn place(source: u16) -> (usize, u32) {
        (usize::from(source) / 32, 1u32 << (u32::from(source) % 32))
    }

    /// The two-bit priority of a source, `0` being the most urgent.
    fn level(&self, source: u16) -> u8 {
        self.priority[usize::from(source)] >> 6
    }

    /// A peripheral's interrupt line changed.
    pub fn set_line(&mut self, source: u16, high: bool) {
        if !high {
            return;
        }
        let (word, bit) = Self::place(source);
        if let Some(pending) = self.pending.get_mut(word) {
            *pending |= bit;
        }
    }

    /// The pending flag for one source, for a test or a debug surface.
    pub fn pending(&self, source: u16) -> bool {
        let (word, bit) = Self::place(source);
        self.pending
            .get(word)
            .is_some_and(|pending| pending & bit != 0)
    }

    pub fn enabled(&self, source: u16) -> bool {
        let (word, bit) = Self::place(source);
        self.enabled
            .get(word)
            .is_some_and(|enabled| enabled & bit != 0)
    }

    /// The highest-priority source that is ready to run.
    ///
    /// `current` is the priority of the handler running now, or
    /// [`crate::cpu::Core::NO_PRIORITY`] in thread mode.
    pub fn best_pending(&self, current: u8) -> Option<(u16, u8)> {
        let mut best: Option<(u16, u8)> = None;
        for source in irq::FIRST..=irq::LAST {
            if !self.pending(source) || !self.enabled(source) {
                continue;
            }
            let priority = self.level(source);
            if self.threshold != 0 && priority >= self.threshold {
                continue;
            }
            if priority >= current {
                continue;
            }
            if best.is_none_or(|(_, best_priority)| priority < best_priority) {
                best = Some((source, priority));
            }
        }
        best
    }

    /// Acknowledge a delivered source: its pending flag clears, and the
    /// peripheral raises it again while its condition lasts.
    pub fn acknowledge(&mut self, source: u16) {
        let (word, bit) = Self::place(source);
        if let Some(pending) = self.pending.get_mut(word) {
            *pending &= !bit;
        }
    }

    /// Mark a source in service, which its `IACTR` bit reports.
    pub fn activate(&mut self, source: u16) {
        let (word, bit) = Self::place(source);
        if let Some(active) = self.active.get_mut(word) {
            *active |= bit;
        }
    }

    /// Retire a source when its handler returns through `mret`.
    pub fn deactivate(&mut self, source: u16) {
        let (word, bit) = Self::place(source);
        if let Some(active) = self.active.get_mut(word) {
            *active &= !bit;
        }
    }

    /// Whether any line is latched, enabled or not. `wfi` wakes on this.
    pub fn any_pending(&self) -> bool {
        self.pending.iter().any(|word| *word != 0)
    }

    /// The word of a bit-register array an offset names, if it is in range.
    fn array_word(base: u32, off: u32) -> Option<usize> {
        (base..base + reg::WORDS)
            .contains(&off)
            .then(|| ((off - base) / 4) as usize)
    }

    /// Pack four `IPRIOR` bytes starting at `off`.
    fn priority_word(&self, off: u32) -> u32 {
        let base = (off - reg::IPRIOR) as usize;
        let mut word = 0;
        for lane in 0..4 {
            if let Some(value) = self.priority.get(base + lane) {
                word |= u32::from(*value) << (lane * 8);
            }
        }
        word
    }

    pub fn read(&mut self, off: u32) -> u32 {
        if let Some(word) = Self::array_word(reg::ISR, off) {
            return self.enabled.get(word).copied().unwrap_or(0);
        }
        if let Some(word) = Self::array_word(reg::IPR, off) {
            return self.pending.get(word).copied().unwrap_or(0);
        }
        if let Some(word) = Self::array_word(reg::IENR, off) {
            return self.enabled.get(word).copied().unwrap_or(0);
        }
        if let Some(word) = Self::array_word(reg::IRER, off) {
            return self.enabled.get(word).copied().unwrap_or(0);
        }
        if let Some(word) = Self::array_word(reg::IPSR, off) {
            return self.pending.get(word).copied().unwrap_or(0);
        }
        if let Some(word) = Self::array_word(reg::IPRR, off) {
            return self.pending.get(word).copied().unwrap_or(0);
        }
        if let Some(word) = Self::array_word(reg::IACTR, off) {
            return self.active.get(word).copied().unwrap_or(0);
        }
        if (reg::IPRIOR..reg::IPRIOR + PRIORITY_BYTES as u32).contains(&off) {
            return self.priority_word(off);
        }
        match off {
            reg::ITHRESDR => u32::from(self.threshold) << 6,
            off => self.regs.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        // The status views are read-only; the write aliases below change them.
        if Self::array_word(reg::ISR, off).is_some()
            || Self::array_word(reg::IPR, off).is_some()
            || Self::array_word(reg::IACTR, off).is_some()
        {
            return;
        }
        if let Some(word) = Self::array_word(reg::IENR, off) {
            if let Some(enabled) = self.enabled.get_mut(word) {
                *enabled |= value;
            }
            return;
        }
        if let Some(word) = Self::array_word(reg::IRER, off) {
            if let Some(enabled) = self.enabled.get_mut(word) {
                *enabled &= !value;
            }
            return;
        }
        if let Some(word) = Self::array_word(reg::IPSR, off) {
            if let Some(pending) = self.pending.get_mut(word) {
                *pending |= value;
            }
            return;
        }
        if let Some(word) = Self::array_word(reg::IPRR, off) {
            if let Some(pending) = self.pending.get_mut(word) {
                *pending &= !value;
            }
            return;
        }
        if (reg::IPRIOR..reg::IPRIOR + PRIORITY_BYTES as u32).contains(&off) {
            let base = (off - reg::IPRIOR) as usize;
            for lane in 0..4 {
                if let Some(slot) = self.priority.get_mut(base + lane) {
                    *slot = ((value >> (lane * 8)) & 0xff) as u8 & 0xc0;
                }
            }
            return;
        }
        match off {
            reg::ITHRESDR => self.threshold = ((value >> 6) & 3) as u8,
            off => self.regs.write(off, value),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_status_registers_are_one_bit_per_source() {
        let mut pfic = Pfic::new();
        // USART1 is source 32: the second word of every bit array.
        pfic.write(reg::IENR + 4, 1);
        assert!(pfic.enabled(irq::USART1));
        assert_ne!(pfic.read(reg::ISR + 4) & 1, 0, "ISR is enable");

        pfic.set_line(irq::USART1, true);
        assert_eq!(pfic.read(reg::IPSR + 4) & 1, 1);
        assert_ne!(pfic.read(reg::IPR + 4) & 1, 0, "IPR is pending");

        // The status views are read-only: a store does not clear the flag.
        pfic.write(reg::IPR + 4, 0);
        assert!(pfic.pending(irq::USART1));
        pfic.write(reg::IPRR + 4, 1);
        assert!(!pfic.pending(irq::USART1));
    }

    #[test]
    fn a_source_below_the_wch_range_is_not_a_pfic_line() {
        // The first sixteen vector numbers belong to the core, so the block
        // must not hand them out as peripheral interrupts.
        let mut pfic = Pfic::new();
        pfic.write(reg::IENR, 0xffff_ffff);
        pfic.set_line(4, true);
        assert_eq!(pfic.best_pending(4), None);
    }

    #[test]
    fn the_threshold_lives_in_the_top_two_bits() {
        let mut pfic = Pfic::new();
        pfic.write(reg::ITHRESDR, 2 << 6);
        assert_eq!(pfic.read(reg::ITHRESDR), 2 << 6);

        pfic.write(reg::IENR, 0xffff_ffff);
        pfic.write(reg::IENR + 4, 0xffff_ffff);
        pfic.write(reg::IPRIOR + u32::from(irq::TIM2), 2 << 6);
        pfic.set_line(irq::TIM2, true);
        assert_eq!(pfic.best_pending(4), None, "priority 2 meets the threshold");
        // A priority above the threshold (a lower number) is still serviced.
        pfic.write(reg::IPRIOR + u32::from(irq::TIM2), 0);
        pfic.write(reg::ITHRESDR, 1 << 6);
        assert_eq!(pfic.best_pending(4), Some((irq::TIM2, 0)));
    }

    #[test]
    fn the_active_register_tracks_in_service_sources() {
        let mut pfic = Pfic::new();
        // TIM2 is source 38, in the second word.
        pfic.activate(irq::TIM2);
        assert_eq!(pfic.read(reg::IACTR + 4) & (1 << 6), 1 << 6);
        // It is a read-only view: a store must not clear it.
        pfic.write(reg::IACTR + 4, 0);
        assert_eq!(pfic.read(reg::IACTR + 4) & (1 << 6), 1 << 6);
        pfic.deactivate(irq::TIM2);
        assert_eq!(pfic.read(reg::IACTR + 4) & (1 << 6), 0);
    }

    #[test]
    fn priority_orders_delivery() {
        let mut pfic = Pfic::new();
        pfic.write(reg::IENR, 0xffff_ffff);
        pfic.write(reg::IENR + 4, 0xffff_ffff);
        pfic.set_line(irq::TIM2, true);
        pfic.set_line(irq::USART1, true);
        // TIM2 = 38, USART1 = 32; give USART1 priority 0 and TIM2 priority 2.
        pfic.write(reg::IPRIOR + u32::from(irq::USART1), 0 << 6);
        pfic.write(reg::IPRIOR + u32::from(irq::TIM2), 2 << 6);
        assert_eq!(pfic.best_pending(4), Some((irq::USART1, 0)));

        pfic.acknowledge(irq::USART1);
        assert_eq!(pfic.best_pending(4), Some((irq::TIM2, 2)));
        // A handler at priority 2 does not pre-empt itself.
        assert_eq!(pfic.best_pending(2), None);
    }
}
