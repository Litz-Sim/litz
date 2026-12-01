//! S31 deep sleep. ESP-IDF v6.1 fff9895c82d744c7237be8847347bdd1b07c6643:
//! soc/esp32s31/register/soc/pmu_reg.h and rtc_timer_reg.h,
//! esp_hw_support/port/esp32s31/private_include/pmu_bit_defs.h,
//! include/soc/reset_reasons.h (RESET_REASON_CORE_PMU_PWR_DOWN = 5).
//! Entry is synchronous at PMU_SLP_WAKEUP_CNTL0.SLEEP_REQ while
//! HP_SLEEP_DIG_POWER.PD_TOP_EN is set; analog sequencing is not simulated.
//! Wake sources modelled: the RTC timer alarm and EXT1 on the LP pads.
use crate::soc::SocBus;

/// SLP_WAKEUP_STATUS0.WAKEUP_CAUSE bits (pmu_bit_defs.h).
pub(crate) const EXT1_WAKEUP_EN: u32 = 1 << 12;
pub(crate) const RTC_TIMER_WAKEUP_EN: u32 = 1 << 13;

impl SocBus {
    /// PMU_SLP_WAKEUP_CNTL0.SLEEP_REQ armed a deep sleep: the HP domain loses its
    /// clocks and both cores wait until a wake source fires.
    #[inline(never)]
    pub(crate) fn enter_deep_sleep(&mut self) {
        if self.deep_sleep || !self.inner.power.policy.deep_sleep_selected() {
            return;
        }
        self.deep_sleep = true;
        self.irq_dirty = true;
        self.timer_wake();
        self.ext1_wake();
    }

    pub(crate) fn timer_wake(&mut self) {
        if self.deep_sleep
            && self.inner.power.policy.wakeup_ena() & RTC_TIMER_WAKEUP_EN != 0
            && self.inner.rtc_timer.alarm_due(0)
        {
            self.wake(RTC_TIMER_WAKEUP_EN);
        }
    }

    /// EXT1 selects LP pads in PMU_EXT_WAKEUP_SEL; PMU_EXT_WAKEUP_LV says which of
    /// them wake on a high level (a zero bit wakes on low).
    pub(crate) fn ext1_wake(&mut self) {
        if !self.deep_sleep || self.inner.power.policy.wakeup_ena() & EXT1_WAKEUP_EN == 0 {
            return;
        }
        let (sel, level) = self.inner.power.policy.ext1_selection();
        let input = self.inner.pads.board_levels(0);
        let mut status = 0u32;
        for pin in 0..21 {
            if sel & (1 << pin) == 0 {
                continue;
            }
            let high = input & (1 << pin) != 0;
            if high == (level & (1 << pin) != 0) {
                status |= 1 << pin;
            }
        }
        if status != 0 {
            self.inner.power.policy.set_ext1_status(status);
            self.wake(EXT1_WAKEUP_EN);
        }
    }

    /// A wake source fired: the reset is the deep-sleep core reset the ROM decodes as
    /// RESET_REASON_CORE_PMU_PWR_DOWN, and the boot code reads WAKEUP_CAUSE next.
    pub(crate) fn wake(&mut self, cause: u32) {
        self.inner.power.policy.set_wake_cause(cause);
        self.reset_cause = 5;
        self.sw_reset = true;
        self.woke_from_deep_sleep = true;
        self.deep_sleep = false;
        self.irq_dirty = true;
    }
}

#[cfg(test)]
mod tests {
    use crate::soc::SocBus;
    use emu_core::Bus as _;
    use esp_soc::SocBus as _;

    const PMU: u32 = 0x2070_4000;

    fn arm(b: &mut SocBus, sources: u32) {
        b.write32(PMU + 0x80, 1 << 31).unwrap(); // HP_SLEEP_DIG_POWER.PD_TOP_EN
        b.write32(PMU + 0x158, sources).unwrap(); // SLP_WAKEUP_CNTL2.WAKEUP_ENA
        b.write32(PMU + 0x150, 1 << 31).unwrap(); // SLP_WAKEUP_CNTL0.SLEEP_REQ
    }

    fn set_rtc_target(b: &mut SocBus, target: u64) {
        b.inner.rtc_timer.write(0, target as u32).unwrap();
        b.inner
            .rtc_timer
            .write(4, ((target >> 32) as u32) | 1 << 31)
            .unwrap();
    }

    #[test]
    fn the_rtc_timer_alarm_wakes_the_chip() {
        let mut b = SocBus::new(4 << 20, [0; 6]);
        set_rtc_target(&mut b, 100);
        arm(&mut b, crate::sleep::RTC_TIMER_WAKEUP_EN);
        assert!(b.deep_sleep);
        b.inner.rtc_timer.advance(99);
        b.tick(1);
        assert!(!b.sw_reset, "not before the alarm");
        b.inner.rtc_timer.advance(1);
        b.tick(1);
        assert!(b.sw_reset);
        assert!(b.woke_from_deep_sleep);
        assert_eq!(b.reset_cause, 5);
        assert_eq!(b.inner.power.policy.wake_cause(), 1 << 13);
    }

    #[test]
    fn ext1_wakes_on_a_selected_pad_level_and_latches_the_pin() {
        let mut b = SocBus::new(4 << 20, [0; 6]);
        b.write32(PMU + 0x1f4, 1 << 2).unwrap(); // EXT_WAKEUP_SEL: LP pad 2
        b.write32(PMU + 0x1f0, 1 << 2).unwrap(); // EXT_WAKEUP_LV: high level
        b.gpio_set_input(2, true);
        arm(&mut b, crate::sleep::EXT1_WAKEUP_EN);
        assert!(b.sw_reset, "the selected pad was already high");
        assert_eq!(b.inner.power.policy.wake_cause(), 1 << 12);
        assert_eq!(b.read32(PMU + 0x1f8).unwrap(), 1 << 2);
    }

    #[test]
    fn a_light_sleep_request_does_not_power_the_hp_domain_down() {
        let mut b = SocBus::new(4 << 20, [0; 6]);
        b.write32(PMU + 0x150, 1 << 31).unwrap();
        assert!(!b.deep_sleep);
    }
}
