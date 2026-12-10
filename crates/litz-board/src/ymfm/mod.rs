//! Pure-Rust FM synthesis cores replacing `ymfm-sys`.
//!
//! Provides the Yamaha FM chip families used by `litz-board` (`YM2413`,
//! `YM2151`, `YM2612`/`YM3438`, `YMF262`) with the exact [`Core`] 48 kHz
//! resampling and native-rate output contract.

mod fm;
mod opl;
mod opm;
mod opn;

use crate::audio::RATE_HZ;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ChipType {
    Ym2413,
    Ym2151,
    Ym2612,
    Ym3438,
    Ymf262,
}

enum Chip {
    Ym2413(Box<opl::Ym2413>),
    Ym2151(Box<opm::Ym2151>),
    Ym2612(Box<opn::Ym2612>),
    Ymf262(Box<opl::Ymf262>),
}

impl Chip {
    fn new(kind: ChipType, clock: u32) -> Self {
        match kind {
            ChipType::Ym2413 => Self::Ym2413(Box::new(opl::Ym2413::new(clock))),
            ChipType::Ym2151 => Self::Ym2151(Box::new(opm::Ym2151::new(clock))),
            ChipType::Ym2612 => Self::Ym2612(Box::new(opn::Ym2612::new(clock, false))),
            ChipType::Ym3438 => Self::Ym2612(Box::new(opn::Ym2612::new(clock, true))),
            ChipType::Ymf262 => Self::Ymf262(Box::new(opl::Ymf262::new(clock))),
        }
    }

    fn sample_rate(&self) -> u32 {
        match self {
            Self::Ym2413(c) => c.sample_rate(),
            Self::Ym2151(c) => c.sample_rate(),
            Self::Ym2612(c) => c.sample_rate(),
            Self::Ymf262(c) => c.sample_rate(),
        }
    }

    const fn channels(&self) -> usize {
        match self {
            Self::Ym2413(_) | Self::Ym2151(_) | Self::Ym2612(_) => 2,
            Self::Ymf262(_) => 4,
        }
    }

    fn reset(&mut self) {
        match self {
            Self::Ym2413(c) => c.reset(),
            Self::Ym2151(c) => c.reset(),
            Self::Ym2612(c) => c.reset(),
            Self::Ymf262(c) => c.reset(),
        }
    }

    fn write(&mut self, offset: u32, data: u8) {
        match self {
            Self::Ym2413(c) => c.write(offset, data),
            Self::Ym2151(c) => c.write(offset, data),
            Self::Ym2612(c) => c.write(offset, data),
            Self::Ymf262(c) => c.write(offset, data),
        }
    }

    fn generate(&mut self, buffer: &mut [i32]) {
        match self {
            Self::Ym2413(c) => c.generate(buffer),
            Self::Ym2151(c) => c.generate(buffer),
            Self::Ym2612(c) => c.generate(buffer),
            Self::Ymf262(c) => c.generate(buffer),
        }
    }
}

pub(crate) struct Core {
    chip: Chip,
    rate: u32,
    channels: usize,
    phase: u64,
    previous: [f32; 4],
    current: [f32; 4],
    buffer: [i32; 4],
}

impl Core {
    pub(crate) fn new(kind: ChipType, clock: u32) -> Option<Self> {
        let chip = Chip::new(kind, clock);
        let rate = chip.sample_rate().max(1);
        let channels = chip.channels().clamp(1, 4);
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
        self.chip.write(offset, value);
    }

    pub(crate) fn reset(&mut self) {
        self.chip.reset();
        self.previous = [0.0; 4];
        self.current = [0.0; 4];
        self.phase = 0;
    }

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

    pub(crate) fn render_native(&mut self) -> [f32; 4] {
        self.pull();
        self.current
    }

    fn pull(&mut self) {
        self.buffer = [0; 4];
        let length = self.channels;
        self.chip.generate(&mut self.buffer[..length]);
        for channel in 0..self.channels {
            self.current[channel] = self.buffer[channel] as f32 / 32_768.0;
        }
    }
}
