//! C3 deep sleep. Sources: ESP-IDF v5.5.4 components/soc/esp32c3/register/soc/
//! rtc_cntl_reg.h and components/esp_hw_support/port/esp32c3/rtc_sleep.c.
//! Entry is synchronous at STATE0.SLEEP_EN; analog sequencing and delays are not simulated.
use crate::bus::SocBus;
use crate::periph::CPU_HZ;
use esp_periph::rmt_compact::RmtCompact;
use esp_periph::{I2s, TimerGroup};

/// RTC_CNTL base and the registers `rtc_sleep_start` uses.
pub(crate) const RTC_BASE: u32 = 0x6000_8000;
pub(crate) const STATE0: u32 = 0x18;
pub(crate) const WAKEUP_STATE: u32 = 0x3c;
pub(crate) const WAKEUP_CAUSE: u32 = 0xf8;
pub(crate) const GPIO_WAKEUP: u32 = 0x110;
pub(crate) const DIG_PWC: u32 = 0x88;
/// WAKEUP_STATE.WAKEUP_ENA starts at bit 15; the option bits are the IDF
/// RTC_*_TRIG_EN values (esp_hw_support/port/esp32c3/include/soc/rtc.h).
pub(crate) const WAKEUP_ENA_SHIFT: u32 = 15;
pub(crate) const TIMER_TRIG_EN: u32 = 1 << 3; // RTC_TIMER_TRIG_EN
pub(crate) const GPIO_TRIG_EN: u32 = 1 << 2; // RTC_GPIO_TRIG_EN (light sleep only)
pub(crate) const WAKEUP_TIMER: u32 = 1 << 3; // cause bit RTC_TIMER_TRIG_EN

impl SocBus {
    pub(crate) fn sleep_enabled(&self) -> bool {
        self.periph.rtc.ram.read(STATE0) & (1 << 31) != 0
    }

    /// The RTC timer armed by `rtc_sleep_start`, if the timer is a wake source.
    pub(crate) fn sleep_ticks_left(&self) -> Option<u64> {
        let ena = self.periph.rtc.ram.read(WAKEUP_STATE) >> WAKEUP_ENA_SHIFT;
        if ena & TIMER_TRIG_EN == 0 || !self.sleep_enabled() {
            return None;
        }
        let target = u64::from(self.periph.rtc.ram.read(0x08) & 0xffff) << 32
            | u64::from(self.periph.rtc.ram.read(0x04));
        (target != 0).then(|| target.saturating_sub(self.periph.rtc.slow_ticks))
    }

    #[inline(never)]
    pub(crate) fn enter_deep_sleep(&mut self) {
        if self.deep_sleep {
            return;
        }
        // DIG_PWC.DG_WRAP_PD_EN: without it this is light sleep, which keeps the
        // CPU and its state instead of resetting the chip, and is not modelled.
        if self.periph.rtc.ram.read(DIG_PWC) & (1 << 31) == 0 {
            return;
        }
        // The digital domain loses its clocks: timers, PWM, RMT, I2S and the
        // radios stop. Their reset state is the deterministic post-wake state.
        self.periph.timg = std::array::from_fn(|_| TimerGroup::new());
        self.periph.ledc.clock_enabled = false;
        self.periph.rmt = Box::new(RmtCompact::new(CPU_HZ));
        self.periph.i2s0 = Box::new(I2s::new(CPU_HZ));
        self.deep_sleep = true;
        self.irq_dirty = true;
        self.timer_wake();
        self.gpio_wake();
    }

    /// Called on entry and from the tick while asleep.
    pub(crate) fn timer_wake(&mut self) {
        if self.deep_sleep && self.sleep_ticks_left() == Some(0) {
            self.wake(WAKEUP_TIMER);
        }
    }

    /// RTC GPIO0..5 wake the chip at the per-pin level configured in
    /// RTC_CNTL_GPIO_WAKEUP (pin0 enable at bit31, pin0 INT_TYPE at bits25:23,
    /// status at bits5:0). The C3 has no EXT0/EXT1; this is its deep-sleep pad
    /// source (`esp_deep_sleep_enable_gpio_wakeup`).
    pub(crate) fn gpio_wake(&mut self) {
        if !self.deep_sleep {
            return;
        }
        let ena = self.periph.rtc.ram.read(WAKEUP_STATE) >> WAKEUP_ENA_SHIFT;
        if ena & GPIO_TRIG_EN == 0 {
            return;
        }
        let conf = self.periph.rtc.ram.read(GPIO_WAKEUP);
        let enabled = (conf >> 26) & 0x3f;
        if enabled == 0 {
            return;
        }
        let mut status = 0;
        for pin in 0..6 {
            if enabled & (1 << pin) == 0 {
                continue;
            }
            // ESP-IDF gpio_int_type_t: 4 = low level, 5 = high level. Edge
            // types cannot wake deep sleep; only the level types are modelled.
            let level_high = self.periph.gpio.input & (1 << pin) != 0;
            let int_type = (conf >> (8 + 3 * pin)) & 7;
            if (int_type == 4 && !level_high) || (int_type == 5 && level_high) {
                status |= 1 << pin;
            }
        }
        if status != 0 {
            self.periph
                .rtc
                .ram
                .write(GPIO_WAKEUP, (conf & !0x3f) | status);
            self.wake(GPIO_TRIG_EN);
        }
    }

    fn wake(&mut self, cause: u32) {
        let rtc = &mut self.periph.rtc;
        rtc.ram.write(
            WAKEUP_CAUSE,
            (rtc.ram.read(WAKEUP_CAUSE) & !0x1ffff) | cause,
        );
        rtc.ram.write(STATE0, rtc.ram.read(STATE0) & !(1 << 31));
        rtc.reset_cause = 5; // DEEPSLEEP_RESET
        rtc.sw_reset = true;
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

    fn asleep_with_alarm_at(b: &mut SocBus, target: u64) {
        b.write32(RTC_BASE + 0x04, target as u32).unwrap();
        b.write32(RTC_BASE + 0x08, (target >> 32) as u32).unwrap();
        b.write32(RTC_BASE + WAKEUP_STATE, TIMER_TRIG_EN << WAKEUP_ENA_SHIFT)
            .unwrap();
        b.write32(RTC_BASE + DIG_PWC, 1 << 31).unwrap();
        b.write32(RTC_BASE + STATE0, 1 << 31).unwrap();
    }

    #[test]
    fn the_rtc_timer_wakes_deep_sleep_at_its_alarm() {
        let mut b = SocBus::new(4 << 20, [0; 6]);
        asleep_with_alarm_at(&mut b, 100);
        assert!(b.deep_sleep);
        b.periph.rtc.slow_ticks = 99;
        b.tick(1);
        assert!(!b.periph.rtc.sw_reset, "not before the alarm");
        b.periph.rtc.slow_ticks = 100;
        b.tick(1);
        assert!(b.periph.rtc.sw_reset);
        assert_eq!(b.periph.rtc.reset_cause, 5);
        assert_eq!(
            b.read32(RTC_BASE + WAKEUP_CAUSE).unwrap() & 0x1ffff,
            WAKEUP_TIMER
        );
        assert_eq!(b.read32(RTC_BASE + STATE0).unwrap() & (1 << 31), 0);
        assert!(b.woke_from_deep_sleep);
    }

    #[test]
    fn the_timer_wakes_nothing_unless_enabled_as_a_source() {
        let mut b = SocBus::new(4 << 20, [0; 6]);
        asleep_with_alarm_at(&mut b, 100);
        b.write32(RTC_BASE + WAKEUP_STATE, 0).unwrap();
        b.periph.rtc.slow_ticks = 500;
        b.periph.rtc.sw_reset = false;
        b.tick(1);
        assert!(!b.periph.rtc.sw_reset);
    }

    #[test]
    fn an_alarm_already_past_wakes_at_once() {
        let mut b = SocBus::new(4 << 20, [0; 6]);
        b.periph.rtc.slow_ticks = 500;
        asleep_with_alarm_at(&mut b, 100);
        assert!(b.periph.rtc.sw_reset);
    }

    #[test]
    fn a_gpio_at_the_wake_level_wakes_and_a_low_one_does_not() {
        let mut b = SocBus::new(4 << 20, [0; 6]);
        b.write32(RTC_BASE + WAKEUP_STATE, GPIO_TRIG_EN << WAKEUP_ENA_SHIFT)
            .unwrap();
        // GPIO3 wake enable (bit 29) and INT_TYPE low level (4) in bits 19:17.
        b.write32(RTC_BASE + GPIO_WAKEUP, (1 << 29) | (4 << 17))
            .unwrap();
        b.write32(RTC_BASE + DIG_PWC, 1 << 31).unwrap();
        b.write32(RTC_BASE + STATE0, 1 << 31).unwrap();
        b.gpio_set_input(3, true);
        b.gpio_wake();
        assert!(!b.periph.rtc.sw_reset);
        b.gpio_set_input(3, false);
        b.gpio_wake();
        assert!(b.periph.rtc.sw_reset);
        assert_eq!(
            b.read32(RTC_BASE + WAKEUP_CAUSE).unwrap() & 0x1ffff,
            GPIO_TRIG_EN
        );
    }
}
