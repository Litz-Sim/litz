//! The RP2350 clock tree.
//!
//! It is the RP2040's shape with one more branch: ten clocks, each a
//! `CTRL`/`DIV`/`SELECTED` triple at a 0x0c stride, with `clk_ref` and
//! `clk_sys` behind glitchless muxes that keep reporting the old source for
//! [`SETTLE_CYCLES`] system clocks. The RP2350 adds `clk_hstx` between
//! `clk_peri` and `clk_usb`, drops the RTC clock (the RTC lives in POWMAN
//! now), and runs at 150 MHz once its bootrom has brought the system PLL up.
//!
//! The model starts from the state the bootrom leaves behind — XOSC feeding
//! the system PLL at 150 MHz, `clk_peri` and `clk_hstx` on `clk_sys`, the USB
//! and ADC clocks on the 48 MHz USB PLL — because the machine runs stage 2
//! directly and never executes the ROM's clock bring-up.

use litz_rp::peripherals::RegisterFile;

/// Register offsets from the CLOCKS base.
pub mod reg {
    pub const GPOUT0_CTRL: u32 = 0x00;
    pub const GPOUT1_CTRL: u32 = 0x0c;
    pub const GPOUT2_CTRL: u32 = 0x18;
    pub const GPOUT3_CTRL: u32 = 0x24;
    pub const REF_CTRL: u32 = 0x30;
    pub const REF_DIV: u32 = 0x34;
    pub const REF_SELECTED: u32 = 0x38;
    pub const SYS_CTRL: u32 = 0x3c;
    pub const SYS_DIV: u32 = 0x40;
    pub const SYS_SELECTED: u32 = 0x44;
    pub const PERI_CTRL: u32 = 0x48;
    pub const PERI_DIV: u32 = 0x4c;
    pub const PERI_SELECTED: u32 = 0x50;
    pub const HSTX_CTRL: u32 = 0x54;
    pub const HSTX_DIV: u32 = 0x58;
    pub const HSTX_SELECTED: u32 = 0x5c;
    pub const USB_CTRL: u32 = 0x60;
    pub const USB_DIV: u32 = 0x64;
    pub const USB_SELECTED: u32 = 0x68;
    pub const ADC_CTRL: u32 = 0x6c;
    pub const ADC_DIV: u32 = 0x70;
    pub const ADC_SELECTED: u32 = 0x74;
    pub const DFTCLK_XOSC_CTRL: u32 = 0x78;
    pub const DFTCLK_ROSC_CTRL: u32 = 0x7c;
    pub const DFTCLK_LPOSC_CTRL: u32 = 0x80;
    pub const SYS_RESUS_CTRL: u32 = 0x84;
    pub const SYS_RESUS_STATUS: u32 = 0x88;
    /// The `FC0` frequency counters, at a 0x0c stride from 0x8c.
    pub const FC0_REF_KHZ: u32 = 0x8c;
    /// `WAKE_EN0`, then the rest of the enable pairs and the interrupt block.
    pub const WAKE_EN0: u32 = 0xac;
    pub const INTR: u32 = 0xc4;
}

/// Clock indices, in register order.
pub mod index {
    pub const GPOUT0: usize = 0;
    pub const REF: usize = 4;
    pub const SYS: usize = 5;
    pub const PERI: usize = 6;
    pub const HSTX: usize = 7;
    pub const USB: usize = 8;
    pub const ADC: usize = 9;
}

/// `CTRL` bits.
pub mod ctrl {
    pub const SRC_MASK: u32 = 0x3;
    pub const AUXSRC_SHIFT: u32 = 5;
    pub const AUXSRC_MASK: u32 = 0xf << AUXSRC_SHIFT;
    pub const ENABLE: u32 = 1 << 11;
}

/// The system clock the bootrom leaves behind.
pub const SYS_HZ: u64 = 150_000_000;
/// The USB PLL, which also clocks the ADC by default.
pub const PLL_USB_HZ: u64 = 48_000_000;
/// The crystal.
pub const XOSC_HZ: u64 = 12_000_000;
/// The ring oscillator's nominal rate.
pub const ROSC_HZ: u64 = 6_500_000;
/// System clocks the glitchless mux takes to move.
pub const SETTLE_CYCLES: u32 = 3;

#[derive(Clone, Copy, Debug)]
struct Clock {
    ctrl: u32,
    div: u32,
    active_src: u32,
    settle: u32,
}

impl Clock {
    fn new(ctrl: u32, active_src: u32) -> Self {
        Clock {
            ctrl,
            div: 1 << 8,
            active_src,
            settle: 0,
        }
    }
}

#[derive(Debug)]
pub struct Clocks {
    clocks: [Clock; 10],
    regs: RegisterFile,
}

impl Default for Clocks {
    fn default() -> Self {
        Self::new()
    }
}

impl Clocks {
    pub fn new() -> Self {
        let enable = ctrl::ENABLE;
        Clocks {
            clocks: [
                // The four general-purpose outputs start stopped.
                Clock::new(0, 0),
                Clock::new(0, 0),
                Clock::new(0, 0),
                Clock::new(0, 0),
                // clk_ref from the crystal, settled.
                Clock::new(enable | 1, 1),
                // clk_sys from the auxiliary mux on PLL_SYS (aux source 0).
                Clock::new(enable | 1, 1),
                // clk_peri from clk_sys (aux source 0).
                Clock::new(enable, 0),
                // clk_hstx from clk_sys.
                Clock::new(enable, 0),
                // clk_usb from the USB PLL (aux source 0).
                Clock::new(enable, 0),
                // clk_adc from the USB PLL (aux source 0).
                Clock::new(enable, 0),
            ],
            regs: RegisterFile::new(0x100 / 4),
        }
    }

    fn split(off: u32) -> Option<(usize, u32)> {
        if off >= 0x78 || off & 3 != 0 {
            return None;
        }
        let index = (off / 0x0c) as usize;
        let field = (off % 0x0c) / 4;
        (index < 10 && field < 3).then_some((index, field))
    }

    fn selected(&self, index: usize) -> u32 {
        match index {
            index::REF => 1 << (self.clocks[index].active_src & ctrl::SRC_MASK),
            index::SYS => 1 << (self.clocks[index].active_src & 1),
            _ => 1,
        }
    }

    fn glitchless(index: usize) -> bool {
        matches!(index, index::REF | index::SYS)
    }

    fn source_mask(index: usize) -> u32 {
        if index == index::SYS {
            1
        } else {
            ctrl::SRC_MASK
        }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        if let Some((index, field)) = Self::split(off) {
            return match field {
                0 => self.clocks[index].ctrl,
                1 => self.clocks[index].div,
                _ => self.selected(index),
            };
        }
        // The frequency counter's status word reports a finished measurement
        // and a zero result, which is what a disabled counter returns.
        if off == reg::SYS_RESUS_STATUS {
            return 0;
        }
        self.regs.read(off)
    }

    pub fn write(&mut self, off: u32, value: u32) {
        if let Some((index, field)) = Self::split(off) {
            match field {
                0 => {
                    let source = value & Self::source_mask(index);
                    let clock = &mut self.clocks[index];
                    clock.ctrl = value;
                    if Self::glitchless(index) {
                        if source == clock.active_src {
                            clock.settle = 0;
                        } else if clock.settle == 0 {
                            clock.settle = SETTLE_CYCLES;
                        }
                    }
                }
                1 => self.clocks[index].div = value,
                _ => {}
            }
            return;
        }
        self.regs.write(off, value);
    }

    pub fn tick(&mut self, cycles: u64) {
        for index in 0..self.clocks.len() {
            let settle = self.clocks[index].settle;
            if settle == 0 {
                continue;
            }
            let elapsed = u32::try_from(cycles.min(u64::from(settle))).unwrap_or(settle);
            self.clocks[index].settle = settle - elapsed;
            if self.clocks[index].settle == 0 {
                let mask = Self::source_mask(index);
                self.clocks[index].active_src = self.clocks[index].ctrl & mask;
            }
        }
    }

    /// One clock's rate after its 24.8 divider, or zero when it is stopped.
    fn divided(&self, index: usize, source_hz: u64) -> u32 {
        let clock = &self.clocks[index];
        if clock.ctrl & ctrl::ENABLE == 0 {
            return 0;
        }
        let integer = u64::from(clock.div >> 8);
        let fraction = u64::from(clock.div & 0xff);
        if integer == 0 {
            return 0;
        }
        let denominator = integer * 256 + fraction;
        ((source_hz * 256 + denominator / 2) / denominator) as u32
    }

    fn aux(&self, index: usize) -> u32 {
        (self.clocks[index].ctrl & ctrl::AUXSRC_MASK) >> ctrl::AUXSRC_SHIFT
    }

    /// `clk_ref`: the crystal or the ring oscillator, through the glitchless
    /// mux, then the divider. Auxiliary sources are the USB PLL and the two
    /// external clock inputs this model does not have.
    pub fn clk_ref_hz(&self) -> u32 {
        let clock = &self.clocks[index::REF];
        if clock.ctrl & ctrl::ENABLE == 0 {
            return 0;
        }
        let source = if clock.active_src & 1 == 1 {
            XOSC_HZ
        } else {
            ROSC_HZ
        };
        self.divided(index::REF, source)
    }

    fn sys_source(&self) -> Option<u64> {
        let clock = &self.clocks[index::SYS];
        if clock.active_src & 1 == 0 {
            return Some(u64::from(self.clk_ref_hz()));
        }
        Some(match self.aux(index::SYS) {
            0 => SYS_HZ,
            1 => PLL_USB_HZ,
            2 => ROSC_HZ,
            3 => XOSC_HZ,
            _ => return None,
        })
    }

    /// The core and timer clock.
    pub fn clk_sys_hz(&self) -> u32 {
        match self.sys_source() {
            Some(source) => self.divided(index::SYS, source),
            None => 0,
        }
    }

    fn peri_source(&self) -> Option<u64> {
        Some(match self.aux(index::PERI) {
            0 => u64::from(self.clk_sys_hz()),
            1 => SYS_HZ,
            2 => PLL_USB_HZ,
            3 => ROSC_HZ,
            4 => XOSC_HZ,
            _ => return None,
        })
    }

    /// The UART, SPI and I2C clock.
    pub fn clk_peri_hz(&self) -> u32 {
        match self.peri_source() {
            Some(source) => self.divided(index::PERI, source),
            None => 0,
        }
    }

    /// The HSTX serializer clock.
    pub fn clk_hstx_hz(&self) -> u32 {
        let source = match self.aux(index::HSTX) {
            0 => u64::from(self.clk_sys_hz()),
            1 => SYS_HZ,
            2 => PLL_USB_HZ,
            3 => ROSC_HZ,
            4 => XOSC_HZ,
            _ => return 0,
        };
        self.divided(index::HSTX, source)
    }

    /// The USB controller clock.
    pub fn clk_usb_hz(&self) -> u32 {
        let source = match self.aux(index::USB) {
            0 => PLL_USB_HZ,
            1 => SYS_HZ,
            2 => ROSC_HZ,
            3 => XOSC_HZ,
            _ => return 0,
        };
        self.divided(index::USB, source)
    }

    /// The ADC clock.
    pub fn clk_adc_hz(&self) -> u32 {
        let source = match self.aux(index::ADC) {
            0 => PLL_USB_HZ,
            1 => SYS_HZ,
            2 => ROSC_HZ,
            3 => XOSC_HZ,
            _ => return 0,
        };
        self.divided(index::ADC, source)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bootrom_leaves_a_150_mhz_system_clock() {
        let clocks = Clocks::new();
        assert_eq!(clocks.clk_sys_hz(), 150_000_000);
        assert_eq!(clocks.clk_ref_hz(), 12_000_000);
        assert_eq!(clocks.clk_peri_hz(), 150_000_000);
        assert_eq!(clocks.clk_usb_hz(), 48_000_000);
        assert_eq!(clocks.clk_adc_hz(), 48_000_000);
    }

    #[test]
    fn a_system_divider_halves_the_core_clock() {
        let mut clocks = Clocks::new();
        clocks.write(reg::SYS_DIV, 2 << 8);
        assert_eq!(clocks.clk_sys_hz(), 75_000_000);
        clocks.write(reg::SYS_DIV, 0);
        assert_eq!(clocks.clk_sys_hz(), 0, "a stopped divider stops the clock");
    }

    #[test]
    fn the_system_mux_polls_selected_until_it_settles() {
        let mut clocks = Clocks::new();
        clocks.write(reg::SYS_CTRL, ctrl::ENABLE);
        assert_eq!(clocks.read(reg::SYS_SELECTED), 2);
        clocks.tick(u64::from(SETTLE_CYCLES) - 1);
        assert_eq!(clocks.read(reg::SYS_SELECTED), 2, "not yet");
        clocks.tick(1);
        assert_eq!(clocks.read(reg::SYS_SELECTED), 1);
        // Back to the reference clock, which runs at 12 MHz.
        assert_eq!(clocks.clk_sys_hz(), 12_000_000);
    }

    #[test]
    fn the_peripheral_clock_can_follow_the_usb_pll() {
        let mut clocks = Clocks::new();
        clocks.write(reg::PERI_CTRL, ctrl::ENABLE | (2 << ctrl::AUXSRC_SHIFT));
        clocks.write(reg::PERI_DIV, 1 << 8);
        assert_eq!(clocks.clk_peri_hz(), 48_000_000);
    }

    #[test]
    fn the_hstx_and_adc_dividers_apply() {
        let mut clocks = Clocks::new();
        clocks.write(reg::HSTX_DIV, (1 << 8) | 0x80);
        assert_eq!(clocks.clk_hstx_hz(), 100_000_000);
        clocks.write(reg::ADC_DIV, 2 << 8);
        assert_eq!(clocks.clk_adc_hz(), 24_000_000);
    }

    #[test]
    fn a_stopped_clock_reports_zero() {
        let mut clocks = Clocks::new();
        clocks.write(reg::ADC_CTRL, 0);
        assert_eq!(clocks.clk_adc_hz(), 0);
        clocks.write(reg::PERI_CTRL, 0);
        assert_eq!(clocks.clk_peri_hz(), 0);
    }
}
