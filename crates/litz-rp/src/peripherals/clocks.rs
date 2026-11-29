//! The clock tree: the ring oscillator, XOSC, two PLLs and the
//! gating/divider registers each peripheral clock goes through.
//!
//! Every one of the ten clocks has the same three-register triple at a 0x0c
//! stride: `CTRL` (source select, auxiliary source and enable), `DIV` (24.8
//! fixed point) and `SELECTED` (a read-only handshake). A firmware changes a
//! clock by writing `CTRL`, spinning until `SELECTED` reports the source
//! running, and then programming `DIV`.
//!
//! `clk_ref` and `clk_sys` change source through a glitchless mux, and the
//! switch is not instant: `SELECTED` keeps naming the old source for
//! [`SETTLE_CYCLES`] system clocks after the write, which is why every driver
//! polls it instead of assuming the write landed. A write that names the
//! source already running costs nothing. The other eight clocks have no such
//! mux and follow their auxiliary select at once.
//!
//! The one number other blocks depend on is [`Clocks::clk_peri_hz`], the UART,
//! SPI and I2C clock: the `CLK_PERI` auxiliary mux divided by `CLK_PERI_DIV`.
//! [`Clocks::clk_sys_hz`] is fixed at 125 MHz, the Pico's stock system clock.

use super::RegisterFile;

/// Register offsets from the CLOCKS base. Each clock occupies three words at
/// a 0x0c stride (`CTRL`, `DIV`, `SELECTED`).
pub mod reg {
    pub const GPOUT0_CTRL: u32 = 0x00;
    pub const GPOUT1_CTRL: u32 = 0x0c;
    pub const GPOUT2_CTRL: u32 = 0x18;
    pub const GPOUT3_CTRL: u32 = 0x24;
    pub const REF_CTRL: u32 = 0x30;
    pub const SYS_CTRL: u32 = 0x3c;
    pub const PERI_CTRL: u32 = 0x48;
    pub const USB_CTRL: u32 = 0x54;
    pub const ADC_CTRL: u32 = 0x60;
    pub const RTC_CTRL: u32 = 0x6c;

    pub fn ctrl(index: usize) -> u32 {
        0x0c * index as u32
    }
    pub fn div(index: usize) -> u32 {
        ctrl(index) + 4
    }
    pub fn selected(index: usize) -> u32 {
        ctrl(index) + 8
    }
}

/// Clock indices, in register order.
pub mod index {
    pub const GPOUT0: usize = 0;
    pub const REF: usize = 4;
    pub const SYS: usize = 5;
    pub const PERI: usize = 6;
}

/// `CTRL` bits.
pub mod ctrl {
    /// Source select (`CTRL` 0..1).
    pub const SRC_MASK: u32 = 0x3;
    /// Auxiliary source select (`CTRL` 5..8).
    pub const AUXSRC_SHIFT: u32 = 5;
    pub const AUXSRC_MASK: u32 = 0xf << AUXSRC_SHIFT;
    /// Enable (`CTRL` 11).
    pub const ENABLE: u32 = 1 << 11;
}

/// The 125 MHz the model runs the system clock at.
pub const SYS_HZ: u64 = 125_000_000;
/// The 48 MHz USB PLL. The Pico SDK routes the peripheral clock through it by
/// default so a UART, SPI or I2C rate survives a change of system clock.
pub const PLL_USB_HZ: u64 = 48_000_000;
/// The 12 MHz crystal, the reference every PLL and `clk_ref` starts from.
pub const XOSC_HZ: u64 = 12_000_000;
/// The ring oscillator's nominal rate, used before the crystal is stable.
pub const ROSC_HZ: u64 = 6_500_000;
/// System clocks the glitchless mux takes to move to the source `CTRL` names.
/// The datasheet gives "a few cycles"; `SELECTED` reports the old source until
/// the countdown ends.
pub const SETTLE_CYCLES: u32 = 3;

#[derive(Clone, Copy, Debug)]
struct Clock {
    ctrl: u32,
    div: u32,
    /// The source the glitchless mux is actually running.
    active_src: u32,
    /// Cycles left before `CTRL`'s source takes over; zero when settled.
    settle: u32,
}

impl Default for Clock {
    fn default() -> Self {
        // A reset RP2040 runs every clock from the ring oscillator. `DIV` is
        // 1.0 (integer 1 in bits 15:8), and `ENABLE` is set so a firmware that
        // only touches the peripheral it needs still gets a clock.
        Clock {
            ctrl: ctrl::ENABLE,
            div: 1 << 8,
            active_src: 0,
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
        Clocks {
            clocks: [Clock::default(); 10],
            regs: RegisterFile::new(0x100 / 4),
        }
    }

    /// Split a register offset into `(clock, field)` where field is 0 for
    /// `CTRL`, 1 for `DIV` and 2 for `SELECTED`.
    fn split(off: u32) -> Option<(usize, u32)> {
        if off >= 0x78 || off & 3 != 0 {
            return None;
        }
        let index = (off / 0x0c) as usize;
        let field = (off % 0x0c) / 4;
        (index < 10 && field < 3).then_some((index, field))
    }

    /// The value `SELECTED` reports. Only `clk_ref` and `clk_sys` have a
    /// glitchless mux, and their `SELECTED` is one-hot over the source index;
    /// every source is stable here, so the switch completes on the write. The
    /// other eight clocks have no such mux and always report source 0, which
    /// is the bit the SDK polls after programming their auxiliary select.
    fn selected(&self, index: usize) -> u32 {
        match index {
            index::REF => 1 << (self.clocks[index].active_src & ctrl::SRC_MASK),
            index::SYS => 1 << (self.clocks[index].active_src & 1),
            _ => 1,
        }
    }

    /// Whether this clock changes source through a glitchless mux.
    fn glitchless(index: usize) -> bool {
        matches!(index, index::REF | index::SYS)
    }

    /// The `CTRL` bits that name the source this clock's mux switches between.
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
                            // A write that names the running source changes
                            // nothing on the mux.
                            clock.settle = 0;
                        } else if clock.settle == 0 {
                            clock.settle = SETTLE_CYCLES;
                        }
                    }
                }
                1 => self.clocks[index].div = value,
                // SELECTED is read-only.
                _ => {}
            }
            return;
        }
        self.regs.write(off, value);
    }

    /// Let `cycles` system clocks pass, moving each glitchless mux whose
    /// countdown has run out onto the source its `CTRL` names.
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

    /// 125 MHz, the clock the core and the timer run from.
    pub fn clk_sys_hz(&self) -> u32 {
        SYS_HZ as u32
    }

    /// The peripheral clock: the `CLK_PERI` auxiliary mux divided by
    /// `CLK_PERI_DIV`. A zero integer part means the clock is stopped, as on
    /// the hardware.
    ///
    /// The mux matters. The SDK's `set_sys_clock_pll` leaves `clk_peri` on
    /// the 48 MHz USB PLL, not on the 125 MHz system clock, so a divisor read
    /// against the system clock reports every UART 2.6 times too fast.
    pub fn clk_peri_hz(&self) -> u32 {
        let clock = &self.clocks[index::PERI];
        if clock.ctrl & ctrl::ENABLE == 0 {
            return 0;
        }
        let source = match (clock.ctrl & ctrl::AUXSRC_MASK) >> ctrl::AUXSRC_SHIFT {
            0 | 1 => SYS_HZ, // clk_sys, then the system PLL
            2 => PLL_USB_HZ, // the USB PLL
            3 => ROSC_HZ,
            4 => XOSC_HZ,
            // GPIN0/1 are external clocks this model does not have.
            _ => return 0,
        };
        let integer = u64::from(clock.div >> 8);
        let fraction = u64::from(clock.div & 0xff);
        if integer == 0 {
            return 0;
        }
        let denominator = integer * 256 + fraction;
        ((source * 256 + denominator / 2) / denominator) as u32
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reset_clock_tree_runs_at_125_mhz() {
        let clocks = Clocks::new();
        assert_eq!(clocks.clk_sys_hz(), 125_000_000);
        assert_eq!(clocks.clk_peri_hz(), 125_000_000);
    }

    #[test]
    fn system_divider_reads_back() {
        let mut clocks = Clocks::new();
        clocks.write(reg::SYS_CTRL, ctrl::ENABLE | 1);
        assert_eq!(clocks.read(reg::SYS_CTRL), ctrl::ENABLE | 1);
        clocks.write(reg::SYS_CTRL + 4, 2 << 8);
        assert_eq!(clocks.read(reg::SYS_CTRL + 4), 2 << 8);
        // The glitchless mux takes a few clocks: SELECTED still names the old
        // source until they pass, which is why drivers poll it.
        assert_eq!(clocks.read(reg::SYS_CTRL + 8), 1);
        clocks.tick(SETTLE_CYCLES as u64);
        // Selected is one-hot over the source index: SRC=1 selects the
        // auxiliary mux, so bit 1 is the one that reports it.
        assert_eq!(clocks.read(reg::SYS_CTRL + 8), 2);
        // With SRC back at the reference clock, bit 0 is the one set.
        clocks.write(reg::SYS_CTRL, ctrl::ENABLE);
        clocks.tick(SETTLE_CYCLES as u64);
        assert_eq!(clocks.read(reg::SYS_CTRL + 8), 1);
        // clk_peri has no glitchless mux and always reports 1.
        assert_eq!(clocks.read(reg::PERI_CTRL + 8), 1);
    }

    #[test]
    fn the_system_mux_reports_the_old_source_until_it_settles() {
        let mut clocks = Clocks::new();
        clocks.write(reg::SYS_CTRL, ctrl::ENABLE | 1);
        clocks.tick(u64::from(SETTLE_CYCLES) - 1);
        assert_eq!(
            clocks.read(reg::SYS_CTRL + 8),
            1,
            "one clock short of the switch"
        );
        clocks.tick(1);
        assert_eq!(clocks.read(reg::SYS_CTRL + 8), 2);
        // Naming the running source again does not restart the countdown.
        clocks.write(reg::SYS_CTRL, ctrl::ENABLE | 1);
        assert_eq!(clocks.read(reg::SYS_CTRL + 8), 2);
    }

    #[test]
    fn peripheral_divider() {
        let mut clocks = Clocks::new();
        clocks.write(reg::PERI_CTRL, ctrl::ENABLE);
        clocks.write(reg::PERI_CTRL + 4, 2 << 8);
        assert_eq!(clocks.clk_peri_hz(), 62_500_000);
        clocks.write(reg::PERI_CTRL, 0);
        assert_eq!(clocks.clk_peri_hz(), 0);
    }

    #[test]
    fn the_peripheral_clock_follows_the_usb_pll() {
        // What the Pico SDK programs after `set_sys_clock_pll`: auxiliary
        // source 2 is the 48 MHz USB PLL, at divisor 1.0.
        let mut clocks = Clocks::new();
        clocks.write(reg::PERI_CTRL, ctrl::ENABLE | (2 << ctrl::AUXSRC_SHIFT));
        clocks.write(reg::PERI_CTRL + 4, 1 << 8);
        assert_eq!(clocks.clk_peri_hz(), 48_000_000);
    }

    #[test]
    fn fractional_divider() {
        let mut clocks = Clocks::new();
        clocks.write(reg::PERI_CTRL, ctrl::ENABLE);
        // 1.5 = integer 1, fraction 0x80.
        clocks.write(reg::PERI_CTRL + 4, (1 << 8) | 0x80);
        assert_eq!(clocks.clk_peri_hz(), 83_333_333);
    }
}
