//! A clock-rate adapter around the BSD-licensed `chipstream` cores.
//!
//! Several retro chips run their register logic one sample per input clock,
//! between 1 MHz and 2 MHz, and the core returns a sample for every clock.
//! The audio graph wants one frame at 48 kHz. This adapter runs the core as
//! many times as the frame spans and averages the result, which is the box
//! filter a real output stage applies before the signal reaches an amplifier.
//! Chips that already decimate internally (SAA1099) still pass through the
//! same path, so a part only has to name its core.

use chipstream::chip::{ChipRegisterWrite, SoundChip};

use crate::audio::RATE_HZ;

pub(crate) struct Clocked<C: SoundChip> {
    chip: C,
    rate: u32,
    channels: usize,
    /// Fractional native samples owed, in units of 1/48 000.
    phase: u64,
    previous: [f32; 2],
    current: [f32; 2],
    buffer: Vec<i32>,
}

impl<C: SoundChip> Clocked<C> {
    pub(crate) fn new(chip: C) -> Self {
        let rate = chip.sample_rate().max(1);
        let channels = chip.channels().clamp(1, 2);
        Self {
            chip,
            rate,
            channels,
            phase: 0,
            previous: [0.0; 2],
            current: [0.0; 2],
            buffer: Vec::new(),
        }
    }

    pub(crate) fn write(&mut self, write: ChipRegisterWrite) {
        let _ = self.chip.apply_register_write(write);
    }

    /// Load bytes into the core's sample ROM, starting at address zero.
    pub(crate) fn load_rom(&mut self, data: &[u8]) -> Result<(), String> {
        self.chip
            .write_rom(0, data)
            .map_err(|error| error.to_string())
    }

    pub(crate) fn chip(&self) -> &C {
        &self.chip
    }

    pub(crate) fn chip_mut(&mut self) -> &mut C {
        &mut self.chip
    }

    pub(crate) fn reset(&mut self) {
        self.chip.reset();
        self.previous = [0.0; 2];
        self.current = [0.0; 2];
        self.phase = 0;
    }

    /// One 48 kHz frame, normalised to plus or minus one.
    pub(crate) fn render(&mut self) -> [f32; 2] {
        self.phase += u64::from(self.rate);
        let count = (self.phase / u64::from(RATE_HZ)) as usize;
        self.phase %= u64::from(RATE_HZ);
        if count > 0 {
            self.buffer.clear();
            self.buffer.resize(count * self.channels, 0);
            let _ = self.chip.generate(&mut self.buffer);
            self.previous = self.current;
            for channel in 0..self.channels {
                let sum: i64 = self.buffer[channel..]
                    .iter()
                    .step_by(self.channels)
                    .map(|&sample| i64::from(sample))
                    .sum();
                self.current[channel] = sum as f32 / (count as f32 * 32_768.0);
            }
            if self.channels == 1 {
                self.current[1] = self.current[0];
            }
        }
        let fraction = self.phase as f32 / RATE_HZ as f32;
        let mut out = [0.0; 2];
        for (channel, value) in out.iter_mut().enumerate() {
            *value = self.previous[channel]
                + (self.current[channel] - self.previous[channel]) * fraction;
        }
        out
    }
}
