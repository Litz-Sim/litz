//! Pulse counter shared by the chips that have one: four units on the S3 and C6, eight on the
//! classic ESP32. A signal input counts on rising or falling edges and a control input modifies
//! that; high/low limits, thresholds and zero crossings raise the unit's interrupt.
//!
//! Register layout: units are packed as three 32-bit words each from offset zero, followed by
//! one counter word per unit, the interrupt bank, one status word per unit and the control
//! word at the end of the block. The block offsets move with the unit count:
//! `components/soc/esp32/register/soc/pcnt_reg.h` puts the counters at 0x60 and CTRL at 0xb0
//! for eight units, while `esp32s3`/`esp32c6` put them at 0x30 and 0x60 for four.
//!
//! CONF0 bits 0..=9 are the glitch-filter width and bit 10 its enable; bit 16 is channel 0's
//! NEG_MODE and 18 its POS_MODE, and channel 1 follows eight bits higher, with the high/low
//! control modes above those and the limit/threshold enables at 11..=15.
use crate::device::{Device, WriteEffect};
use crate::regram::RegRam;
use emu_core::ClockDomain;

/// Units, register-block offsets and the first GPIO-matrix signal for a chip's PCNT.
#[derive(Clone, Copy)]
pub struct PcntLayout {
    pub units: usize,
    pub cnt_base: u32,
    pub int_base: u32,
    pub status_base: u32,
    pub ctrl_base: u32,
    pub signal_base: u32,
    pub date: u32,
}

impl PcntLayout {
    /// S3: four units, counters at 0x30, CTRL at 0x60, PCNT_SIG_CH0_IN0 at signal 33.
    pub const S3: Self = Self {
        units: 4,
        cnt_base: 0x30,
        int_base: 0x40,
        status_base: 0x50,
        ctrl_base: 0x60,
        signal_base: 33,
        date: 0x1912_0400,
    };
    /// C6: the same block as the S3, with PCNT_SIG_CH0_IN0 at signal 101.
    pub const C6: Self = Self {
        signal_base: 101,
        date: 0x1907_2601,
        ..Self::S3
    };
    /// Classic ESP32: eight units, counters at 0x60, CTRL at 0xb0, signal 39.
    pub const CLASSIC: Self = Self {
        units: 8,
        cnt_base: 0x60,
        int_base: 0x80,
        status_base: 0x90,
        ctrl_base: 0xb0,
        signal_base: 39,
        date: 0x1412_2600,
    };
}

#[derive(Clone, Copy)]
struct PendingEdge {
    delta: i32,
    due: u64,
}

pub struct Pcnt {
    layout: PcntLayout,
    pub conf: [[u32; 3]; 8],
    pub cnt: [i16; 8],
    pub status: [u32; 8],
    pub int_raw: u32,
    pub int_ena: u32,
    pub ctrl: u32,
    ram: RegRam,
    pub events: u64,
    /// APB ticks since power-on, the time base of the glitch filter.
    pub now: u64,
    pending: [[Option<PendingEdge>; 2]; 8],
}

impl Default for Pcnt {
    fn default() -> Self {
        Self::new()
    }
}

impl Pcnt {
    /// The four-unit block, which the S3 uses.
    pub fn new() -> Self {
        Self::with_layout(PcntLayout::S3)
    }

    pub fn with_layout(layout: PcntLayout) -> Self {
        Pcnt {
            layout,
            conf: [[0; 3]; 8],
            cnt: [0; 8],
            status: [0; 8],
            int_raw: 0,
            int_ena: 0,
            ctrl: 0,
            ram: RegRam::new(),
            events: 0,
            now: 0,
            pending: [[None; 2]; 8],
        }
    }

    pub fn units(&self) -> usize {
        self.layout.units
    }

    pub fn irq(&self) -> bool {
        self.int_raw & self.int_ena != 0
    }

    pub fn read(&self, off: u32) -> u32 {
        let l = self.layout;
        if off < l.units as u32 * 12 {
            return self.conf[(off / 12) as usize][((off % 12) / 4) as usize];
        }
        if (l.cnt_base..l.cnt_base + l.units as u32 * 4).contains(&off) {
            return self.cnt[((off - l.cnt_base) / 4) as usize] as u16 as u32;
        }
        match off {
            o if o == l.int_base => self.int_raw,
            o if o == l.int_base + 4 => self.int_raw & self.int_ena,
            o if o == l.int_base + 8 => self.int_ena,
            o if (l.status_base..l.status_base + l.units as u32 * 4).contains(&o) => {
                self.status[((o - l.status_base) / 4) as usize]
            }
            o if o == l.ctrl_base => self.ctrl,
            0xfc => l.date,
            _ => self.ram.read(off),
        }
    }

    pub fn write(&mut self, off: u32, v: u32) {
        let l = self.layout;
        if off < l.units as u32 * 12 {
            let u = (off / 12) as usize;
            self.conf[u][((off % 12) / 4) as usize] = v;
            return;
        }
        if (l.cnt_base..l.cnt_base + l.units as u32 * 4).contains(&off) {
            self.ram.write(off, v);
            return;
        }
        match off {
            o if o == l.int_base + 8 => self.int_ena = v,
            o if o == l.int_base + 12 => self.int_raw &= !v,
            // CNT_RST is a write-one pulse, not a held bit; only the pause bits (1,3,..)
            // and CLK_EN persist, so a firmware that resets a counter and keeps counting
            // is not left disabled.
            o if o == l.ctrl_base => {
                let pause = ((1u32 << (2 * l.units)) - 1) & 0xaaaa;
                self.ctrl = v & (pause | (1 << 16));
                for u in 0..l.units {
                    if v & (1 << (2 * u)) != 0 {
                        self.cnt[u] = 0;
                        self.pending[u] = [None; 2];
                    }
                }
            }
            _ => self.ram.write(off, v),
        }
    }

    /// Advance the glitch-filter clock in APB ticks and release any edge that has stayed
    /// stable for the configured width.
    pub fn advance(&mut self, ticks: u64) {
        self.now = self.now.saturating_add(ticks);
        self.fire_due();
    }

    fn fire_due(&mut self) {
        for u in 0..self.layout.units {
            for ch in 0..2 {
                if let Some(p) = self.pending[u][ch] {
                    if p.due <= self.now {
                        self.pending[u][ch] = None;
                        self.count(u, p.delta);
                    }
                }
            }
        }
    }

    /// A GPIO input changed: `sig(idx)` gives the level of matrix input signal `idx`
    /// (`None` = not routed).
    pub fn gpio_edge(&mut self, pin: u8, level: bool, sig: &dyn Fn(u32) -> Option<(u8, bool)>) {
        // Edges queued during one device tick all arrive at that tick's time.
        self.fire_due();
        let base = self.layout.signal_base;
        for u in 0..self.layout.units {
            if self.ctrl & (1 << (2 * u)) != 0 || self.ctrl & (1 << (2 * u + 1)) != 0 {
                continue;
            } // reset held / paused
            let conf0 = self.conf[u][0];
            for ch in 0..2u32 {
                let Some((sp, _)) = sig(base + 4 * u as u32 + ch) else {
                    continue;
                };
                if sp != pin {
                    continue;
                }
                let sh = 16 + 8 * ch;
                let mode = if level {
                    (conf0 >> (sh + 2)) & 3
                } else {
                    (conf0 >> sh) & 3
                }; // pos_mode / neg_mode
                let mut delta: i32 = match mode {
                    1 => 1,
                    2 => -1,
                    _ => 0,
                };
                if delta != 0 {
                    let ctrl_level = sig(base + 2 + 4 * u as u32 + ch).is_none_or(|(_, l)| l);
                    let cm = if ctrl_level {
                        (conf0 >> (sh + 4)) & 3
                    } else {
                        (conf0 >> (sh + 6)) & 3
                    }; // hctrl / lctrl
                    match cm {
                        1 => delta = -delta,
                        2 => delta = 0,
                        _ => {}
                    }
                }
                // The filter sees every transition, even one this mode would ignore: an
                // opposite edge inside the window means the held edge was a glitch.
                self.edge(u, ch as usize, delta);
            }
        }
    }

    /// Apply an edge immediately, or hold it until it has survived the glitch window.
    /// Two opposite edges inside one window are one short pulse and neither counts.
    fn edge(&mut self, u: usize, ch: usize, delta: i32) {
        let conf0 = self.conf[u][0];
        let width = (conf0 & 0x3ff) as u64;
        if conf0 & (1 << 10) == 0 || width == 0 {
            if delta != 0 {
                self.count(u, delta);
            }
            return;
        }
        if let Some(p) = self.pending[u][ch] {
            if self.now < p.due {
                self.pending[u][ch] = None;
                return;
            }
        }
        if delta != 0 {
            self.pending[u][ch] = Some(PendingEdge {
                delta,
                due: self.now.saturating_add(width),
            });
        }
    }

    fn count(&mut self, u: usize, delta: i32) {
        let conf0 = self.conf[u][0];
        let conf1 = self.conf[u][1];
        let conf2 = self.conf[u][2];
        let old = self.cnt[u] as i32;
        let mut new = old + delta;
        let mut ev = 0u32;
        if conf0 & (1 << 12) != 0 && new >= (conf2 & 0xffff) as i16 as i32 {
            ev |= 1 << 5;
            new = 0;
        } // h_lim
        if conf0 & (1 << 13) != 0 && new <= (conf2 >> 16) as i16 as i32 {
            ev |= 1 << 4;
            new = 0;
        } // l_lim
        if conf0 & (1 << 14) != 0 && new == (conf1 & 0xffff) as i16 as i32 {
            ev |= 1 << 3;
        } // thres0
        if conf0 & (1 << 15) != 0 && new == (conf1 >> 16) as i16 as i32 {
            ev |= 1 << 2;
        } // thres1
          // STATUS bits 0..=1 are CNT_MODE: 0 positive-to-zero, 1 negative-to-zero; bit 6 is
          // ZERO_LAT. Keep each latched event separate from the mode field.
        if conf0 & (1 << 11) != 0 && new == 0 && old != 0 {
            ev |= 1 << 6;
            ev |= if delta > 0 { 0 } else { 1 };
        }
        self.cnt[u] = new as i16;
        self.events += 1;
        if ev != 0 {
            self.status[u] = ev;
            self.int_raw |= 1 << u;
        }
    }
}

impl Device for Pcnt {
    fn read(&mut self, off: u32) -> u32 {
        Pcnt::read(self, off)
    }
    fn write(&mut self, off: u32, v: u32) -> WriteEffect {
        Pcnt::write(self, off, v);
        WriteEffect::NONE
    }
    fn irq_sources(&self) -> u64 {
        self.irq() as u64
    }
    /// The glitch filter counts APB ticks, so the dispatch loop hands the unit that clock.
    fn clock(&self) -> Option<ClockDomain> {
        Some(ClockDomain::Apb)
    }
    fn tick(&mut self, ticks: u64) {
        self.advance(ticks);
    }
}
