//! ADC1: a 10-bit successive-approximation converter with eight channels, a
//! regular group, an injected group, scan/continuous modes and the analog
//! watchdog.
//!
//! A conversion takes a fixed number of cycles ([`CONVERSION_CYCLES`], the
//! sampling-plus-successive-approximation cost of the part's ADC clock). A
//! `SWSTART` begins the regular group; with `SCAN` set the group is the whole
//! `SQR1..SQR3` sequence, otherwise just `SQ1`. With `CONT` set the group
//! restarts as soon as it completes, so `DR` keeps the latest result without
//! DMA and `EOC` is raised after every conversion. `JSWSTART` runs the
//! injected sequence from `JSQR` into `JDR1..JDR4`.
//!
//! `HTR`/`LTR` bound the analog watchdog. When `AWDEN` (regular) or `JAWDEN`
//! (injected) is set, a sample outside the window sets `STATR.AWD`; `AWDSGL`
//! narrows it to the channel in `AWDCH`.
//!
//! The host supplies each channel's voltage in microvolts, and the sample is
//! `1023 * microvolts / 3_300_000`, clamped to ten bits.
//!
//! The channel-to-pad wiring is fixed in the model and documented on
//! [`crate::chip::analog_channel`]: PA1/PA2 are channels 1/0 and PC4, PD2..PD6
//! are channels 2 through 7.

use super::RegisterFile;

pub mod reg {
    pub const STATR: u32 = 0x00;
    pub const CTLR1: u32 = 0x04;
    pub const CTLR2: u32 = 0x08;
    pub const SAMPR1: u32 = 0x0c;
    pub const SAMPR2: u32 = 0x10;
    pub const JOFR1: u32 = 0x14;
    pub const JOFR2: u32 = 0x18;
    pub const JOFR3: u32 = 0x1c;
    pub const JOFR4: u32 = 0x20;
    pub const HTR: u32 = 0x24;
    pub const LTR: u32 = 0x28;
    pub const SQR1: u32 = 0x2c;
    pub const SQR2: u32 = 0x30;
    pub const SQR3: u32 = 0x34;
    pub const JSQR: u32 = 0x38;
    pub const JDR1: u32 = 0x3c;
    pub const JDR2: u32 = 0x40;
    pub const JDR3: u32 = 0x44;
    pub const JDR4: u32 = 0x48;
    pub const DR: u32 = 0x4c;
}

pub mod statr {
    pub const AWD: u32 = 1 << 0;
    pub const EOC: u32 = 1 << 1;
    pub const JEOC: u32 = 1 << 2;
    pub const JSTRT: u32 = 1 << 3;
    pub const STRT: u32 = 1 << 4;
}

pub mod ctlr1 {
    pub const AWDCH_MASK: u32 = 0x1f;
    pub const EOCIE: u32 = 1 << 5;
    pub const AWDIE: u32 = 1 << 6;
    pub const JEOCIE: u32 = 1 << 7;
    pub const SCAN: u32 = 1 << 8;
    pub const AWDSGL: u32 = 1 << 9;
    pub const JAUTO: u32 = 1 << 10;
    pub const AWDEN: u32 = 1 << 23;
    pub const JAWDEN: u32 = 1 << 22;

    /// The bits that select and gate the watchdog.
    pub const WATCHDOG: u32 = AWDCH_MASK | AWDSGL | AWDEN | JAWDEN;
}

pub mod ctlr2 {
    pub const ADON: u32 = 1 << 0;
    pub const CONT: u32 = 1 << 1;
    pub const CAL: u32 = 1 << 2;
    pub const RSTCAL: u32 = 1 << 3;
    pub const ALIGN: u32 = 1 << 11;
    pub const JSWSTART: u32 = 1 << 21;
    pub const SWSTART: u32 = 1 << 22;
}

/// The reference voltage in microvolts.
pub const REFERENCE_UV: u64 = 3_300_000;
pub const CHANNELS: usize = 8;

/// Cycles one conversion takes: about 14 ADC clocks at the part's usual
/// APB2/6 converter clock, expressed on the model's 48 MHz nominal core.
pub const CONVERSION_CYCLES: u64 = 84;

/// Which group is converting.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Regular,
    Injected,
}

#[derive(Debug)]
pub struct Adc {
    regs: RegisterFile,
    statr: u32,
    ctlr2: u32,
    inputs: [u32; CHANNELS],
    dr: u16,
    jdr: [u16; 4],
    /// The group converting now, its channel list and the step it is on.
    active: Option<Group>,
    sequence: Vec<u8>,
    step: usize,
    /// CPU cycles left before the current conversion completes.
    remaining: u32,
}

impl Default for Adc {
    fn default() -> Self {
        Self::new()
    }
}

impl Adc {
    pub fn new() -> Self {
        Adc {
            regs: RegisterFile::new(0x100 / 4),
            statr: 0,
            ctlr2: 0,
            inputs: [0; CHANNELS],
            dr: 0,
            jdr: [0; 4],
            active: None,
            sequence: Vec::new(),
            step: 0,
            remaining: 0,
        }
    }

    pub fn set_input(&mut self, channel: u8, microvolts: u32) {
        if let Some(slot) = self.inputs.get_mut(usize::from(channel)) {
            *slot = microvolts;
        }
    }

    pub fn input(&self, channel: u8) -> u32 {
        self.inputs.get(usize::from(channel)).copied().unwrap_or(0)
    }

    fn sample(&self, channel: u8) -> u16 {
        let microvolts = u64::from(self.input(channel));
        (microvolts * 1023 / REFERENCE_UV).min(1023) as u16
    }

    fn channel(raw: u32) -> u8 {
        (raw as u8) & (CHANNELS as u8 - 1)
    }

    /// The regular group: the whole `SQR1..SQR3` sequence in scan mode, or
    /// just `SQ1` when `SCAN` is clear.
    fn regular_sequence(&self) -> Vec<u8> {
        let scan = self.regs.read(reg::CTLR1) & ctlr1::SCAN != 0;
        let sqr1 = self.regs.read(reg::SQR1);
        let sqr2 = self.regs.read(reg::SQR2);
        let sqr3 = self.regs.read(reg::SQR3);
        let length = if scan {
            (((sqr1 >> 20) & 0xf) + 1) as usize
        } else {
            1
        };
        (0..length)
            .map(|index| {
                let raw = match index {
                    0..=5 => (sqr3 >> (index * 5)) & 0x1f,
                    6..=11 => (sqr2 >> ((index - 6) * 5)) & 0x1f,
                    _ => (sqr1 >> ((index - 12) * 5)) & 0x1f,
                };
                Self::channel(raw)
            })
            .collect()
    }

    /// The injected group from `JSQR`, `JL + 1` entries long.
    fn injected_sequence(&self) -> Vec<u8> {
        let jsqr = self.regs.read(reg::JSQR);
        let length = (((jsqr >> 20) & 0x3) + 1) as usize;
        (0..length)
            .map(|index| Self::channel((jsqr >> (index * 5)) & 0x1f))
            .collect()
    }

    fn start(&mut self, group: Group, sequence: Vec<u8>) {
        self.active = Some(group);
        self.sequence = sequence;
        self.step = 0;
        self.remaining = CONVERSION_CYCLES as u32;
        match group {
            Group::Regular => self.statr |= statr::STRT,
            Group::Injected => self.statr |= statr::JSTRT,
        }
    }

    fn start_regular(&mut self) {
        let sequence = self.regular_sequence();
        self.start(Group::Regular, sequence);
    }

    fn start_injected(&mut self) {
        let sequence = self.injected_sequence();
        self.start(Group::Injected, sequence);
    }

    /// Apply the analog watchdog to one converted sample.
    fn watchdog(&mut self, channel: u8, value: u16, injected: bool) {
        let control = self.regs.read(reg::CTLR1);
        let enable = if injected {
            ctlr1::JAWDEN
        } else {
            ctlr1::AWDEN
        };
        if control & enable == 0 {
            return;
        }
        if control & ctlr1::AWDSGL != 0 && (control & ctlr1::AWDCH_MASK) != u32::from(channel) {
            return;
        }
        let high = (self.regs.read(reg::HTR) & 0x0fff) as u16;
        let low = (self.regs.read(reg::LTR) & 0x0fff) as u16;
        if value < low || value > high {
            self.statr |= statr::AWD;
        }
    }

    /// Finish the current conversion and move the group on.
    fn complete(&mut self, group: Group) {
        let channel = self.sequence.get(self.step).copied().unwrap_or(0);
        let sample = self.sample(channel);
        match group {
            Group::Regular => {
                self.dr = sample;
                self.watchdog(channel, sample, false);
                self.statr |= statr::EOC;
            }
            Group::Injected => {
                if let Some(slot) = self.jdr.get_mut(self.step.min(3)) {
                    *slot = sample;
                }
                self.watchdog(channel, sample, true);
                self.statr |= statr::JEOC;
            }
        }
        self.step += 1;
        if self.step < self.sequence.len() {
            self.remaining = CONVERSION_CYCLES as u32;
            return;
        }
        // The group finished. A continuous regular group restarts at once;
        // an injected group or a single-shot regular group stops.
        self.step = 0;
        match group {
            Group::Regular => {
                self.statr &= !statr::STRT;
                if self.ctlr2 & ctlr2::CONT != 0 {
                    self.start_regular();
                } else {
                    self.active = None;
                }
            }
            Group::Injected => {
                self.statr &= !statr::JSTRT;
                self.active = None;
            }
        }
    }

    /// A conversion result, left-justified in the 16-bit data register when
    /// `ALIGN` is set.
    fn data(&self, value: u16) -> u32 {
        let value = u32::from(value);
        if self.ctlr2 & ctlr2::ALIGN != 0 {
            value << 6
        } else {
            value
        }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            reg::STATR => self.statr,
            reg::CTLR2 => self.ctlr2,
            reg::DR => {
                // Reading the data register retires EOC.
                self.statr &= !statr::EOC;
                self.data(self.dr)
            }
            reg::JDR1 => {
                self.statr &= !statr::JEOC;
                self.data(self.jdr[0])
            }
            reg::JDR2 => self.data(self.jdr[1]),
            reg::JDR3 => self.data(self.jdr[2]),
            reg::JDR4 => self.data(self.jdr[3]),
            off => self.regs.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        match off {
            reg::STATR => {
                // AWD, EOC and JEOC are write-zero-to-clear; the start flags
                // are hardware-owned.
                let clearable = statr::AWD | statr::EOC | statr::JEOC;
                self.statr &= value | !clearable;
            }
            reg::CTLR2 => {
                let commands = ctlr2::SWSTART | ctlr2::JSWSTART | ctlr2::RSTCAL;
                self.ctlr2 = value & !commands;
                let on = self.ctlr2 & ctlr2::ADON != 0;
                if on && value & ctlr2::SWSTART != 0 {
                    self.start_regular();
                }
                if on && value & ctlr2::JSWSTART != 0 {
                    self.start_injected();
                }
                if !on {
                    self.active = None;
                    self.statr &= !(statr::STRT | statr::JSTRT);
                }
            }
            reg::SQR1
            | reg::SQR2
            | reg::SQR3
            | reg::JSQR
            | reg::SAMPR1
            | reg::SAMPR2
            | reg::HTR
            | reg::LTR
            | reg::JOFR1
            | reg::JOFR2
            | reg::JOFR3
            | reg::JOFR4 => self.regs.write(off, value),
            reg::CTLR1 => self.regs.write(off, value),
            off => self.regs.write(off, value),
        }
    }

    pub fn tick(&mut self, mut cycles: u64) {
        if self.ctlr2 & ctlr2::ADON == 0 {
            self.active = None;
            return;
        }
        // A large advance (an idle skip) must not spin one conversion at a
        // time forever; cap the work and let the clock resume next call.
        let mut guard = 0u32;
        while let Some(group) = self.active {
            let remaining = u64::from(self.remaining);
            if remaining > cycles {
                self.remaining = (remaining - cycles) as u32;
                break;
            }
            cycles -= remaining;
            self.complete(group);
            guard += 1;
            if cycles == 0 || guard >= 1_000_000 {
                break;
            }
        }
    }

    pub fn irq(&self) -> bool {
        let control = self.regs.read(reg::CTLR1);
        (control & ctlr1::EOCIE != 0 && self.statr & statr::EOC != 0)
            || (control & ctlr1::JEOCIE != 0 && self.statr & statr::JEOC != 0)
            || (control & ctlr1::AWDIE != 0 && self.statr & statr::AWD != 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_conversion_scales_to_ten_bits() {
        let mut adc = Adc::new();
        adc.set_input(0, 1_650_000);
        adc.write(reg::CTLR2, ctlr2::ADON | ctlr2::SWSTART);
        assert_eq!(adc.read(reg::STATR) & statr::EOC, 0, "not instantaneous");
        adc.tick(CONVERSION_CYCLES);
        assert_ne!(adc.read(reg::STATR) & statr::EOC, 0);
        assert_eq!(adc.read(reg::DR), 511);
        // Reading the data register retires the flag.
        assert_eq!(adc.read(reg::STATR) & statr::EOC, 0);
    }

    #[test]
    fn full_scale_and_channel_select() {
        let mut adc = Adc::new();
        adc.set_input(3, 3_300_000);
        adc.write(reg::SQR3, 3);
        adc.write(reg::CTLR2, ctlr2::ADON | ctlr2::SWSTART);
        adc.tick(CONVERSION_CYCLES);
        assert_eq!(adc.read(reg::DR), 1023);
    }

    #[test]
    fn the_alignment_bit_left_justifies_and_control_reads_back() {
        let mut adc = Adc::new();
        adc.set_input(0, 1_650_000);
        adc.write(reg::CTLR2, ctlr2::ADON);
        assert_eq!(adc.read(reg::CTLR2) & ctlr2::ADON, ctlr2::ADON);

        adc.write(reg::CTLR2, ctlr2::ADON | ctlr2::ALIGN | ctlr2::SWSTART);
        adc.tick(CONVERSION_CYCLES);
        assert_eq!(adc.read(reg::DR), 511 << 6, "left-justified in 16 bits");
    }

    #[test]
    fn the_injected_group_writes_its_own_data_register() {
        let mut adc = Adc::new();
        adc.set_input(5, 1_000_000);
        adc.write(reg::JSQR, 5);
        adc.write(reg::CTLR2, ctlr2::ADON | ctlr2::JSWSTART);
        adc.tick(CONVERSION_CYCLES);
        assert_ne!(adc.read(reg::STATR) & statr::JEOC, 0);
        assert_eq!(adc.read(reg::JDR1), 310);
    }

    #[test]
    fn scan_converts_each_regular_channel_in_order() {
        let mut adc = Adc::new();
        for (channel, microvolts) in [(1, 1_000_000), (2, 2_000_000), (3, 3_300_000), (4, 0)] {
            adc.set_input(channel, microvolts);
        }
        // L = 3 (four conversions): SQ1..SQ4 are the four channels.
        adc.write(reg::SQR1, 3 << 20);
        adc.write(reg::SQR3, 1 | (2 << 5) | (3 << 10) | (4 << 15));
        adc.write(reg::CTLR1, ctlr1::SCAN);
        adc.write(reg::CTLR2, ctlr2::ADON | ctlr2::SWSTART);

        let mut results = Vec::new();
        for _ in 0..4 {
            adc.tick(CONVERSION_CYCLES);
            results.push(adc.read(reg::DR) as u16);
        }
        assert_eq!(results, vec![310, 620, 1023, 0]);
    }

    #[test]
    fn continuous_mode_restarts_the_group_without_dma() {
        let mut adc = Adc::new();
        adc.set_input(0, 1_650_000);
        adc.set_input(1, 3_300_000);
        adc.write(reg::SQR1, 1 << 20); // two conversions
        adc.write(reg::SQR3, 0 | (1 << 5));
        adc.write(reg::CTLR1, ctlr1::SCAN);
        adc.write(reg::CTLR2, ctlr2::ADON | ctlr2::CONT | ctlr2::SWSTART);

        adc.tick(CONVERSION_CYCLES);
        assert_eq!(adc.read(reg::DR), 511);
        adc.tick(CONVERSION_CYCLES);
        assert_eq!(adc.read(reg::DR), 1023);
        // The group wrapped and started again on its own.
        adc.tick(CONVERSION_CYCLES);
        assert_eq!(adc.read(reg::DR), 511);
        assert_ne!(adc.read(reg::STATR) & statr::STRT, 0, "still converting");
    }

    #[test]
    fn the_analog_watchdog_flags_out_of_window_samples() {
        let mut adc = Adc::new();
        adc.set_input(0, 1_000_000); // 310 counts
        adc.write(reg::HTR, 500);
        adc.write(reg::LTR, 100);
        adc.write(reg::CTLR1, ctlr1::AWDEN);
        adc.write(reg::CTLR2, ctlr2::ADON | ctlr2::SWSTART);
        adc.tick(CONVERSION_CYCLES);
        assert_eq!(adc.read(reg::STATR) & statr::AWD, 0, "inside the window");

        adc.set_input(0, 3_300_000); // 1023 counts, above HTR
        adc.write(reg::CTLR2, ctlr2::ADON | ctlr2::SWSTART);
        adc.tick(CONVERSION_CYCLES);
        assert_ne!(adc.read(reg::STATR) & statr::AWD, 0);
        adc.write(reg::STATR, 0);
        assert_eq!(adc.read(reg::STATR) & statr::AWD, 0);
    }

    #[test]
    fn an_injected_sequence_fills_every_data_register() {
        let mut adc = Adc::new();
        adc.set_input(5, 1_000_000);
        adc.set_input(6, 2_000_000);
        // JL = 1: two injected conversions, JSQ1 = 5, JSQ2 = 6.
        adc.write(reg::JSQR, (1 << 20) | 5 | (6 << 5));
        adc.write(reg::CTLR2, ctlr2::ADON | ctlr2::JSWSTART);
        adc.tick(CONVERSION_CYCLES);
        adc.tick(CONVERSION_CYCLES);
        assert_eq!(adc.read(reg::JDR1), 310);
        assert_eq!(adc.read(reg::JDR2), 620);
        assert_eq!(adc.read(reg::STATR) & statr::JSTRT, 0, "group finished");
    }
}
