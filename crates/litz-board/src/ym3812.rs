//! The YM3812 (OPL2) programmable sound generator.
//!
//! The chip is a write-only register file behind an 8-bit bus plus a status
//! read: `/CS` selects it, `A0` picks the address latch (low) or data register
//! (high), a write latches on the rising edge of `/WR`, and a read drives the
//! status byte while `/RD` is low. The synthesis core is [`oplon`], a
//! `no_std` integer OPL2/OPL3 engine that runs at the chip's native
//! `clock / 72` rate (49 716 Hz for the canonical 3 579 545 Hz clock). This
//! module owns the bus, the two timers and the status register, and presents
//! the mixed sample on `AUDIO` as a voltage around a 1.65 V bias.
//!
//! The timers are the chip's documented ones: timer 1 ticks every 80 µs and
//! timer 2 every 320 µs, each counting down from `256 - preset`. Their expiry
//! flags and the IRQ bit are what an AdLib detection routine polls, so the
//! status path is real even though the audio never interrupts the board.

use crate::{BuildError, flatten::FlatPart};
use litz_core::{Drive, Level, Part, PartState, PinId, Tick};
use oplon::{Opl2, YM3812_CLOCK};

/// The status byte's always-set bits. The YM3812 drives bits 1 and 2 high.
const STATUS_IDLE: u8 = 0x06;
const STATUS_TIMER1: u8 = 0x40;
const STATUS_TIMER2: u8 = 0x20;
const STATUS_IRQ: u8 = 0x80;

/// Timer periods in ticks for a preset value (80 µs and 320 µs per step).
fn timer1_period(preset: u8) -> Tick {
    u64::from(256 - u16::from(preset)) * 80_000
}

fn timer2_period(preset: u8) -> Tick {
    u64::from(256 - u16::from(preset)) * 320_000
}

/// The pin numbers the chip's bus lives behind.
pub(crate) struct Ports {
    audio: u16,
    a0: u16,
    cs: u16,
    data: [u16; 8],
    rd: u16,
    wr: u16,
}

/// Build the engine from a manifest's pins.
pub fn build(part: &FlatPart) -> Result<Box<dyn Part>, BuildError> {
    let index = |name: &str| {
        part.pins
            .iter()
            .position(|candidate| candidate == name)
            .map(|pin| pin as u16)
            .ok_or_else(|| BuildError::Message(format!("part {:?} has no {name} pin", part.id)))
    };
    let mut data = [0; 8];
    for (bit, pin) in data.iter_mut().enumerate() {
        *pin = index(&format!("D{bit}"))?;
    }
    let clock = part
        .attrs
        .get("clock")
        .and_then(|text| crate::signal_gen::parse_hz(text))
        .map_or(YM3812_CLOCK, |hz| {
            hz.round().clamp(1.0, f64::from(u32::MAX)) as u32
        });
    Ok(Box::new(Ym3812::new(
        Ports {
            audio: index("AUDIO")?,
            a0: index("A0")?,
            cs: index("CS")?,
            data,
            rd: index("RD")?,
            wr: index("WR")?,
        },
        clock,
    )))
}

/// One YM3812 with its bus, timers and status register.
pub struct Ym3812 {
    ports: Ports,
    opl: Opl2,
    /// The register an address write selected.
    address: u8,
    /// The levels last seen on the data pins.
    bus: u8,
    /// `/CS`, `/WR` and `/RD` as last resolved.
    cs: bool,
    wr: bool,
    rd: bool,
    a0: bool,
    /// Tick of sample 0 and the index of the next sample to render.
    epoch: Tick,
    sample_index: u64,
    next_sample: Option<Tick>,
    /// The last rendered mono sample, in the operator's ±4084-per-voice scale.
    sample: i32,
    /// Timer presets, running state and expiry deadlines.
    timer1_preset: u8,
    timer2_preset: u8,
    timer1_running: bool,
    timer2_running: bool,
    timer1_deadline: Option<Tick>,
    timer2_deadline: Option<Tick>,
    /// Whether a timer expiry also raises IRQ (the 0x04 mask bits).
    timer1_mask: bool,
    timer2_mask: bool,
    /// Status flags: timer expiries and the IRQ bit, without the idle bits.
    status: u8,
    /// Channel pitch and key state, for the host-visible tone.
    fnum_low: [u8; 9],
    fnum_high: [u8; 9],
    block: [u8; 9],
    keyed: [bool; 9],
}

impl Ym3812 {
    pub(crate) fn new(ports: Ports, clock_hz: u32) -> Self {
        // The operators run at the chip's native rate. Rendering at the same
        // rate makes the resampler a pass-through with a one-frame delay.
        let native = (((u64::from(clock_hz) + 36) / 72).max(1)) as u32;
        Self {
            ports,
            opl: Opl2::with_native_rate(native, native),
            address: 0,
            bus: 0,
            cs: false,
            wr: false,
            rd: false,
            a0: false,
            epoch: 0,
            sample_index: 0,
            next_sample: None,
            sample: 0,
            timer1_preset: 0,
            timer2_preset: 0,
            timer1_running: false,
            timer2_running: false,
            timer1_deadline: None,
            timer2_deadline: None,
            timer1_mask: false,
            timer2_mask: false,
            status: 0,
            fnum_low: [0; 9],
            fnum_high: [0; 9],
            block: [0; 9],
            keyed: [false; 9],
        }
    }

    /// The tick of sample `index`, in whole ticks from the epoch.
    fn sample_deadline(&self, index: u64) -> Tick {
        self.epoch.saturating_add(
            (u128::from(index) * u128::from(litz_core::TICKS_PER_SEC)
                / u128::from(self.opl.native_rate())) as Tick,
        )
    }

    /// Whether the sample clock has work: a keyed channel is still in its
    /// attack or sustain, or a released envelope has not reached silence yet.
    fn playing(&self) -> bool {
        self.opl.any_active() || self.keyed.iter().any(|&keyed| keyed)
    }

    /// Start the sample clock if the chip has become audible.
    fn note_activity(&mut self, now: Tick) {
        if self.next_sample.is_none() && self.playing() {
            self.epoch = now;
            self.sample_index = 0;
            self.next_sample = Some(now);
        }
    }

    fn write_data(&mut self, value: u8, now: Tick) {
        match self.address {
            0x02 => self.timer1_preset = value,
            0x03 => self.timer2_preset = value,
            0x04 => self.write_timer_control(value, now),
            0xA0..=0xA8 => {
                let channel = usize::from(self.address - 0xA0);
                self.fnum_low[channel] = value;
            }
            0xB0..=0xB8 => {
                let channel = usize::from(self.address - 0xB0);
                self.fnum_high[channel] = value & 0x03;
                self.block[channel] = (value >> 2) & 0x07;
                self.keyed[channel] = value & 0x20 != 0;
            }
            _ => {}
        }
        self.opl.write_reg(self.address, value);
        self.note_activity(now);
    }

    /// Timer control at 0x04: bits 0/1 start timer 1/2, bits 5/6 mask their
    /// expiry into IRQ, and bit 7 resets the status flags and stops both.
    fn write_timer_control(&mut self, value: u8, now: Tick) {
        if value & 0x80 != 0 {
            self.status = 0;
            self.timer1_running = false;
            self.timer2_running = false;
            self.timer1_deadline = None;
            self.timer2_deadline = None;
        }
        self.timer1_mask = value & 0x40 != 0;
        self.timer2_mask = value & 0x20 != 0;
        let timer1 = value & 0x01 != 0;
        let timer2 = value & 0x02 != 0;
        if timer1 && !self.timer1_running {
            self.timer1_deadline = Some(now.saturating_add(timer1_period(self.timer1_preset)));
        } else if !timer1 {
            self.timer1_deadline = None;
        }
        if timer2 && !self.timer2_running {
            self.timer2_deadline = Some(now.saturating_add(timer2_period(self.timer2_preset)));
        } else if !timer2 {
            self.timer2_deadline = None;
        }
        self.timer1_running = timer1;
        self.timer2_running = timer2;
    }

    /// The status byte a read returns.
    fn status_byte(&self) -> u8 {
        self.status | STATUS_IDLE
    }

    /// The byte the chip drives onto the data pins, if it is being read.
    fn read_byte(&self) -> Option<u8> {
        if self.cs || self.rd {
            return None;
        }
        Some(if self.a0 { 0xff } else { self.status_byte() })
    }

    fn volts(&self) -> f32 {
        // Full scale is the ±4084-per-voice operator range summed over nine
        // voices; 1.65 V is the coupling bias the output sits around.
        let volts = 1.65 + self.sample as f32 / 32_768.0 * 1.65;
        volts.clamp(0.0, 3.3)
    }

    fn tone_hz(&self) -> u32 {
        let Some(channel) =
            (0..9).find(|&channel| self.keyed[channel] || !self.opl.channel_is_silent(channel))
        else {
            return 0;
        };
        let fnum = u64::from(self.fnum_low[channel]) | (u64::from(self.fnum_high[channel]) << 8);
        let shift = 20u32.saturating_sub(u32::from(self.block[channel]));
        ((fnum * u64::from(self.opl.native_rate()) + (1 << shift) / 2) >> shift) as u32
    }

    fn advance_timers(&mut self, now: Tick) {
        if let Some(at) = self.timer1_deadline
            && at <= now
        {
            self.status |= STATUS_TIMER1;
            if self.timer1_mask {
                self.status |= STATUS_IRQ;
            }
            self.timer1_deadline = None;
        }
        if let Some(at) = self.timer2_deadline
            && at <= now
        {
            self.status |= STATUS_TIMER2;
            if self.timer2_mask {
                self.status |= STATUS_IRQ;
            }
            self.timer2_deadline = None;
        }
    }
}

impl Part for Ym3812 {
    fn drive(&self, pin: PinId) -> Drive {
        if pin.0 == self.ports.audio {
            return Drive::strong(if self.sample > 0 {
                Level::High
            } else {
                Level::Low
            });
        }
        let Some(byte) = self.read_byte() else {
            return Drive::HIGH_Z;
        };
        let Some(bit) = self.ports.data.iter().position(|&data| data == pin.0) else {
            return Drive::HIGH_Z;
        };
        Drive::strong(if byte & (1 << bit) != 0 {
            Level::High
        } else {
            Level::Low
        })
    }

    fn set_pin(&mut self, pin: PinId, level: Level, now: Tick) {
        let high = level == Level::High;
        if pin.0 == self.ports.cs {
            self.cs = high;
        } else if pin.0 == self.ports.wr {
            let rising = !self.wr && high;
            self.wr = high;
            if rising && !self.cs {
                if self.a0 {
                    self.write_data(self.bus, now);
                } else {
                    self.address = self.bus;
                }
            }
        } else if pin.0 == self.ports.rd {
            self.rd = high;
        } else if pin.0 == self.ports.a0 {
            self.a0 = high;
        } else if let Some(bit) = self.ports.data.iter().position(|&data| data == pin.0) {
            if high {
                self.bus |= 1 << bit;
            } else {
                self.bus &= !(1 << bit);
            }
        }
    }

    fn next_event(&self) -> Option<Tick> {
        self.next_sample
            .into_iter()
            .chain(self.timer1_deadline)
            .chain(self.timer2_deadline)
            .min()
    }

    fn advance(&mut self, now: Tick) {
        self.advance_timers(now);
        let Some(mut at) = self.next_sample else {
            return;
        };
        while at <= now {
            let (left, right) = self.opl.render_frame();
            self.sample = (left + right) / 2;
            self.sample_index += 1;
            at = self.sample_deadline(self.sample_index);
            if !self.playing() {
                self.next_sample = None;
                self.sample = 0;
                return;
            }
        }
        self.next_sample = Some(at);
    }

    fn state(&self) -> PartState {
        PartState::Tone {
            sounding: self.playing(),
            hz: self.tone_hz(),
        }
    }

    fn analog(&self, pin: PinId) -> Option<f32> {
        (pin.0 == self.ports.audio).then(|| self.volts())
    }

    fn audio_active(&self) -> bool {
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn part() -> Ym3812 {
        Ym3812::new(
            Ports {
                audio: 0,
                a0: 1,
                cs: 2,
                data: [4, 5, 6, 7, 8, 9, 10, 11],
                rd: 12,
                wr: 13,
            },
            YM3812_CLOCK,
        )
    }

    fn set(part: &mut Ym3812, pin: u16, level: Level, now: Tick) {
        part.set_pin(PinId(pin), level, now);
    }

    /// One bus write: address latch then data, each with a `/WR` strobe.
    fn write(part: &mut Ym3812, address: u8, value: u8, now: Tick) {
        for bit in 0..8u16 {
            set(
                part,
                4 + bit,
                if address & (1 << bit) != 0 {
                    Level::High
                } else {
                    Level::Low
                },
                now,
            );
        }
        set(part, 1, Level::Low, now);
        set(part, 13, Level::High, now);
        set(part, 13, Level::Low, now);
        for bit in 0..8u16 {
            set(
                part,
                4 + bit,
                if value & (1 << bit) != 0 {
                    Level::High
                } else {
                    Level::Low
                },
                now,
            );
        }
        set(part, 1, Level::High, now);
        set(part, 13, Level::High, now);
        set(part, 13, Level::Low, now);
    }

    #[test]
    fn a_register_write_and_key_on_sound_a_440_hz_tone() {
        let mut part = part();
        write(&mut part, 0x20, 0x21, 0); // modulator mult = 1, sustaining
        write(&mut part, 0x23, 0x21, 0); // carrier mult = 1, sustaining
        write(&mut part, 0x40, 0x3f, 0); // modulator silent
        write(&mut part, 0x43, 0x00, 0); // carrier loud
        write(&mut part, 0x60, 0xf0, 0); // fast attack
        write(&mut part, 0x63, 0xf0, 0);
        write(&mut part, 0x80, 0x00, 0);
        write(&mut part, 0x83, 0x00, 0);
        write(&mut part, 0xc0, 0x00, 0); // FM, no feedback
        write(&mut part, 0xa0, 0x44, 0); // A4: fnum 0x244
        write(&mut part, 0xb0, 0x32, 0); // key-on, block 4, fnum high 2
        assert_eq!(
            part.state(),
            PartState::Tone {
                sounding: true,
                hz: 440
            }
        );
    }

    #[test]
    fn the_sample_clock_advances_and_stops_at_silence() {
        let mut part = part();
        write(&mut part, 0x43, 0x00, 0);
        write(&mut part, 0x63, 0xf0, 0);
        write(&mut part, 0x83, 0x0f, 0); // fastest release
        write(&mut part, 0xa0, 0x44, 0);
        write(&mut part, 0xb0, 0x32, 0);
        assert_eq!(
            Part::next_event(&part),
            Some(0),
            "a key-on starts the clock"
        );
        part.advance(20_000);
        assert!(part.sample != 0, "the mixer produced a sample");
        // Release and render far enough for the envelope to reach silence.
        write(&mut part, 0xb0, 0x12, 1_000_000);
        part.advance(1_100_000_000);
        assert!(
            !matches!(part.state(), PartState::Tone { sounding: true, .. }),
            "the released channel is silent"
        );
        assert_eq!(Part::next_event(&part), None);
    }

    #[test]
    fn the_status_port_reads_idle_bits_and_the_data_port_is_ff() {
        let mut part = part();
        set(&mut part, 2, Level::Low, 0); // /CS
        set(&mut part, 12, Level::Low, 0); // /RD
        set(&mut part, 1, Level::Low, 0); // A0 = status
        assert_eq!(part.read_byte(), Some(0x06));
        set(&mut part, 1, Level::High, 0);
        assert_eq!(part.read_byte(), Some(0xff));
        set(&mut part, 12, Level::High, 0);
        assert_eq!(part.read_byte(), None, "a high /RD releases the bus");
    }

    #[test]
    fn timer_1_sets_its_flag_after_its_period() {
        let mut part = part();
        write(&mut part, 0x02, 0xff, 0); // 80 µs
        write(&mut part, 0x04, 0x01, 0); // start timer 1
        part.advance(79_999);
        assert_eq!(part.status_byte() & 0x40, 0);
        part.advance(80_000);
        assert_eq!(part.status_byte() & 0x40, 0x40);
        write(&mut part, 0x04, 0x80, 100_000); // reset
        assert_eq!(part.status_byte(), 0x06);
    }

    #[test]
    fn a_data_write_drives_the_data_pins_on_a_read() {
        let mut part = part();
        set(&mut part, 2, Level::Low, 0);
        set(&mut part, 12, Level::Low, 0);
        for bit in 0..8u16 {
            assert!(part.drive(PinId(4 + bit)).is_driving(), "D{bit}");
        }
        assert_eq!(part.drive(PinId(0)).level, Level::Low, "AUDIO idle");
    }
}
