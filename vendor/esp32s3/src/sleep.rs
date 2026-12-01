//! S3 deep sleep. Sources: ESP-IDF v5.5.4 components/soc/esp32s3/register/soc/
//! rtc_cntl_reg.h, rtc_io_reg.h and components/esp_hw_support/port/esp32s3/rtc_sleep.c.
//! Entry is synchronous at STATE0.SLEEP_EN; analog sequencing and delays are not simulated.
use crate::bus::SocBus;
use esp_periph::TimerGroup;

/// RTC_CNTL base and the registers `rtc_sleep_start` uses.
pub(crate) const RTC_BASE: u32 = 0x6000_8000;
pub(crate) const STATE0: u32 = 0x18;
pub(crate) const WAKEUP_STATE: u32 = 0x3c;
pub(crate) const WAKEUP_CAUSE: u32 = 0x130;
pub(crate) const EXT_WAKEUP_CONF: u32 = 0x64;
pub(crate) const EXT_WAKEUP1: u32 = 0xe0;
pub(crate) const EXT_WAKEUP1_STATUS: u32 = 0xe4;
pub(crate) const DIG_PWC: u32 = 0x90;
/// RTCIO EXT_WAKEUP0 register: the RTC pad index sits in bits 31:27.
pub(crate) const RTCIO_EXT_WAKEUP0: u32 = 0x4dc;
/// RTCIO GPIO pin 0: +0x28 in the RTCIO window at RTC_BASE + 0x400.
pub(crate) const RTCIO_GPIO_PIN0: u32 = 0x428;
/// WAKEUP_STATE.WAKEUP_ENA starts at bit 15; the option bits are the IDF
/// RTC_*_TRIG_EN values (esp_hw_support/port/esp32s3/include/soc/rtc.h).
pub(crate) const WAKEUP_ENA_SHIFT: u32 = 15;
pub(crate) const EXT0_TRIG_EN: u32 = 1 << 0;
pub(crate) const EXT1_TRIG_EN: u32 = 1 << 1;
pub(crate) const GPIO_TRIG_EN: u32 = 1 << 2;
pub(crate) const TIMER_TRIG_EN: u32 = 1 << 3;
pub(crate) const TOUCH_TRIG_EN: u32 = 1 << 8;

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
        // The digital domain loses its clocks: timers, PWM and the radios stop.
        // Their reset state is the deterministic post-wake state.
        self.periph.timg = std::array::from_fn(|_| TimerGroup::new());
        self.periph.ledc.clock_enabled = false;
        self.deep_sleep = true;
        self.irq_dirty = true;
        self.timer_wake();
        self.ext0_wake();
        self.ext1_wake();
        self.gpio_wake();
        self.touch_wake();
    }

    /// Called on entry and from the tick while asleep.
    pub(crate) fn timer_wake(&mut self) {
        if self.deep_sleep && self.sleep_ticks_left() == Some(0) {
            self.wake(TIMER_TRIG_EN);
        }
    }

    /// EXT0: one RTC pad at the level in EXT_WAKEUP0_LV. The pad index is an
    /// RTC GPIO number (RTCIO EXT_WAKEUP0 bits 31:27).
    pub(crate) fn ext0_wake(&mut self) {
        if !self.deep_sleep {
            return;
        }
        let conf = self.periph.rtc.ram.read(WAKEUP_STATE) >> WAKEUP_ENA_SHIFT;
        if conf & EXT0_TRIG_EN == 0 {
            return;
        }
        let index = (self.periph.rtc.ram.read(RTCIO_EXT_WAKEUP0) >> 27) as u8;
        if index > 21 {
            return;
        }
        let high = self.periph.rtc.ram.read(EXT_WAKEUP_CONF) & (1 << 30) != 0;
        if (self.periph.gpio.input & (1 << index) != 0) == high {
            self.wake(EXT0_TRIG_EN);
        }
    }

    /// EXT1: a 22-bit RTC pad mask, all selected pads at the level in
    /// EXT_WAKEUP1_LV. The status register names the pads that saw it.
    pub(crate) fn ext1_wake(&mut self) {
        if !self.deep_sleep {
            return;
        }
        let ena = self.periph.rtc.ram.read(WAKEUP_STATE) >> WAKEUP_ENA_SHIFT;
        if ena & EXT1_TRIG_EN == 0 {
            return;
        }
        let sel = (self.periph.rtc.ram.read(EXT_WAKEUP1) & 0x3f_ffff) as u64;
        if sel == 0 {
            return;
        }
        let high = self.periph.rtc.ram.read(EXT_WAKEUP_CONF) & (1 << 31) != 0;
        let inputs = self.periph.gpio.input;
        let status = if high {
            if inputs & sel != sel {
                return;
            }
            sel
        } else {
            let low = !inputs & sel;
            if low == 0 {
                return;
            }
            low
        };
        self.periph.rtc.ram.write(EXT_WAKEUP1_STATUS, status as u32);
        self.wake(EXT1_TRIG_EN);
    }

    /// RTC GPIO0..21 wake at the per-pin level in the RTCIO pin registers
    /// (WAKEUP_ENABLE bit 10, INT_TYPE bits 9:7; 4 = low, 5 = high level).
    pub(crate) fn gpio_wake(&mut self) {
        if !self.deep_sleep {
            return;
        }
        let ena = self.periph.rtc.ram.read(WAKEUP_STATE) >> WAKEUP_ENA_SHIFT;
        if ena & GPIO_TRIG_EN == 0 {
            return;
        }
        for pin in 0..22 {
            let reg = self.periph.rtc.ram.read(RTCIO_GPIO_PIN0 + 4 * pin);
            if reg & (1 << 10) == 0 {
                continue;
            }
            let high = self.periph.gpio.input & (1 << pin) != 0;
            let int_type = (reg >> 7) & 7;
            if (int_type == 4 && !high) || (int_type == 5 && high) {
                self.wake(GPIO_TRIG_EN);
                return;
            }
        }
    }

    /// Touch pad wake: any pad held down while TOUCH_TRIG_EN is set. The touch
    /// FSM, thresholds and debounce are not simulated; `set_touch_input` is the
    /// event, the same level-style approximation EXT0 uses.
    pub(crate) fn touch_wake(&mut self) {
        if !self.deep_sleep {
            return;
        }
        let ena = self.periph.rtc.ram.read(WAKEUP_STATE) >> WAKEUP_ENA_SHIFT;
        if ena & TOUCH_TRIG_EN != 0 && self.touch_pads != 0 {
            self.wake(TOUCH_TRIG_EN);
        }
    }

    pub(crate) fn set_touch_pad(&mut self, pin: u8, touched: bool) -> bool {
        if !(1..=14).contains(&pin) {
            return false;
        }
        if touched {
            self.touch_pads |= 1 << pin;
        } else {
            self.touch_pads &= !(1 << pin);
        }
        self.touch_wake();
        true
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

    fn power_down(b: &mut SocBus) {
        b.write32(RTC_BASE + DIG_PWC, 1 << 31).unwrap();
        b.write32(RTC_BASE + STATE0, 1 << 31).unwrap();
    }

    #[test]
    fn the_rtc_timer_wakes_deep_sleep_at_its_alarm() {
        let mut b = SocBus::new(4 << 20, 0, [0; 6]);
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
            TIMER_TRIG_EN
        );
        assert!(b.woke_from_deep_sleep);
    }

    #[test]
    fn the_timer_wakes_nothing_unless_enabled_as_a_source() {
        let mut b = SocBus::new(4 << 20, 0, [0; 6]);
        asleep_with_alarm_at(&mut b, 100);
        b.write32(RTC_BASE + WAKEUP_STATE, 0).unwrap();
        b.periph.rtc.slow_ticks = 500;
        b.periph.rtc.sw_reset = false;
        b.tick(1);
        assert!(!b.periph.rtc.sw_reset);
    }

    #[test]
    fn ext0_wakes_on_the_selected_pad_level() {
        let mut b = SocBus::new(4 << 20, 0, [0; 6]);
        b.write32(RTC_BASE + WAKEUP_STATE, EXT0_TRIG_EN << WAKEUP_ENA_SHIFT)
            .unwrap();
        b.write32(RTC_BASE + RTCIO_EXT_WAKEUP0, 5 << 27).unwrap(); // RTC pad 5
        power_down(&mut b);
        assert!(!b.periph.rtc.sw_reset, "pad 5 reads high, level is low");
        b.gpio_set_input(5, false);
        assert!(b.periph.rtc.sw_reset);
        assert_eq!(
            b.read32(RTC_BASE + WAKEUP_CAUSE).unwrap() & 0x1ffff,
            EXT0_TRIG_EN
        );
    }

    #[test]
    fn ext1_names_the_pad_that_woke_the_chip() {
        let mut b = SocBus::new(4 << 20, 0, [0; 6]);
        b.write32(RTC_BASE + WAKEUP_STATE, EXT1_TRIG_EN << WAKEUP_ENA_SHIFT)
            .unwrap();
        b.write32(RTC_BASE + EXT_WAKEUP1, (1 << 6) | (1 << 7))
            .unwrap();
        b.gpio_set_input(6, true);
        b.gpio_set_input(7, true);
        power_down(&mut b);
        assert!(b.deep_sleep, "both pads high at entry");
        b.gpio_set_input(7, false);
        assert!(b.periph.rtc.sw_reset);
        assert_eq!(b.read32(RTC_BASE + WAKEUP_CAUSE).unwrap() & 0x1ffff, 1 << 1);
        assert_eq!(
            b.read32(RTC_BASE + EXT_WAKEUP1_STATUS).unwrap(),
            1 << 7,
            "the low pad is the one that triggered"
        );
    }

    #[test]
    fn an_rtc_gpio_wakes_at_its_configured_level() {
        let mut b = SocBus::new(4 << 20, 0, [0; 6]);
        b.write32(RTC_BASE + WAKEUP_STATE, GPIO_TRIG_EN << WAKEUP_ENA_SHIFT)
            .unwrap();
        // RTC GPIO 4, wake enable, INT_TYPE low level.
        b.write32(RTC_BASE + RTCIO_GPIO_PIN0 + 4 * 4, (1 << 10) | (4 << 7))
            .unwrap();
        b.gpio_set_input(4, true);
        power_down(&mut b);
        assert!(!b.periph.rtc.sw_reset, "pad 4 is high, wake level is low");
        b.gpio_set_input(4, false);
        assert!(b.periph.rtc.sw_reset);
        assert_eq!(
            b.read32(RTC_BASE + WAKEUP_CAUSE).unwrap() & 0x1ffff,
            GPIO_TRIG_EN
        );
    }

    #[test]
    fn a_touched_pad_wakes_with_the_touch_cause() {
        let mut b = SocBus::new(4 << 20, 0, [0; 6]);
        b.write32(RTC_BASE + WAKEUP_STATE, TOUCH_TRIG_EN << WAKEUP_ENA_SHIFT)
            .unwrap();
        power_down(&mut b);
        assert!(!b.periph.rtc.sw_reset);
        b.set_touch_input(3, true);
        assert!(b.periph.rtc.sw_reset);
        assert_eq!(
            b.read32(RTC_BASE + WAKEUP_CAUSE).unwrap() & 0x1ffff,
            TOUCH_TRIG_EN
        );
    }
}
