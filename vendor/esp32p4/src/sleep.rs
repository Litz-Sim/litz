//! P4 deep sleep. Sources: IDF v5.5.4 components/soc/esp32p4/register/hw_ver1/soc/
//! pmu_reg.h, lp_timer_reg.h, lp_gpio_reg.h and components/esp_rom/esp32p4/include/
//! esp32p4/rom/rtc.h (PMU_SYS_PWR_DOWN_RESET = 5). Entry is synchronous at
//! PMU_SLP_WAKEUP_CNTL0.SLEEP_REQ while HP_SLEEP_DIG_POWER.PD_TOP is set; light sleep,
//! which keeps the top domain powered, is not modelled.
use crate::bus::SocBus;
use esp_periph::TimerGroup;

#[cfg(test)]
pub(crate) const PMU_BASE: u32 = 0x5011_5000;
#[cfg(test)]
pub(crate) const SLP_WAKEUP_CNTL0: u32 = 0x120;
/// HP_SLEEP_DIG_POWER.TOP_PD_EN: only a deep sleep powers the HP domain down.
pub(crate) const HP_SLEEP_DIG_POWER: u32 = 0x68;
pub(crate) const EXT_WAKEUP_LV: u32 = 0x1e8;
pub(crate) const EXT_WAKEUP_SEL: u32 = 0x1ec;
pub(crate) const EXT_WAKEUP_ST: u32 = 0x1f0;
/// LP_GPIO_PIN0: WAKEUP_ENABLE bit0, INT_TYPE bits3:1 (4 = low, 5 = high level).
pub(crate) const LP_GPIO_BLOCK: u32 = 0x5012a;
pub(crate) const LP_GPIO_PIN0: u32 = 0x34;
pub(crate) const LP_GPIO_PINS: u32 = 16;
/// LP timer target: TAR0 low/high inside the LP domain, high bit31 enables the alarm.
pub(crate) const LP_TIMER_BLOCK: usize = 2;
pub(crate) const LP_TIMER_TAR0: u32 = 0x0;
pub(crate) const LP_TIMER_TAR0_HIGH: u32 = 0x4;
/// IDF esp_pmu.h.
pub(crate) const GPIO_WAKEUP_EN: u32 = 1 << 2;
pub(crate) const LP_GPIO_WAKEUP_EN: u32 = 1 << 9;
pub(crate) const EXT1_WAKEUP_EN: u32 = 1 << 12;
pub(crate) const LP_TIMER_WAKEUP_EN: u32 = 1 << 13;

impl SocBus {
    fn wakeup_ena(&self) -> u32 {
        self.periph.pmu.wakeup_ena
    }

    fn lp_gpio(&self, off: u32) -> u32 {
        self.periph
            .misc
            .generic
            .get(&LP_GPIO_BLOCK)
            .map(|r| r.read(off))
            .unwrap_or(0)
    }

    /// The LP timer alarm armed by `esp_sleep_enable_timer_wakeup`, if it is also a wake source.
    pub(crate) fn sleep_ticks_left(&self) -> Option<u64> {
        if self.wakeup_ena() & LP_TIMER_WAKEUP_EN == 0 || !self.deep_sleep {
            return None;
        }
        let timer = &self.periph.lp.ram[LP_TIMER_BLOCK];
        let low = timer.read(LP_TIMER_TAR0);
        let high = timer.read(LP_TIMER_TAR0_HIGH);
        if high & (1 << 31) == 0 {
            return None;
        }
        let target = u64::from(high & 0xffff) << 32 | u64::from(low);
        Some(target.saturating_sub(self.periph.lp.slow_ticks))
    }

    /// Deep sleep was requested: the HP domain loses its clocks, so the timer groups,
    /// LEDC and the core stop until a wake source fires.
    #[inline(never)]
    pub(crate) fn enter_deep_sleep(&mut self) {
        if self.deep_sleep || self.periph.pmu.ram.read(HP_SLEEP_DIG_POWER) & (1 << 31) == 0 {
            return;
        }
        self.periph.timg = std::array::from_fn(|_| TimerGroup::new());
        self.periph.ledc.clock_enabled = false;
        self.deep_sleep = true;
        self.irq_dirty = true;
        self.timer_wake();
        self.ext1_wake();
        self.gpio_wake();
    }

    pub(crate) fn timer_wake(&mut self) {
        if self.sleep_ticks_left() == Some(0) {
            self.wake(LP_TIMER_WAKEUP_EN);
        }
    }

    /// EXT1 selects LP IO pads in PMU_EXT_WAKEUP_SEL; PMU_EXT_WAKEUP_LV says which of them
    /// wake on a high level (a zero bit wakes on low).
    pub(crate) fn ext1_wake(&mut self) {
        if !self.deep_sleep || self.wakeup_ena() & EXT1_WAKEUP_EN == 0 {
            return;
        }
        let sel = self.periph.pmu.ram.read(EXT_WAKEUP_SEL);
        let level = self.periph.pmu.ram.read(EXT_WAKEUP_LV);
        let status = Self::selected_pins_at_level(sel, level, self.periph.gpio.g.input);
        if status != 0 {
            self.periph.pmu.ram.write(EXT_WAKEUP_ST, status);
            self.wake(EXT1_WAKEUP_EN);
        }
    }

    /// GPIO and LP_GPIO wake both read the LP GPIO pin registers: an enabled pin whose
    /// INT_TYPE names the level it now holds.
    pub(crate) fn gpio_wake(&mut self) {
        if !self.deep_sleep {
            return;
        }
        let ena = self.wakeup_ena();
        let lp_gpio = ena & LP_GPIO_WAKEUP_EN != 0;
        if !lp_gpio && ena & GPIO_WAKEUP_EN == 0 {
            return;
        }
        for pin in 0..LP_GPIO_PINS {
            let reg = self.lp_gpio(LP_GPIO_PIN0 + 4 * pin);
            if reg & 1 == 0 {
                continue;
            }
            let high = self.periph.gpio.g.input & (1 << pin) != 0;
            let int_type = (reg >> 1) & 7;
            if (int_type == 4 && !high) || (int_type == 5 && high) {
                self.wake(if lp_gpio {
                    LP_GPIO_WAKEUP_EN
                } else {
                    GPIO_WAKEUP_EN
                });
                return;
            }
        }
    }

    fn selected_pins_at_level(sel: u32, level: u32, input: u64) -> u32 {
        let mut status = 0u32;
        for pin in 0..u32::BITS {
            if sel & (1 << pin) == 0 {
                continue;
            }
            let high = input & (1 << pin) != 0;
            if high == (level & (1 << pin) != 0) {
                status |= 1 << pin;
            }
        }
        status
    }

    pub(crate) fn wake(&mut self, cause: u32) {
        self.periph.pmu.wake_cause = cause;
        self.periph.lp.reset_cause = 5; // PMU_SYS_PWR_DOWN_RESET
        self.periph.lp.sw_reset = true;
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
        b.write32(PMU_BASE + HP_SLEEP_DIG_POWER, 1 << 31).unwrap();
        b.write32(PMU_BASE + SLP_WAKEUP_CNTL0, 1 << 31).unwrap();
    }

    #[test]
    fn the_lp_timer_wakes_at_its_alarm() {
        let mut b = SocBus::new(4 << 20, [0; 6], (3, 1));
        b.write32(PMU_BASE + 0x128, LP_TIMER_WAKEUP_EN).unwrap();
        b.write32(0x5011_2000, 100).unwrap();
        b.write32(0x5011_2004, 1 << 31).unwrap();
        request_sleep(&mut b);
        assert!(b.deep_sleep);
        b.periph.lp.slow_ticks = 99;
        b.tick(1);
        assert!(!b.periph.lp.sw_reset, "not before the alarm");
        b.periph.lp.slow_ticks = 100;
        b.tick(1);
        assert!(b.periph.lp.sw_reset);
        assert_eq!(b.periph.lp.reset_cause, 5);
        assert_eq!(b.periph.pmu.wake_cause, LP_TIMER_WAKEUP_EN);
        assert!(b.woke_from_deep_sleep);
    }

    #[test]
    fn the_timer_wakes_nothing_unless_enabled_as_a_source() {
        let mut b = SocBus::new(4 << 20, [0; 6], (3, 1));
        b.write32(0x5011_2000, 100).unwrap();
        b.write32(0x5011_2004, 1 << 31).unwrap();
        request_sleep(&mut b);
        b.periph.lp.slow_ticks = 500;
        b.periph.lp.sw_reset = false;
        b.tick(1);
        assert!(!b.periph.lp.sw_reset);
    }

    #[test]
    fn an_lp_gpio_at_the_wake_level_wakes() {
        let mut b = SocBus::new(4 << 20, [0; 6], (3, 1));
        b.write32(PMU_BASE + 0x128, LP_GPIO_WAKEUP_EN).unwrap();
        // LP GPIO2: wake enable, level low.
        b.write32(0x5012_a034 + 4 * 2, 1 | (4 << 1)).unwrap();
        b.gpio_set_input(2, true);
        request_sleep(&mut b);
        assert!(!b.periph.lp.sw_reset, "pad 2 is high, level is low");
        b.tick(1);
        assert!(!b.periph.lp.sw_reset);
        b.gpio_set_input(2, false);
        assert!(b.periph.lp.sw_reset);
        assert_eq!(b.periph.pmu.wake_cause, LP_GPIO_WAKEUP_EN);
    }

    #[test]
    fn ext1_wakes_on_the_selected_level_and_records_the_pin() {
        let mut b = SocBus::new(4 << 20, [0; 6], (3, 1));
        b.write32(PMU_BASE + 0x128, EXT1_WAKEUP_EN).unwrap();
        b.write32(PMU_BASE + EXT_WAKEUP_SEL, 1 << 3).unwrap();
        b.write32(PMU_BASE + EXT_WAKEUP_LV, 1 << 3).unwrap();
        b.gpio_set_input(3, false);
        request_sleep(&mut b);
        assert!(
            !b.periph.lp.sw_reset,
            "pad 3 is low, level selected is high"
        );
        b.tick(1);
        assert!(!b.periph.lp.sw_reset);
        b.gpio_set_input(3, true);
        assert!(b.periph.lp.sw_reset);
        assert_eq!(b.periph.pmu.wake_cause, EXT1_WAKEUP_EN);
        assert_eq!(b.periph.pmu.ram.read(EXT_WAKEUP_ST), 1 << 3);
    }

    #[test]
    fn a_light_sleep_request_does_not_power_the_hp_domain_down() {
        let mut b = SocBus::new(4 << 20, [0; 6], (3, 1));
        b.write32(PMU_BASE + SLP_WAKEUP_CNTL0, 1 << 31).unwrap();
        assert!(!b.deep_sleep);
    }
}
