//! RCC and PWR: the clock tree and the power control registers.
//!
//! The CH32V003 starts on the 24 MHz HSI and reaches its 48 MHz maximum
//! through the PLL. The model derives the core, APB1 and APB2 rates from
//! `CFGR0` so the timers and USART divide the clock the firmware actually
//! selected; the CPU itself is always stepped at the 48 MHz the [`Chip`]
//! contract advertises, so simulated time is the same whatever the tree says.
//!
//! # Oscillator startup
//!
//! A ready flag does not follow its enable bit in the same store. The datasheet
//! gives the stabilisation times the model uses: HSI 10 µs, LSI 80 µs and HSE
//! 2 ms (`tSU(HSI)`, `tSU(LSI)`, `tSU(HSE)`). The PLL has no published lock
//! figure, so the model takes a typical 100 µs. `SWS` reports the source
//! actually driving the system clock: a switch requested with `SW` takes
//! effect only when the target is ready, and until then `SWS` and the derived
//! bus rates stay on the previous source.
//!
//! The clock-gate registers are storage: the model does not stop a peripheral
//! whose gate is closed, so hand-written firmware need not enable a peripheral
//! it uses.
//!
//! [`Chip`]: litz_board::Chip

use super::RegisterFile;

pub mod reg {
    pub const CTLR: u32 = 0x00;
    pub const CFGR0: u32 = 0x04;
    pub const INTR: u32 = 0x08;
    pub const APB2PRSTR: u32 = 0x0c;
    pub const APB1PRSTR: u32 = 0x10;
    pub const AHBPCENR: u32 = 0x14;
    pub const APB2PCENR: u32 = 0x18;
    pub const APB1PCENR: u32 = 0x1c;
    pub const BDCTLR: u32 = 0x20;
    pub const RSTSCKR: u32 = 0x24;
}

pub mod ctlr {
    pub const HSION: u32 = 1 << 0;
    pub const HSIRDY: u32 = 1 << 1;
    pub const HSEON: u32 = 1 << 16;
    pub const HSERDY: u32 = 1 << 17;
    pub const PLLON: u32 = 1 << 24;
    pub const PLLRDY: u32 = 1 << 25;
}

/// `RSTSCKR` bits: the low-speed oscillator lives here.
pub mod rstsckr {
    pub const LSION: u32 = 1 << 0;
    pub const LSIRDY: u32 = 1 << 1;
}

pub mod cfgr0 {
    pub const SW_MASK: u32 = 0b11;
    pub const SWS_SHIFT: u32 = 2;
    pub const SWS_MASK: u32 = 0b11 << SWS_SHIFT;
    pub const HPRE_SHIFT: u32 = 4;
    pub const PPRE1_SHIFT: u32 = 8;
    pub const PPRE2_SHIFT: u32 = 11;
    pub const PLLMUL_SHIFT: u32 = 18;
    pub const PLLMUL_MASK: u32 = 0xf;
}

/// The HSI frequency the part resets to.
pub const HSI_HZ: u64 = 24_000_000;

/// HSI stabilisation, `tSU(HSI)` = 10 µs at the model's 48 MHz nominal clock.
pub const HSI_STARTUP_CYCLES: u64 = 480;
/// LSI stabilisation, `tSU(LSI)` = 80 µs.
pub const LSI_STARTUP_CYCLES: u64 = 3_840;
/// HSE stabilisation, `tSU(HSE)` = 2 ms for a 24 MHz crystal.
pub const HSE_STARTUP_CYCLES: u64 = 96_000;
/// A typical PLL lock time; the reference manual gives no figure.
pub const PLL_LOCK_CYCLES: u64 = 4_800;

#[derive(Debug)]
pub struct Rcc {
    regs: RegisterFile,
    hsi_ready: bool,
    /// Cycles left before the oscillator stabilises, zero when settled.
    hsi_startup: u64,
    hse_ready: bool,
    hse_startup: u64,
    pll_ready: bool,
    pll_startup: u64,
    lsi_ready: bool,
    lsi_startup: u64,
    /// The source actually driving SYSCLK.
    sws: u32,
}

impl Default for Rcc {
    fn default() -> Self {
        Self::new()
    }
}

impl Rcc {
    pub fn new() -> Self {
        let mut regs = RegisterFile::new(0x100 / 4);
        // The reset value has the HSI running and already stable; firmware
        // boots from it, so there is no startup wait after reset.
        regs.write(reg::CTLR, ctlr::HSION | 0x80);
        Rcc {
            regs,
            hsi_ready: true,
            hsi_startup: 0,
            hse_ready: false,
            hse_startup: 0,
            pll_ready: false,
            pll_startup: 0,
            lsi_ready: false,
            lsi_startup: 0,
            sws: 0,
        }
    }

    fn config(&self) -> u32 {
        self.regs.read(reg::CFGR0)
    }

    fn source_ready(&self, source: u32) -> bool {
        match source {
            0 => self.hsi_ready,
            1 => self.hse_ready,
            2 => self.pll_ready,
            _ => false,
        }
    }

    /// Adopt a requested clock source once it is ready.
    fn update_sws(&mut self) {
        let requested = self.config() & cfgr0::SW_MASK;
        if self.source_ready(requested) {
            self.sws = requested;
        }
    }

    /// Advance the oscillator startup timers.
    pub fn tick(&mut self, cycles: u64) {
        if cycles == 0 {
            return;
        }
        let elapsed = cycles;
        Self::count_down(&mut self.hsi_startup, &mut self.hsi_ready, elapsed);
        Self::count_down(&mut self.hse_startup, &mut self.hse_ready, elapsed);
        Self::count_down(&mut self.pll_startup, &mut self.pll_ready, elapsed);
        Self::count_down(&mut self.lsi_startup, &mut self.lsi_ready, elapsed);
        self.update_sws();
    }

    fn count_down(startup: &mut u64, ready: &mut bool, cycles: u64) {
        if *startup == 0 {
            return;
        }
        if *startup <= cycles {
            *startup = 0;
            *ready = true;
        } else {
            *startup -= cycles;
        }
    }

    /// Cycles until the next oscillator becomes ready, for the idle-time skip.
    pub fn cycles_to_next_ready(&self) -> Option<u64> {
        [
            self.hsi_startup,
            self.hse_startup,
            self.pll_startup,
            self.lsi_startup,
        ]
        .into_iter()
        .filter(|pending| *pending != 0)
        .min()
    }

    /// The four-bit `HPRE` field, in the STM32F0 encoding where 0–7 means
    /// "divide by 1" and 8–15 divide by `2^(field - 7)`.
    fn divide(field: u32) -> u64 {
        if field < 8 { 1 } else { 1u64 << (field - 7) }
    }

    /// The three-bit `PPRE1`/`PPRE2` fields: `0xx` is undivided, then
    /// `100`=/2, `101`=/4, `110`=/8 and `111`=/16.
    fn divide_apb(field: u32) -> u64 {
        match field {
            0..=3 => 1,
            4 => 2,
            5 => 4,
            6 => 8,
            _ => 16,
        }
    }

    /// The system clock in hertz. This is the source `SWS` reports, not the
    /// one `SW` requests, so a switch that is still waiting for its oscillator
    /// keeps the old rate.
    pub fn sysclk_hz(&self) -> u64 {
        let source = self.sws;
        match source {
            // HSE is not fitted on the bare part; a firmware that selects it
            // still gets a clock, but at the crystal the model knows.
            1 => 24_000_000,
            2 => {
                let field = (self.config() >> cfgr0::PLLMUL_SHIFT) & cfgr0::PLLMUL_MASK;
                // PLLMUL is the multiplier minus two: 0 -> x2, 2 -> x4.
                let multiplier = u64::from(field) + 2;
                (HSI_HZ * multiplier).min(48_000_000)
            }
            _ => HSI_HZ,
        }
    }

    pub fn hclk_hz(&self) -> u64 {
        self.sysclk_hz() / Self::divide((self.config() >> cfgr0::HPRE_SHIFT) & 0xf)
    }

    pub fn apb1_hz(&self) -> u64 {
        self.sysclk_hz() / Self::divide_apb((self.config() >> cfgr0::PPRE1_SHIFT) & 0x7)
    }

    pub fn apb2_hz(&self) -> u64 {
        self.sysclk_hz() / Self::divide_apb((self.config() >> cfgr0::PPRE2_SHIFT) & 0x7)
    }

    /// A timer on APB1 or APB2 runs at the bus clock, doubled when the bus is
    /// divided, which is the STM32 rule.
    pub fn timer_hz(&self, apb_hz: u64) -> u64 {
        if apb_hz == self.sysclk_hz() {
            apb_hz
        } else {
            apb_hz * 2
        }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            reg::CTLR => {
                let value = self.regs.read(reg::CTLR);
                value
                    | if self.hsi_ready { ctlr::HSIRDY } else { 0 }
                    | if self.hse_ready { ctlr::HSERDY } else { 0 }
                    | if self.pll_ready { ctlr::PLLRDY } else { 0 }
            }
            reg::CFGR0 => {
                let config = self.config();
                // SWS reports the source actually driving SYSCLK.
                (config & !cfgr0::SWS_MASK) | (self.sws << cfgr0::SWS_SHIFT)
            }
            reg::RSTSCKR => self.regs.read(off) | if self.lsi_ready { rstsckr::LSIRDY } else { 0 },
            reg::INTR => 0,
            off => self.regs.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        match off {
            reg::CTLR => {
                let old = self.regs.read(reg::CTLR);
                self.regs.write(reg::CTLR, value);
                let enabled = |bit: u32| old & bit == 0 && value & bit != 0;
                let disabled = |bit: u32| value & bit == 0;
                if enabled(ctlr::HSION) {
                    self.hsi_ready = false;
                    self.hsi_startup = HSI_STARTUP_CYCLES;
                } else if disabled(ctlr::HSION) {
                    self.hsi_ready = false;
                    self.hsi_startup = 0;
                }
                if enabled(ctlr::HSEON) {
                    self.hse_ready = false;
                    self.hse_startup = HSE_STARTUP_CYCLES;
                } else if disabled(ctlr::HSEON) {
                    self.hse_ready = false;
                    self.hse_startup = 0;
                }
                if enabled(ctlr::PLLON) {
                    self.pll_ready = false;
                    self.pll_startup = PLL_LOCK_CYCLES;
                } else if disabled(ctlr::PLLON) {
                    self.pll_ready = false;
                    self.pll_startup = 0;
                }
                self.update_sws();
            }
            reg::CFGR0 => {
                // SWS is read-only; a store only changes SW and the dividers.
                self.regs.write(reg::CFGR0, value & !cfgr0::SWS_MASK);
                self.update_sws();
            }
            reg::RSTSCKR => {
                let old = self.regs.read(reg::RSTSCKR);
                self.regs.write(reg::RSTSCKR, value & (rstsckr::LSION));
                if old & rstsckr::LSION == 0 && value & rstsckr::LSION != 0 {
                    self.lsi_ready = false;
                    self.lsi_startup = LSI_STARTUP_CYCLES;
                } else if value & rstsckr::LSION == 0 {
                    self.lsi_ready = false;
                    self.lsi_startup = 0;
                }
            }
            reg::INTR => {}
            off => self.regs.write(off, value),
        }
    }
}

/// PWR: the power control register. `CSR1.PVDO` is set (the supply is above
/// the programmable threshold) and everything else is storage.
#[derive(Debug)]
pub struct Pwr {
    regs: RegisterFile,
}

impl Default for Pwr {
    fn default() -> Self {
        Self::new()
    }
}

impl Pwr {
    pub fn new() -> Self {
        Pwr {
            regs: RegisterFile::new(0x100 / 4),
        }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            0x04 => self.regs.read(off) | (1 << 1),
            off => self.regs.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        self.regs.write(off, value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_reset_clock_is_the_24_mhz_hsi() {
        let rcc = Rcc::new();
        assert_eq!(rcc.sysclk_hz(), 24_000_000);
        assert_eq!(rcc.apb2_hz(), 24_000_000);
    }

    #[test]
    fn the_pll_doubles_the_hsi_to_the_48_mhz_maximum() {
        let mut rcc = Rcc::new();
        rcc.write(reg::CTLR, ctlr::HSION | ctlr::PLLON);
        // SW = PLL, PLLMUL field = 0 (x2). The switch waits for the PLL.
        rcc.write(reg::CFGR0, 2);
        assert_eq!(rcc.sysclk_hz(), 24_000_000, "PLL is not locked yet");
        rcc.tick(PLL_LOCK_CYCLES);
        assert_eq!(rcc.sysclk_hz(), 48_000_000);
        assert_eq!(
            rcc.read(reg::CFGR0) & cfgr0::SWS_MASK,
            2 << cfgr0::SWS_SHIFT
        );
    }

    #[test]
    fn ready_flags_follow_enable_with_the_startup_time() {
        let mut rcc = Rcc::new();
        assert_ne!(rcc.read(reg::CTLR) & ctlr::HSIRDY, 0, "reset HSI ready");
        assert_eq!(rcc.read(reg::CTLR) & ctlr::PLLRDY, 0);

        // A PLL enable goes 0 -> 1, then locks after the startup time.
        rcc.write(reg::CTLR, ctlr::HSION | ctlr::PLLON);
        assert_eq!(rcc.read(reg::CTLR) & ctlr::PLLRDY, 0);
        rcc.tick(PLL_LOCK_CYCLES - 1);
        assert_eq!(rcc.read(reg::CTLR) & ctlr::PLLRDY, 0);
        rcc.tick(1);
        assert_ne!(rcc.read(reg::CTLR) & ctlr::PLLRDY, 0);

        // Turning the HSI off and on again costs its startup time.
        rcc.write(reg::CTLR, 0);
        assert_eq!(rcc.read(reg::CTLR) & ctlr::HSIRDY, 0);
        rcc.write(reg::CTLR, ctlr::HSION);
        assert_eq!(rcc.read(reg::CTLR) & ctlr::HSIRDY, 0);
        rcc.tick(HSI_STARTUP_CYCLES);
        assert_ne!(rcc.read(reg::CTLR) & ctlr::HSIRDY, 0);

        // LSI lives in RSTSCKR.
        rcc.write(reg::RSTSCKR, rstsckr::LSION);
        assert_eq!(rcc.read(reg::RSTSCKR) & rstsckr::LSIRDY, 0);
        rcc.tick(LSI_STARTUP_CYCLES);
        assert_ne!(rcc.read(reg::RSTSCKR) & rstsckr::LSIRDY, 0);
    }

    #[test]
    fn a_divided_apb_doubles_the_timer_clock() {
        let mut rcc = Rcc::new();
        rcc.write(reg::CFGR0, 4 << cfgr0::PPRE2_SHIFT);
        assert_eq!(rcc.apb2_hz(), 12_000_000);
        assert_eq!(rcc.timer_hz(rcc.apb2_hz()), 24_000_000);
    }
}
