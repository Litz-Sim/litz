//! YMF262 (OPL3) and YM2413 (OPLL) translated from `ymfm_opl`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::needless_range_loop,
    clippy::too_many_arguments
)]

use super::fm::{
    EnvelopeState, FmEngine, FmRegisters, OpDataCache, RHYTHM_CHANNEL, WAVEFORM_LENGTH,
    abs_sin_attenuation, bit, bitfield, clamp_i32, effective_rate, op_list,
};

#[inline]
fn opl_key_scale_atten(block: u32, fnum_4msb: u32) -> u32 {
    const FNUM_TO_ATTEN: [u8; 16] = [0, 24, 32, 37, 40, 43, 45, 47, 48, 50, 51, 52, 53, 54, 55, 56];
    let result = i32::from(FNUM_TO_ATTEN[(fnum_4msb & 15) as usize]) - 8 * ((block & 7) as i32 ^ 7);
    result.max(0) as u32
}

fn opl_clock_noise_and_lfo(
    noise_lfsr: &mut u32,
    lfo_am_counter: &mut u16,
    lfo_pm_counter: &mut u16,
    lfo_am: &mut u8,
    am_depth: u32,
    pm_depth: u32,
) -> i32 {
    *noise_lfsr <<= 1;
    *noise_lfsr |= bit(*noise_lfsr, 23) ^ bit(*noise_lfsr, 9) ^ bit(*noise_lfsr, 8) ^ bit(*noise_lfsr, 1);

    let am_counter = u32::from(*lfo_am_counter);
    *lfo_am_counter = lfo_am_counter.wrapping_add(1);
    if am_counter >= 210 * 64 - 1 {
        *lfo_am_counter = 0;
    }

    let shift = 9 - 2 * am_depth;
    let tri = if am_counter < 105 * 64 {
        am_counter
    } else {
        210 * 64 + 63 - am_counter
    };
    *lfo_am = (tri >> shift) as u8;

    let pm_counter = u32::from(*lfo_pm_counter);
    *lfo_pm_counter = lfo_pm_counter.wrapping_add(1);
    const PM_SCALE: [i8; 8] = [8, 4, 0, -4, -8, -4, 0, 4];
    i32::from(PM_SCALE[bitfield(pm_counter, 10, 3) as usize]) >> (pm_depth ^ 1)
}

#[inline]
fn opl_compute_phase_step(block_freq: u32, multiple: u32, lfo_raw_pm: i32) -> u32 {
    let mut fnum = bitfield(block_freq, 0, 10) << 2;
    let pm_delta = (lfo_raw_pm * (bitfield(block_freq, 7, 3) as i32)) >> 1;
    fnum = ((fnum as i32).wrapping_add(pm_delta) as u32) & 0xfff;
    let block = bitfield(block_freq, 10, 3);
    let phase_step = (fnum << block) >> 2;
    (phase_step * multiple) >> 1
}

// ---------------------------------------------------------------------------
// YMF262 (OPL3)
// ---------------------------------------------------------------------------

pub(crate) struct Opl3Registers {
    lfo_am_counter: u16,
    lfo_pm_counter: u16,
    noise_lfsr: u32,
    lfo_am: u8,
    regdata: [u8; 0x200],
    waveform: [[u16; WAVEFORM_LENGTH]; 8],
}

impl Opl3Registers {
    pub(crate) fn new() -> Self {
        let mut waveform = [[0u16; WAVEFORM_LENGTH]; 8];
        for index in 0..WAVEFORM_LENGTH {
            waveform[0][index] = abs_sin_attenuation(index as u32) | ((bit(index as u32, 9) as u16) << 15);
        }
        let zeroval = waveform[0][0];
        for index in 0..WAVEFORM_LENGTH {
            let idx = index as u32;
            waveform[1][index] = if bit(idx, 9) != 0 { zeroval } else { waveform[0][index] };
            waveform[2][index] = waveform[0][index] & 0x7fff;
            waveform[3][index] = if bit(idx, 8) != 0 { zeroval } else { waveform[0][index] & 0x7fff };
            waveform[4][index] = if bit(idx, 9) != 0 { zeroval } else { waveform[0][(index * 2) & 0x3ff] };
            waveform[5][index] = if bit(idx, 9) != 0 { zeroval } else { waveform[0][(index * 2) & 0x1ff] };
            waveform[6][index] = (bit(idx, 9) as u16) << 15;
            waveform[7][index] = ((if bit(idx, 9) != 0 { idx ^ 0x13ff } else { idx }) << 3) as u16;
        }

        Self {
            lfo_am_counter: 0,
            lfo_pm_counter: 0,
            noise_lfsr: 1,
            lfo_am: 0,
            regdata: [0; 0x200],
            waveform,
        }
    }

    #[inline]
    fn byte(&self, offset: u32, start: u32, count: u32, extra: u32) -> u32 {
        bitfield(u32::from(self.regdata[(offset + extra) as usize]), start, count)
    }

    #[inline]
    fn word(&self, off1: u32, s1: u32, c1: u32, off2: u32, s2: u32, c2: u32, extra: u32) -> u32 {
        (self.byte(off1, s1, c1, extra) << c2) | self.byte(off2, s2, c2, extra)
    }

    fn note_select(&self) -> u32 { self.byte(0x08, 6, 1, 0) }
    fn lfo_am_depth(&self) -> u32 { self.byte(0xbd, 7, 1, 0) }
    fn lfo_pm_depth(&self) -> u32 { self.byte(0xbd, 6, 1, 0) }
    pub(crate) fn newflag(&self) -> bool { self.byte(0x105, 0, 1, 0) != 0 }
    fn fourop_enable(&self) -> u32 { self.byte(0x104, 0, 6, 0) }

    fn ch_block_freq(&self, choffs: u32) -> u32 { self.word(0xb0, 0, 5, 0xa0, 0, 8, choffs) }

    fn op_lfo_pm_enable(&self, opoffs: u32) -> bool { self.byte(0x20, 6, 1, opoffs) != 0 }
    fn op_eg_sustain(&self, opoffs: u32) -> bool { self.byte(0x20, 5, 1, opoffs) != 0 }
    fn op_ksr(&self, opoffs: u32) -> u32 { self.byte(0x20, 4, 1, opoffs) }
    fn op_multiple(&self, opoffs: u32) -> u32 { self.byte(0x20, 0, 4, opoffs) }
    fn op_ksl(&self, opoffs: u32) -> u32 {
        let temp = self.byte(0x40, 6, 2, opoffs);
        bit(temp, 1) | (bit(temp, 0) << 1)
    }
    fn op_total_level(&self, opoffs: u32) -> u32 { self.byte(0x40, 0, 6, opoffs) }
    fn op_attack_rate(&self, opoffs: u32) -> u32 { self.byte(0x60, 4, 4, opoffs) }
    fn op_decay_rate(&self, opoffs: u32) -> u32 { self.byte(0x60, 0, 4, opoffs) }
    fn op_sustain_level(&self, opoffs: u32) -> u32 { self.byte(0x80, 4, 4, opoffs) }
    fn op_release_rate(&self, opoffs: u32) -> u32 { self.byte(0x80, 0, 4, opoffs) }
    fn op_waveform(&self, opoffs: u32) -> usize {
        self.byte(0xe0, 0, if self.newflag() { 3 } else { 2 }, opoffs) as usize
    }
}

impl FmRegisters for Opl3Registers {
    const OUTPUTS: usize = 4;
    const CHANNELS: usize = 18;
    const ALL_CHANNELS: u32 = (1 << 18) - 1;
    const OPERATORS: usize = 36;
    const DEFAULT_PRESCALE: u32 = 8;
    const EG_CLOCK_DIVIDER: u32 = 1;
    const DYNAMIC_OPS: bool = true;

    fn reset(&mut self) {
        self.regdata.fill(0);
        self.lfo_am_counter = 0;
        self.lfo_pm_counter = 0;
        self.noise_lfsr = 1;
        self.lfo_am = 0;
    }

    fn channel_offset(chnum: usize) -> u32 {
        ((chnum % 9) + 0x100 * (chnum / 9)) as u32
    }

    fn operator_offset(opnum: usize) -> u32 {
        ((opnum % 18) + 2 * ((opnum % 18) / 6) + 0x100 * (opnum / 18)) as u32
    }

    fn operator_map(&self, dest: &mut [u32]) {
        let fourop = self.fourop_enable();
        let empty = op_list(0xff, 0xff, 0xff, 0xff);
        dest[0] = if bit(fourop, 0) != 0 { op_list(0, 3, 6, 9) } else { op_list(0, 3, 0xff, 0xff) };
        dest[1] = if bit(fourop, 1) != 0 { op_list(1, 4, 7, 10) } else { op_list(1, 4, 0xff, 0xff) };
        dest[2] = if bit(fourop, 2) != 0 { op_list(2, 5, 8, 11) } else { op_list(2, 5, 0xff, 0xff) };
        dest[3] = if bit(fourop, 0) != 0 { empty } else { op_list(6, 9, 0xff, 0xff) };
        dest[4] = if bit(fourop, 1) != 0 { empty } else { op_list(7, 10, 0xff, 0xff) };
        dest[5] = if bit(fourop, 2) != 0 { empty } else { op_list(8, 11, 0xff, 0xff) };
        dest[6] = op_list(12, 15, 0xff, 0xff);
        dest[7] = op_list(13, 16, 0xff, 0xff);
        dest[8] = op_list(14, 17, 0xff, 0xff);

        dest[9] = if bit(fourop, 3) != 0 { op_list(18, 21, 24, 27) } else { op_list(18, 21, 0xff, 0xff) };
        dest[10] = if bit(fourop, 4) != 0 { op_list(19, 22, 25, 28) } else { op_list(19, 22, 0xff, 0xff) };
        dest[11] = if bit(fourop, 5) != 0 { op_list(20, 23, 26, 29) } else { op_list(20, 23, 0xff, 0xff) };
        dest[12] = if bit(fourop, 3) != 0 { empty } else { op_list(24, 27, 0xff, 0xff) };
        dest[13] = if bit(fourop, 4) != 0 { empty } else { op_list(25, 28, 0xff, 0xff) };
        dest[14] = if bit(fourop, 5) != 0 { empty } else { op_list(26, 29, 0xff, 0xff) };
        dest[15] = op_list(30, 33, 0xff, 0xff);
        dest[16] = op_list(31, 34, 0xff, 0xff);
        dest[17] = op_list(32, 35, 0xff, 0xff);
    }

    fn write(&mut self, index: u16, data: u8) -> Option<(u32, u32)> {
        if index == 0x04 && (data & 0x80) != 0 {
            self.regdata[index as usize] |= 0x80;
        } else {
            self.regdata[index as usize] = data;
        }

        if index == 0xbd {
            let opmask = if bit(u32::from(data), 5) != 0 { bitfield(u32::from(data), 0, 5) } else { 0 };
            return Some((RHYTHM_CHANNEL, opmask));
        }
        if (index & 0xf0) == 0xb0 {
            let mut channel = u32::from(index & 0x0f);
            if channel < 9 {
                channel += 9 * bit(u32::from(index), 8);
                let opmask = if bit(u32::from(data), 5) != 0 { 15 } else { 0 };
                return Some((channel, opmask));
            }
        }
        None
    }

    fn clock_noise_and_lfo(&mut self) -> i32 {
        let am_d = self.lfo_am_depth();
        let pm_d = self.lfo_pm_depth();
        opl_clock_noise_and_lfo(
            &mut self.noise_lfsr,
            &mut self.lfo_am_counter,
            &mut self.lfo_pm_counter,
            &mut self.lfo_am,
            am_d,
            pm_d,
        )
    }

    fn lfo_am_offset(&self, _choffs: u32) -> u32 { u32::from(self.lfo_am) }
    fn noise_state(&self) -> u32 { self.noise_lfsr >> 23 }
    fn rhythm_enable(&self) -> bool { self.byte(0xbd, 5, 1, 0) != 0 }
    fn waveform_sample(&self, wf: usize, index: usize) -> u16 { self.waveform[wf & 7][index] }

    fn cache_operator_data(&mut self, choffs: u32, opoffs: u32, cache: &mut OpDataCache) {
        cache.waveform_index = self.op_waveform(opoffs);
        let block_freq = self.ch_block_freq(choffs);
        cache.block_freq = block_freq;
        let keycode = (bitfield(block_freq, 10, 3) << 1) | bit(block_freq, 9 - self.note_select());
        cache.detune = 0;

        let multiple = self.op_multiple(opoffs);
        let mult_x2 = ((multiple & 0xe) | bit(0xc2aa, multiple)) * 2;
        cache.multiple = if mult_x2 == 0 { 1 } else { mult_x2 };

        if !self.op_lfo_pm_enable(opoffs) {
            cache.phase_step = self.compute_phase_step(choffs, opoffs, cache, 0);
        } else {
            cache.phase_step = OpDataCache::PHASE_STEP_DYNAMIC;
        }

        cache.total_level = self.op_total_level(opoffs) << 3;
        let ksl = self.op_ksl(opoffs);
        if ksl != 0 {
            cache.total_level += opl_key_scale_atten(bitfield(block_freq, 10, 3), bitfield(block_freq, 6, 4)) << ksl;
        }

        let mut sus = self.op_sustain_level(opoffs);
        sus |= (sus + 1) & 0x10;
        cache.eg_sustain = sus << 5;

        let ksrval = keycode >> (2 * (self.op_ksr(opoffs) ^ 1));
        cache.eg_rate[EnvelopeState::Attack as usize] = effective_rate(self.op_attack_rate(opoffs) * 4, ksrval);
        cache.eg_rate[EnvelopeState::Decay as usize] = effective_rate(self.op_decay_rate(opoffs) * 4, ksrval);
        cache.eg_rate[EnvelopeState::Sustain as usize] = if self.op_eg_sustain(opoffs) {
            0
        } else {
            effective_rate(self.op_release_rate(opoffs) * 4, ksrval)
        };
        cache.eg_rate[EnvelopeState::Release as usize] = effective_rate(self.op_release_rate(opoffs) * 4, ksrval);
        cache.eg_rate[EnvelopeState::Depress as usize] = 0x3f;
    }

    fn compute_phase_step(&self, _choffs: u32, opoffs: u32, cache: &OpDataCache, lfo_raw_pm: i32) -> u32 {
        let pm = if self.op_lfo_pm_enable(opoffs) { lfo_raw_pm } else { 0 };
        opl_compute_phase_step(cache.block_freq, cache.multiple, pm)
    }

    fn op_lfo_am_enable(&self, opoffs: u32) -> bool { self.byte(0x20, 7, 1, opoffs) != 0 }

    fn ch_output_any(&self, choffs: u32) -> u32 {
        if self.newflag() { self.byte(0xc0 + choffs, 4, 4, 0) } else { 1 }
    }
    fn ch_output_0(&self, choffs: u32) -> bool {
        if self.newflag() { self.byte(0xc0 + choffs, 4, 1, 0) != 0 } else { true }
    }
    fn ch_output_1(&self, choffs: u32) -> bool {
        if self.newflag() { self.byte(0xc0 + choffs, 5, 1, 0) != 0 } else { true }
    }
    fn ch_output_2(&self, choffs: u32) -> bool {
        if self.newflag() { self.byte(0xc0 + choffs, 6, 1, 0) != 0 } else { false }
    }
    fn ch_output_3(&self, choffs: u32) -> bool {
        if self.newflag() { self.byte(0xc0 + choffs, 7, 1, 0) != 0 } else { false }
    }
    fn ch_feedback(&self, choffs: u32) -> u32 { self.byte(0xc0, 1, 3, choffs) }
    fn ch_algorithm(&self, choffs: u32) -> u32 {
        self.byte(0xc0, 0, 1, choffs) | 8 | (self.byte(0xc3, 0, 1, choffs) << 1)
    }
}

pub(crate) struct Ymf262 {
    clock: u32,
    address: u16,
    fm: FmEngine<Opl3Registers>,
}

impl Ymf262 {
    pub(crate) fn new(clock: u32) -> Self {
        Self {
            clock,
            address: 0,
            fm: FmEngine::new(Opl3Registers::new()),
        }
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.fm.sample_rate(self.clock)
    }

    pub(crate) fn reset(&mut self) {
        self.fm.reset();
        self.address = 0;
    }

    pub(crate) fn write(&mut self, offset: u32, data: u8) {
        match offset & 3 {
            0 => self.address = u16::from(data),
            2 => {
                self.address = u16::from(data) | 0x100;
                if !self.fm.regs.newflag() && self.address != 0x105 {
                    self.address &= 0xff;
                }
            }
            _ => self.fm.write(self.address, data),
        }
    }

    pub(crate) fn generate(&mut self, output: &mut [i32]) {
        self.fm.clock(Opl3Registers::ALL_CHANNELS);
        let mut out = [0i32; 4];
        self.fm.output(&mut out, 0, 32_767, Opl3Registers::ALL_CHANNELS);
        for (dst, src) in output.iter_mut().zip(out) {
            *dst = clamp_i32(src, -32_768, 32_767);
        }
    }
}

// ---------------------------------------------------------------------------
// YM2413 (OPLL)
// ---------------------------------------------------------------------------

#[rustfmt::skip]
const YM2413_DEFAULT_INSTRUMENTS: [u8; 0x90] = [
    0x71, 0x61, 0x1E, 0x17, 0xEF, 0x7F, 0x00, 0x17,
    0x13, 0x41, 0x1A, 0x0D, 0xF8, 0xF7, 0x23, 0x13,
    0x13, 0x01, 0x99, 0x00, 0xF2, 0xC4, 0x11, 0x23,
    0x31, 0x61, 0x0E, 0x07, 0x98, 0x64, 0x70, 0x27,
    0x22, 0x21, 0x1E, 0x06, 0xBF, 0x76, 0x00, 0x28,
    0x31, 0x22, 0x16, 0x05, 0xE0, 0x71, 0x0F, 0x18,
    0x21, 0x61, 0x1D, 0x07, 0x82, 0x8F, 0x10, 0x07,
    0x23, 0x21, 0x2D, 0x14, 0xFF, 0x7F, 0x00, 0x07,
    0x41, 0x61, 0x1B, 0x06, 0x64, 0x65, 0x10, 0x17,
    0x61, 0x61, 0x0B, 0x18, 0x85, 0xFF, 0x81, 0x07,
    0x13, 0x01, 0x83, 0x11, 0xFA, 0xE4, 0x10, 0x04,
    0x17, 0x81, 0x23, 0x07, 0xF8, 0xF8, 0x22, 0x12,
    0x61, 0x50, 0x0C, 0x05, 0xF2, 0xF5, 0x29, 0x42,
    0x01, 0x01, 0x54, 0x03, 0xC3, 0x92, 0x03, 0x02,
    0x41, 0x41, 0x89, 0x03, 0xF1, 0xE5, 0x11, 0x13,
    0x01, 0x01, 0x18, 0x0F, 0xDF, 0xF8, 0x6A, 0x6D,
    0x01, 0x01, 0x00, 0x00, 0xC8, 0xD8, 0xA7, 0x48,
    0x05, 0x01, 0x00, 0x00, 0xF8, 0xAA, 0x59, 0x55,
];

pub(crate) struct OpllRegisters {
    lfo_am_counter: u16,
    lfo_pm_counter: u16,
    noise_lfsr: u32,
    lfo_am: u8,
    regdata: [u8; 0x40],
    instdata: [u8; 0x90],
    chinst_base: [usize; 9],
    opinst_base: [usize; 18],
    waveform: [[u16; WAVEFORM_LENGTH]; 2],
}

impl OpllRegisters {
    pub(crate) fn new() -> Self {
        let mut waveform = [[0u16; WAVEFORM_LENGTH]; 2];
        for index in 0..WAVEFORM_LENGTH {
            waveform[0][index] = abs_sin_attenuation(index as u32) | ((bit(index as u32, 9) as u16) << 15);
        }
        let zeroval = waveform[0][0];
        for index in 0..WAVEFORM_LENGTH {
            waveform[1][index] = if bit(index as u32, 9) != 0 { zeroval } else { waveform[0][index] };
        }
        let mut opinst_base = [0usize; 18];
        for (op, slot) in opinst_base.iter_mut().enumerate() {
            *slot = op & 1;
        }
        Self {
            lfo_am_counter: 0,
            lfo_pm_counter: 0,
            noise_lfsr: 1,
            lfo_am: 0,
            regdata: [0; 0x40],
            instdata: YM2413_DEFAULT_INSTRUMENTS,
            chinst_base: [0; 9],
            opinst_base,
            waveform,
        }
    }

    #[inline]
    fn byte(&self, offset: u32, start: u32, count: u32, extra: u32) -> u32 {
        bitfield(u32::from(self.regdata[(offset + extra) as usize]), start, count)
    }

    #[inline]
    fn word(&self, off1: u32, s1: u32, c1: u32, off2: u32, s2: u32, c2: u32, extra: u32) -> u32 {
        (self.byte(off1, s1, c1, extra) << c2) | self.byte(off2, s2, c2, extra)
    }

    #[inline]
    fn instchbyte(&self, offset: u32, start: u32, count: u32, choffs: u32) -> u32 {
        let base = self.chinst_base[choffs as usize];
        let val = if base >= 0x100 {
            self.instdata[(base - 0x100) + offset as usize]
        } else {
            self.regdata[base + offset as usize]
        };
        bitfield(u32::from(val), start, count)
    }

    #[inline]
    fn instopbyte(&self, offset: u32, start: u32, count: u32, opoffs: u32) -> u32 {
        let base = self.opinst_base[opoffs as usize];
        let val = if base >= 0x100 {
            self.instdata[(base - 0x100) + offset as usize]
        } else {
            self.regdata[base + offset as usize]
        };
        bitfield(u32::from(val), start, count)
    }

    fn is_rhythm(&self, choffs: u32) -> bool { self.rhythm_enable() && choffs >= 6 }
    fn ch_block_freq(&self, choffs: u32) -> u32 { self.word(0x20, 0, 4, 0x10, 0, 8, choffs) }
    fn ch_sustain(&self, choffs: u32) -> bool { self.byte(0x20, 5, 1, choffs) != 0 }
    fn ch_total_level(&self, choffs: u32) -> u32 { self.instchbyte(0x02, 0, 6, choffs) }
    fn ch_instrument(&self, choffs: u32) -> u32 { self.byte(0x30, 4, 4, choffs) }

    fn op_lfo_pm_enable(&self, opoffs: u32) -> bool { self.instopbyte(0x00, 6, 1, opoffs) != 0 }
    fn op_eg_sustain(&self, opoffs: u32) -> bool { self.instopbyte(0x00, 5, 1, opoffs) != 0 }
    fn op_ksr(&self, opoffs: u32) -> u32 { self.instopbyte(0x00, 4, 1, opoffs) }
    fn op_multiple(&self, opoffs: u32) -> u32 { self.instopbyte(0x00, 0, 4, opoffs) }
    fn op_ksl(&self, opoffs: u32) -> u32 { self.instopbyte(0x02, 6, 2, opoffs) }
    fn op_waveform(&self, opoffs: u32) -> usize {
        self.instchbyte(0x03, 3 + bit(opoffs, 0), 1, opoffs >> 1) as usize
    }
    fn op_attack_rate(&self, opoffs: u32) -> u32 { self.instopbyte(0x04, 4, 4, opoffs) }
    fn op_decay_rate(&self, opoffs: u32) -> u32 { self.instopbyte(0x04, 0, 4, opoffs) }
    fn op_sustain_level(&self, opoffs: u32) -> u32 { self.instopbyte(0x06, 4, 4, opoffs) }
    fn op_release_rate(&self, opoffs: u32) -> u32 { self.instopbyte(0x06, 0, 4, opoffs) }
    fn op_volume(&self, opoffs: u32) -> u32 {
        self.byte(0x30, 4 * bit(!opoffs, 0), 4, opoffs >> 1)
    }
}

impl FmRegisters for OpllRegisters {
    const OUTPUTS: usize = 2;
    const CHANNELS: usize = 9;
    const ALL_CHANNELS: u32 = (1 << 9) - 1;
    const OPERATORS: usize = 18;
    const DEFAULT_PRESCALE: u32 = 4;
    const EG_CLOCK_DIVIDER: u32 = 1;
    const EG_HAS_DEPRESS: bool = true;
    const MODULATOR_DELAY: bool = true;

    fn reset(&mut self) {
        self.regdata.fill(0);
        self.lfo_am_counter = 0;
        self.lfo_pm_counter = 0;
        self.noise_lfsr = 1;
        self.lfo_am = 0;
    }

    fn channel_offset(chnum: usize) -> u32 { chnum as u32 }
    fn operator_offset(opnum: usize) -> u32 { opnum as u32 }

    fn operator_map(&self, dest: &mut [u32]) {
        const FIXED: [u32; 9] = [
            op_list(0, 1, 0xff, 0xff),
            op_list(2, 3, 0xff, 0xff),
            op_list(4, 5, 0xff, 0xff),
            op_list(6, 7, 0xff, 0xff),
            op_list(8, 9, 0xff, 0xff),
            op_list(10, 11, 0xff, 0xff),
            op_list(12, 13, 0xff, 0xff),
            op_list(14, 15, 0xff, 0xff),
            op_list(16, 17, 0xff, 0xff),
        ];
        dest[..9].copy_from_slice(&FIXED);
    }

    fn write(&mut self, index: u16, data: u8) -> Option<(u32, u32)> {
        if (index as usize) >= self.regdata.len() {
            return None;
        }
        self.regdata[index as usize] = data;
        if index == 0x0e {
            let opmask = if bit(u32::from(data), 5) != 0 { bitfield(u32::from(data), 0, 5) } else { 0 };
            return Some((RHYTHM_CHANNEL, opmask));
        }
        if (index & 0xf0) == 0x20 {
            let channel = u32::from(index & 0x0f);
            if channel < 9 {
                let opmask = if bit(u32::from(data), 4) != 0 { 3 } else { 0 };
                return Some((channel, opmask));
            }
        }
        None
    }

    fn clock_noise_and_lfo(&mut self) -> i32 {
        opl_clock_noise_and_lfo(
            &mut self.noise_lfsr,
            &mut self.lfo_am_counter,
            &mut self.lfo_pm_counter,
            &mut self.lfo_am,
            1,
            1,
        )
    }

    fn lfo_am_offset(&self, _choffs: u32) -> u32 { u32::from(self.lfo_am) }
    fn noise_state(&self) -> u32 { self.noise_lfsr >> 23 }
    fn rhythm_enable(&self) -> bool { self.byte(0x0e, 5, 1, 0) != 0 }
    fn waveform_sample(&self, wf: usize, index: usize) -> u16 { self.waveform[wf & 1][index] }

    fn cache_operator_data(&mut self, choffs: u32, opoffs: u32, cache: &mut OpDataCache) {
        let instrument = self.ch_instrument(choffs);
        let ch_base = if self.rhythm_enable() && choffs >= 6 {
            0x100 + 8 * (15 + (choffs as usize - 6))
        } else if instrument == 0 {
            0
        } else {
            0x100 + 8 * (instrument as usize - 1)
        };
        self.chinst_base[choffs as usize] = ch_base;
        self.opinst_base[opoffs as usize] = ch_base + (opoffs as usize & 1);

        cache.waveform_index = self.op_waveform(opoffs);
        let block_freq = self.ch_block_freq(choffs);
        cache.block_freq = block_freq;
        let keycode = bitfield(block_freq, 8, 4);
        cache.detune = 0;

        let multiple = self.op_multiple(opoffs);
        let mult_x2 = ((multiple & 0xe) | bit(0xc2aa, multiple)) * 2;
        cache.multiple = if mult_x2 == 0 { 1 } else { mult_x2 };

        if !self.op_lfo_pm_enable(opoffs) {
            cache.phase_step = self.compute_phase_step(choffs, opoffs, cache, 0);
        } else {
            cache.phase_step = OpDataCache::PHASE_STEP_DYNAMIC;
        }

        if bit(opoffs, 0) == 1 || (self.rhythm_enable() && choffs >= 7) {
            cache.total_level = self.op_volume(opoffs) * 4;
        } else {
            cache.total_level = self.ch_total_level(choffs);
        }
        cache.total_level <<= 3;

        let ksl = self.op_ksl(opoffs);
        if ksl != 0 {
            cache.total_level += opl_key_scale_atten(bitfield(block_freq, 9, 3), bitfield(block_freq, 5, 4)) << ksl;
        }

        let mut sus = self.op_sustain_level(opoffs);
        sus |= (sus + 1) & 0x10;
        cache.eg_sustain = sus << 5;

        const DP: u8 = 12 * 4;
        const RR: u8 = 7 * 4;
        const RS: u8 = 5 * 4;

        let ksrval = keycode >> (2 * (self.op_ksr(opoffs) ^ 1));
        cache.eg_rate[EnvelopeState::Depress as usize] = DP;
        cache.eg_rate[EnvelopeState::Attack as usize] = effective_rate(self.op_attack_rate(opoffs) * 4, ksrval);
        cache.eg_rate[EnvelopeState::Decay as usize] = effective_rate(self.op_decay_rate(opoffs) * 4, ksrval);
        if self.op_eg_sustain(opoffs) {
            cache.eg_rate[EnvelopeState::Sustain as usize] = 0;
            cache.eg_rate[EnvelopeState::Release as usize] = if self.ch_sustain(choffs) {
                RS
            } else {
                effective_rate(self.op_release_rate(opoffs) * 4, ksrval)
            };
        } else {
            cache.eg_rate[EnvelopeState::Sustain as usize] = effective_rate(self.op_release_rate(opoffs) * 4, ksrval);
            cache.eg_rate[EnvelopeState::Release as usize] = if self.ch_sustain(choffs) { RS } else { RR };
        }
    }

    fn compute_phase_step(&self, _choffs: u32, opoffs: u32, cache: &OpDataCache, lfo_raw_pm: i32) -> u32 {
        let pm = if self.op_lfo_pm_enable(opoffs) { lfo_raw_pm } else { 0 };
        opl_compute_phase_step(cache.block_freq << 1, cache.multiple, pm)
    }

    fn op_lfo_am_enable(&self, opoffs: u32) -> bool { self.instopbyte(0x00, 7, 1, opoffs) != 0 }
    fn ch_output_any(&self, _choffs: u32) -> u32 { 1 }
    fn ch_output_0(&self, choffs: u32) -> bool { !self.is_rhythm(choffs) }
    fn ch_output_1(&self, choffs: u32) -> bool { self.is_rhythm(choffs) }
    fn ch_feedback(&self, choffs: u32) -> u32 { self.instchbyte(0x03, 0, 3, choffs) }
    fn ch_algorithm(&self, _choffs: u32) -> u32 { 0 }
}

pub(crate) struct Ym2413 {
    clock: u32,
    address: u8,
    fm: FmEngine<OpllRegisters>,
}

impl Ym2413 {
    pub(crate) fn new(clock: u32) -> Self {
        Self {
            clock,
            address: 0,
            fm: FmEngine::new(OpllRegisters::new()),
        }
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.fm.sample_rate(self.clock)
    }

    pub(crate) fn reset(&mut self) {
        self.fm.reset();
        self.address = 0;
    }

    pub(crate) fn write(&mut self, offset: u32, data: u8) {
        if (offset & 1) == 0 {
            self.address = data;
        } else {
            self.fm.write(u16::from(self.address), data);
        }
    }

    pub(crate) fn generate(&mut self, output: &mut [i32]) {
        self.fm.clock(OpllRegisters::ALL_CHANNELS);
        let mut out = [0i32; 4];
        self.fm.output(&mut out, 5, 256, OpllRegisters::ALL_CHANNELS);
        output[0] = (out[0] * 128) / 9;
        output[1] = (out[1] * 128) / 9;
    }
}
