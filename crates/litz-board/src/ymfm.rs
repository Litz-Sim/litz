//! A common wrapper around the BSD-licensed `ymfm` cores.
//!
//! The Yamaha FM families share an arithmetic core with a different register
//! map and output width. `ymfm-sys` vendors the C++ cores and exposes a chip
//! object that takes register writes and emits interleaved native samples.
//! This module turns that into the audio graph's contract: one 48 kHz frame
//! per [`Core::render`], linearly interpolated from the chip's native rate.
//!
//! The rate conversion is deliberately small. Every chip here runs between
//! 14 kHz and 53 kHz, so one or two native samples cover a 48 kHz frame and a
//! straight line between them is within a fraction of a decibel up to 10 kHz.

use ymfm_sys::ChipPtr;
use ymfm_sys::ffi::{self, ChipType};

use crate::audio::RATE_HZ;

pub(crate) struct Core {
    chip: ChipPtr,
    rate: u32,
    channels: usize,
    /// Fractional native samples owed, in units of 1/48 000.
    phase: u64,
    previous: [f32; 4],
    current: [f32; 4],
    buffer: [i32; 4],
}

impl Core {
    pub(crate) fn new(kind: ChipType, clock: u32) -> Option<Self> {
        let chip = ffi::create_chip(kind, clock);
        if chip.is_null() {
            return None;
        }
        let rate = chip.sample_rate().max(1);
        let channels = (chip.channels() as usize).clamp(1, 4);
        Some(Self {
            chip,
            rate,
            channels,
            phase: 0,
            previous: [0.0; 4],
            current: [0.0; 4],
            buffer: [0; 4],
        })
    }

    pub(crate) fn write(&mut self, offset: u32, value: u8) {
        self.chip.pin_mut().write(offset, value);
    }

    pub(crate) fn reset(&mut self) {
        self.chip.pin_mut().reset();
        self.previous = [0.0; 4];
        self.current = [0.0; 4];
        self.phase = 0;
    }

    /// One 48 kHz frame, normalised to plus or minus one.
    ///
    /// A chip that runs at or below the frame rate contributes one sample to
    /// most frames and is interpolated between pulls. A chip that runs well
    /// above it, such as the YM2612 at its oversampled rate, contributes
    /// several; averaging them is the box filter an output stage applies and
    /// keeps the decimation from aliasing.
    pub(crate) fn render(&mut self) -> [f32; 2] {
        self.phase += u64::from(self.rate);
        let count = (self.phase / u64::from(RATE_HZ)) as usize;
        self.phase %= u64::from(RATE_HZ);
        if count > 0 {
            self.previous = self.current;
            let mut sum = [0.0; 4];
            for _ in 0..count {
                self.pull();
                for (total, sample) in sum.iter_mut().zip(&self.current).take(self.channels) {
                    *total += *sample;
                }
            }
            for (value, total) in self.current.iter_mut().zip(sum).take(self.channels) {
                *value = total / count as f32;
            }
        }
        let fraction = self.phase as f32 / RATE_HZ as f32;
        let mut out = [0.0; 2];
        for (channel, value) in out.iter_mut().take(self.channels.min(2)).enumerate() {
            *value = self.previous[channel]
                + (self.current[channel] - self.previous[channel]) * fraction;
        }
        if self.channels == 1 {
            out[1] = out[0];
        }
        out
    }

    /// One native sample, without the 48 kHz interpolation. A part that
    /// serialises the chip's own output stream, such as the YMF262 feeding a
    /// YAC512, needs the samples at the rate the chip produces them.
    pub(crate) fn render_native(&mut self) -> [f32; 4] {
        self.pull();
        self.current
    }

    fn pull(&mut self) {
        self.buffer = [0; 4];
        let length = self.channels;
        self.chip.pin_mut().generate(&mut self.buffer[..length]);
        for channel in 0..self.channels {
            self.current[channel] = self.buffer[channel] as f32 / 32_768.0;
        }
    }
}
