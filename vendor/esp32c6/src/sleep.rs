//! C6 deep sleep. Sources: ESP-IDF v5.5.4 components/soc/esp32c6/register/soc/
//! pmu.h, lp_timer.h, lp_io_reg.h and components/esp_hw_support/port/esp32c6/
//! sleep_modes.c. Entry is synchronous at PMU_SLP_WAKEUP_CNTL0.SLEEP_REQ; the
//! PMU state machine and analog sequencing are not simulated.
use crate::bus::SocBus;
use esp_periph::TimerGroup;

#[cfg(test)]
pub(crate) const PMU_BASE: u32 = 0x600b_0000;
#[cfg(test)]
pub(crate) const SLP_WAKEUP_CNTL0: u32 = 0x120;
/// Only LP GPIO0..7 have LP_IO pin registers at LP_IO_BASE + 0x28 + 4n.
pub(crate) const LP_IO_BLOCK: u32 = 0xb2;
pub(crate) const LP_IO_PIN0: u32 = 0x28;
/// LpSys sees the LP_TIMER at 0xc00; TAR0_HIGH bit31 enables the alarm.
pub(crate) const LP_TIMER_TAR0: u32 = 0xc00;
pub(crate) const LP_TIMER_TAR0_HIGH: u32 = 0xc04;
/// IDF pmu_bit_defs.h. The C6 has no EXT0 wake source.
pub(crate) const EXT1_WAKEUP_EN: u32 = 1 << 1;
pub(crate) const GPIO_WAKEUP_EN: u32 = 1 << 2;
pub(crate) const LP_TIMER_WAKEUP_EN: u32 = 1 << 4;

impl SocBus {
    fn wakeup_ena(&self) -> u32 {
        self.periph.pmu.wakeup_ena
    }

    fn lp_io(&self, off: u32) -> u32 {
        self.periph
            .misc
            .generic
            .get(&LP_IO_BLOCK)
            .map(|r| r.read(off))
            .unwrap_or(0)
    }

    /// The LP timer alarm armed by `esp_sleep_enable_timer_wakeup`, if it is
    /// also a wake source.
    pub(crate) fn sleep_ticks_left(&self) -> Option<u64> {
        if self.wakeup_ena() & LP_TIMER_WAKEUP_EN == 0 || !self.deep_sleep {
            return None;
        }
        let low = self.periph.lpsys.ram.read(LP_TIMER_TAR0);
        let high = self.periph.lpsys.ram.read(LP_TIMER_TAR0_HIGH);
        if high & (1 << 31) == 0 {
            return None;
        }
        let target = u64::from(high & 0xffff) << 32 | u64::from(low);
        Some(target.saturating_sub(self.periph.lpsys.slow_ticks))
    }

    #[inline(never)]
    pub(crate) fn enter_deep_sleep(&mut self) {
        if self.deep_sleep {
            return;
        }
        // The HP domain loses its clocks: timers, PWM and the radios stop.
        self.periph.timg = std::array::from_fn(|_| TimerGroup::new());
        self.periph.ledc.clock_enabled = false;
        self.deep_sleep = true;
        self.irq_dirty = true;
        self.timer_wake();
        self.gpio_wake();
    }

    pub(crate) fn timer_wake(&mut self) {
        if self.sleep_ticks_left() == Some(0) {
            self.wake(LP_TIMER_WAKEUP_EN);
        }
    }

    /// EXT1 and GPIO both watch the LP_IO pins: WAKEUP_ENABLE bit 10 and
    /// INT_TYPE bits 9:7 (4 = low, 5 = high level). On the C6 there is no
    /// ext0 pad-select register; EXT0 is not modelled.
    pub(crate) fn gpio_wake(&mut self) {
        if !self.deep_sleep {
            return;
        }
        let ena = self.wakeup_ena();
        let ext1 = ena & EXT1_WAKEUP_EN != 0;
        if !ext1 && ena & GPIO_WAKEUP_EN == 0 {
            return;
        }
        for pin in 0..8 {
            let reg = self.lp_io(LP_IO_PIN0 + 4 * pin);
            if reg & (1 << 10) == 0 {
                continue;
            }
            let high = self.periph.gpio.input & (1 << pin) != 0;
            let int_type = (reg >> 7) & 7;
            if (int_type == 4 && !high) || (int_type == 5 && high) {
                self.wake(if ext1 { EXT1_WAKEUP_EN } else { GPIO_WAKEUP_EN });
                return;
            }
        }
    }

    fn wake(&mut self, cause: u32) {
        self.periph.pmu.wake_cause = cause;
        self.periph.lpsys.reset_cause = 5; // DEEPSLEEP_RESET
        self.periph.lpsys.sw_reset = true;
        self.woke_from_deep_sleep = true;
        self.deep_sleep = false;
        self.irq_dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emu_core::Bus as _;
    use esp_soc::SocBus as _;

    fn request_sleep(b: &mut SocBus) {
        b.write32(PMU_BASE + SLP_WAKEUP_CNTL0, 1 << 31).unwrap();
    }

    #[test]
    fn the_lp_timer_wakes_at_its_alarm() {
        let mut b = SocBus::new(4 << 20, [0; 6]);
        b.write32(PMU_BASE + 0x128, LP_TIMER_WAKEUP_EN).unwrap();
        b.write32(0x600b_0c00, 100).unwrap();
        b.write32(0x600b_0c04, 1 << 31).unwrap();
        request_sleep(&mut b);
        assert!(b.deep_sleep);
        b.periph.lpsys.slow_ticks = 99;
        b.tick(1);
        assert!(!b.periph.lpsys.sw_reset, "not before the alarm");
        b.periph.lpsys.slow_ticks = 100;
        b.tick(1);
        assert!(b.periph.lpsys.sw_reset);
        assert_eq!(b.periph.lpsys.reset_cause, 5);
        assert_eq!(b.periph.pmu.wake_cause, LP_TIMER_WAKEUP_EN);
        assert!(b.woke_from_deep_sleep);
    }

    #[test]
    fn the_timer_wakes_nothing_unless_enabled_as_a_source() {
        let mut b = SocBus::new(4 << 20, [0; 6]);
        b.write32(0x600b_0c00, 100).unwrap();
        b.write32(0x600b_0c04, 1 << 31).unwrap();
        request_sleep(&mut b);
        b.periph.lpsys.slow_ticks = 500;
        b.periph.lpsys.sw_reset = false;
        b.tick(1);
        assert!(!b.periph.lpsys.sw_reset);
    }

    #[test]
    fn an_lp_gpio_at_the_wake_level_wakes_as_gpio() {
        let mut b = SocBus::new(4 << 20, [0; 6]);
        b.write32(PMU_BASE + 0x128, GPIO_WAKEUP_EN).unwrap();
        // LP GPIO2: wake enable, level low.
        b.write32(0x600b_2028 + 4 * 2, (1 << 10) | (4 << 7))
            .unwrap();
        b.gpio_set_input(2, true);
        request_sleep(&mut b);
        assert!(!b.periph.lpsys.sw_reset, "pad 2 is high, level is low");
        b.tick(1);
        assert!(!b.periph.lpsys.sw_reset);
        b.gpio_set_input(2, false);
        assert!(b.periph.lpsys.sw_reset);
        assert_eq!(b.periph.pmu.wake_cause, GPIO_WAKEUP_EN);
    }

    #[test]
    fn an_lp_gpio_wakes_as_ext1_when_that_source_is_enabled() {
        let mut b = SocBus::new(4 << 20, [0; 6]);
        b.write32(PMU_BASE + 0x128, EXT1_WAKEUP_EN).unwrap();
        b.write32(0x600b_2028 + 4 * 3, (1 << 10) | (5 << 7))
            .unwrap();
        b.gpio_set_input(3, true);
        request_sleep(&mut b);
        assert!(b.periph.lpsys.sw_reset, "the level was already high");
        assert_eq!(b.periph.pmu.wake_cause, EXT1_WAKEUP_EN);
    }
}
