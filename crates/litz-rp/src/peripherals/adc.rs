//! The ADC: a 4-channel 12-bit successive-approximation converter with a
//! temperature sensor and a byte-wide FIFO.
//!
//! A conversion runs for 96 ADC clocks, as the SAR does: the input is sampled
//! when the conversion starts, `CS.READY` reads low until the result lands in
//! `RESULT`, and the sample enters the FIFO at that moment. `START_ONCE`
//! converts one channel and clears itself; `START_MANY` starts the next
//! conversion as the previous one finishes, so a firmware polling the FIFO
//! sees one sample every 96 ADC clocks.
//!
//! The ADC clock is `clk_peri` divided by `DIV + 1`, and the chip's system
//! clock drives `clk_peri` at whatever `clk_adc` divisor the firmware chose, so
//! [`Adc::tick`] takes both rates and converts the core's cycles into ADC
//! clocks exactly, including a `DIV` that is not a round number of system
//! cycles.
//!
//! The host supplies the voltage per channel in microvolts through
//! [`Adc::set_input`]. A full-scale 3.3 V input reads 4095; the conversion is
//! `4095 * microvolts / 3_300_000`, clamped to the 12-bit range. (The task
//! gives the scaling as `3300 * mv / 3_300_000`; that expression yields
//! millivolts, so this model applies the same ratio to the 12-bit full scale,
//! which is the value a firmware expects in `RESULT`.)

use std::collections::VecDeque;

use super::RegisterFile;

/// Register offsets from the ADC base.
pub mod reg {
    pub const CS: u32 = 0x00;
    pub const RESULT: u32 = 0x04;
    pub const FCS: u32 = 0x08;
    pub const FIFO: u32 = 0x0c;
    pub const DIV: u32 = 0x10;
}

/// `CS` bits.
pub mod cs {
    pub const EN: u32 = 1 << 0;
    pub const TS_EN: u32 = 1 << 1;
    pub const START_ONCE: u32 = 1 << 2;
    pub const START_MANY: u32 = 1 << 3;
    pub const AINSEL_SHIFT: u32 = 5;
    pub const AINSEL_MASK: u32 = 0x7 << AINSEL_SHIFT;
    pub const READY: u32 = 1 << 8;
    pub const ERR: u32 = 1 << 9;
}

/// `FCS` bits.
pub mod fcs {
    pub const EN: u32 = 1 << 0;
    pub const SHIFT: u32 = 1 << 1;
    pub const ERR: u32 = 1 << 2;
    pub const DREQ_EN: u32 = 1 << 3;
    pub const THRESH_SHIFT: u32 = 16;
    pub const THRESH_MASK: u32 = 0xf << THRESH_SHIFT;
}

/// The reference voltage in microvolts.
pub const REFERENCE_UV: u64 = 3_300_000;
/// Channels 0 through 3 are the external pins, channel 4 the temperature
/// sensor.
pub const CHANNELS: usize = 5;
/// The FIFO holds four samples.
const FIFO_DEPTH: usize = 4;
/// One conversion takes 96 ADC clocks, the SAR's fixed conversion time.
pub const CONVERSION_CLOCKS: u32 = 96;

/// A conversion the SAR has started and not finished.
#[derive(Clone, Copy, Debug)]
struct Conversion {
    /// The input latched when the conversion started.
    sample: u16,
    /// ADC clocks still to run.
    clocks_left: u32,
}

#[derive(Debug)]
pub struct Adc {
    regs: RegisterFile,
    cs: u32,
    fcs: u32,
    div: u32,
    result: u16,
    fifo: VecDeque<u16>,
    inputs: Vec<u32>,
    overrun: bool,
    start_many: bool,
    /// The conversion in flight, if any.
    conversion: Option<Conversion>,
    /// Fractional ADC clocks: system cycles × `clk_peri`, so a `clk_adc`
    /// period that is not a whole number of system cycles still advances at
    /// the right rate.
    clock_acc: u64,
}

impl Default for Adc {
    fn default() -> Self {
        Self::new()
    }
}

impl Adc {
    pub fn new() -> Self {
        Self::with_channels(CHANNELS)
    }

    /// A block with `channels` inputs. The RP2040 has five (four pins plus the
    /// temperature sensor); the RP2350 has eight.
    pub fn with_channels(channels: usize) -> Self {
        Adc {
            regs: RegisterFile::new(0x100 / 4),
            cs: 0,
            fcs: 0,
            div: 0,
            result: 0,
            fifo: VecDeque::new(),
            inputs: vec![0; channels],
            overrun: false,
            start_many: false,
            conversion: None,
            clock_acc: 0,
        }
    }

    /// Set the voltage the converter samples on `channel`, in microvolts.
    pub fn set_input(&mut self, channel: u8, microvolts: u32) {
        if let Some(slot) = self.inputs.get_mut(usize::from(channel)) {
            *slot = microvolts;
        }
    }

    /// The injected voltage on `channel`, in microvolts.
    pub fn input(&self, channel: u8) -> u32 {
        self.inputs.get(usize::from(channel)).copied().unwrap_or(0)
    }

    fn threshold(&self) -> usize {
        (((self.fcs & fcs::THRESH_MASK) >> fcs::THRESH_SHIFT) as usize) + 1
    }

    fn enabled(&self) -> bool {
        self.cs & cs::EN != 0
    }

    /// Start a conversion, latching the channel's input now. A conversion
    /// already in flight keeps the result it will deliver.
    fn start(&mut self) {
        if self.conversion.is_some() || !self.enabled() {
            return;
        }
        let channel = ((self.cs & cs::AINSEL_MASK) >> cs::AINSEL_SHIFT) as usize;
        let microvolts = self.inputs.get(channel).copied().unwrap_or(0);
        let sample = (u64::from(microvolts) * 4095 / REFERENCE_UV).min(4095);
        self.conversion = Some(Conversion {
            sample: sample as u16,
            clocks_left: CONVERSION_CLOCKS,
        });
    }

    /// Finish the conversion in flight: the result becomes readable and the
    /// sample enters the FIFO.
    fn finish(&mut self) {
        let Some(conversion) = self.conversion.take() else {
            return;
        };
        self.result = conversion.sample;
        if self.fcs & fcs::EN != 0 {
            let value = if self.fcs & fcs::SHIFT != 0 {
                self.result >> 4
            } else {
                self.result
            };
            if self.fifo.len() >= FIFO_DEPTH {
                self.overrun = true;
                self.fifo.pop_front();
            }
            self.fifo.push_back(value);
        }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            reg::CS => {
                // START_ONCE is a command, not state; READY follows the SAR.
                let ready = if self.conversion.is_none() {
                    cs::READY
                } else {
                    0
                };
                self.cs & !(cs::START_ONCE | cs::READY | cs::ERR)
                    | ready
                    | if self.overrun { cs::ERR } else { 0 }
            }
            reg::RESULT => u32::from(self.result),
            reg::FCS => self.fcs | if self.overrun { fcs::ERR } else { 0 },
            reg::FIFO => u32::from(self.fifo.pop_front().unwrap_or(0)),
            reg::DIV => self.div,
            off => self.regs.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        match off {
            reg::CS => {
                self.cs = value & !(cs::START_ONCE | cs::START_MANY | cs::READY | cs::ERR);
                let enabled = self.cs & cs::EN != 0;
                if enabled && value & cs::START_ONCE != 0 {
                    self.start();
                }
                self.start_many = enabled && value & cs::START_MANY != 0;
                if self.start_many {
                    self.start();
                }
            }
            reg::RESULT => {}
            reg::FCS => {
                self.fcs = value & (fcs::EN | fcs::SHIFT | fcs::DREQ_EN | fcs::THRESH_MASK);
                // The overrun flag is write-one-to-clear.
                if value & fcs::ERR != 0 {
                    self.overrun = false;
                }
            }
            reg::FIFO => {}
            reg::DIV => {
                self.div = value & 0xffff;
                // A new divider applies to the conversion that is already
                // running, because the SAR counts its own clock.
                self.clock_acc = 0;
            }
            off => self.regs.write(off, value),
        }
    }

    /// Advance the converter by `cycles` of the system clock.
    pub fn tick(&mut self, cycles: u64, sys_hz: u32, peri_hz: u32) {
        if self.conversion.is_none() && self.start_many {
            self.start();
        }
        let Some(mut conversion) = self.conversion else {
            return;
        };
        // One ADC clock is (DIV + 1) peripheral clocks, and one peripheral
        // clock is sys_hz / peri_hz system cycles.
        let divisor = u64::from(self.div) + 1;
        let peri = u64::from(peri_hz.max(1));
        let threshold = u64::from(sys_hz.max(1)).saturating_mul(divisor);
        self.clock_acc = self.clock_acc.saturating_add(cycles.saturating_mul(peri));
        while conversion.clocks_left > 0 && self.clock_acc >= threshold {
            self.clock_acc -= threshold;
            conversion.clocks_left -= 1;
            if conversion.clocks_left == 0 {
                self.conversion = Some(conversion);
                self.finish();
                if self.start_many {
                    self.start();
                }
                return;
            }
        }
        self.conversion = Some(conversion);
    }

    pub fn irq(&self) -> bool {
        self.overrun || self.fifo.len() >= self.threshold()
    }

    /// Whether a conversion is in flight, which is what `CS.READY` reports.
    pub fn busy(&self) -> bool {
        self.conversion.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One ADC clock per system clock: `clk_peri` equals `clk_sys`, no divide.
    fn tick(adc: &mut Adc, cycles: u64) {
        adc.tick(cycles, 1, 1);
    }

    #[test]
    fn conversion_scales_to_twelve_bits() {
        let mut adc = Adc::new();
        adc.set_input(0, 1_650_000);
        adc.write(reg::CS, cs::EN | cs::START_ONCE);
        assert_eq!(adc.read(reg::CS) & cs::READY, 0, "the SAR is running");
        assert_eq!(adc.read(reg::RESULT), 0, "the old result still reads back");

        tick(&mut adc, u64::from(CONVERSION_CLOCKS) - 1);
        assert_eq!(adc.read(reg::RESULT), 0, "one clock short");
        tick(&mut adc, 1);
        assert_eq!(adc.read(reg::RESULT), 2047);
        assert_eq!(adc.read(reg::CS) & cs::START_ONCE, 0);
        assert_ne!(adc.read(reg::CS) & cs::READY, 0);
    }

    #[test]
    fn full_scale_and_alsel_select() {
        let mut adc = Adc::new();
        adc.set_input(0, 0);
        adc.set_input(3, 3_300_000);
        adc.write(reg::CS, cs::EN | (3 << cs::AINSEL_SHIFT) | cs::START_ONCE);
        tick(&mut adc, u64::from(CONVERSION_CLOCKS));
        assert_eq!(adc.read(reg::RESULT), 4095);

        adc.write(reg::CS, cs::EN | (0 << cs::AINSEL_SHIFT) | cs::START_ONCE);
        tick(&mut adc, u64::from(CONVERSION_CLOCKS));
        assert_eq!(adc.read(reg::RESULT), 0);
    }

    #[test]
    fn fifo_threshold_raises_the_interrupt() {
        let mut adc = Adc::new();
        adc.set_input(0, 1_000_000);
        adc.write(reg::FCS, fcs::EN | (1 << fcs::THRESH_SHIFT));
        adc.write(reg::CS, cs::EN | cs::START_ONCE);
        tick(&mut adc, u64::from(CONVERSION_CLOCKS));
        assert!(!adc.irq(), "one sample is below a threshold of two");
        adc.write(reg::CS, cs::EN | cs::START_ONCE);
        tick(&mut adc, u64::from(CONVERSION_CLOCKS));
        assert!(adc.irq());
        assert_eq!(adc.read(reg::FIFO), 1240);
        assert_ne!(adc.read(reg::FIFO), 0);
        assert_eq!(adc.read(reg::FIFO), 0, "FIFO drained");
    }

    #[test]
    fn shifting_gives_an_eight_bit_sample() {
        let mut adc = Adc::new();
        adc.set_input(1, 3_300_000);
        adc.write(reg::FCS, fcs::EN | fcs::SHIFT);
        adc.write(reg::CS, cs::EN | (1 << cs::AINSEL_SHIFT) | cs::START_ONCE);
        tick(&mut adc, u64::from(CONVERSION_CLOCKS));
        assert_eq!(adc.read(reg::FIFO), 255);
    }

    #[test]
    fn start_many_converts_once_per_conversion_time() {
        let mut adc = Adc::new();
        adc.set_input(0, 3_300_000);
        adc.write(reg::FCS, fcs::EN);
        adc.write(reg::CS, cs::EN | cs::START_MANY);

        tick(&mut adc, u64::from(CONVERSION_CLOCKS) - 1);
        assert_eq!(
            adc.read(reg::FIFO),
            0,
            "no sample before the conversion ends"
        );
        tick(&mut adc, 1);
        assert_eq!(adc.read(reg::FIFO), 4095);

        // The next conversion starts as the first one finishes.
        tick(&mut adc, u64::from(CONVERSION_CLOCKS));
        assert_eq!(adc.read(reg::FIFO), 4095);

        // Clearing START_MANY lets the conversion in flight finish and stops.
        adc.write(reg::CS, cs::EN);
        tick(&mut adc, u64::from(CONVERSION_CLOCKS));
        let _ = adc.read(reg::FIFO);
        tick(&mut adc, u64::from(CONVERSION_CLOCKS) * 4);
        assert_eq!(adc.read(reg::FIFO), 0, "no further conversions");
    }

    #[test]
    fn the_divider_stretches_a_conversion() {
        let mut adc = Adc::new();
        adc.write(reg::DIV, 1);
        adc.write(reg::CS, cs::EN | cs::START_ONCE);
        // DIV 1 means two system cycles per ADC clock here.
        tick(&mut adc, u64::from(CONVERSION_CLOCKS) * 2 - 1);
        assert!(adc.busy());
        tick(&mut adc, 1);
        assert!(!adc.busy());
    }

    #[test]
    fn a_fifth_sample_overruns_the_four_entry_fifo() {
        let mut adc = Adc::new();
        adc.set_input(0, 0);
        adc.write(reg::FCS, fcs::EN);
        for _ in 0..5 {
            adc.write(reg::CS, cs::EN | cs::START_ONCE);
            tick(&mut adc, u64::from(CONVERSION_CLOCKS));
        }
        assert_ne!(adc.read(reg::FCS) & fcs::ERR, 0, "the overrun is sticky");
        assert_ne!(adc.read(reg::CS) & cs::ERR, 0);
        // Clearing FCS.ERR drops it.
        adc.write(reg::FCS, fcs::EN | fcs::ERR);
        assert_eq!(adc.read(reg::FCS) & fcs::ERR, 0);
    }
}
