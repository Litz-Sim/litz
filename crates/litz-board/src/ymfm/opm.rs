//! YM2151 (OPM) register map and sound generator translated from `ymfm_opm`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::needless_range_loop,
    clippy::too_many_arguments
)]

use super::fm::{
    EnvelopeState, FmEngine, FmRegisters, OpDataCache, WAVEFORM_LENGTH, abs_sin_attenuation,
    bit, bitfield, detune_adjustment, effective_rate, op_list, opm_key_code_to_phase_step,
    roundtrip_fp,
};

const LFO_WAVEFORM_LENGTH: usize = 256;

pub(crate) struct OpmRegisters {
    lfo_counter: u32,
    noise_lfsr: u32,
    noise_counter: u8,
    noise_state: u8,
    lfo_am: u8,
    regdata: [u8; 0x100],
    lfo_waveform: [[i16; LFO_WAVEFORM_LENGTH]; 4],
    waveform: [u16; WAVEFORM_LENGTH],
}

impl OpmRegisters {
    pub(crate) fn new() -> Self {
        let mut waveform = [0u16; WAVEFORM_LENGTH];
        for (index, slot) in waveform.iter_mut().enumerate() {
            *slot = abs_sin_attenuation(index as u32) | ((bit(index as u32, 9) as u16) << 15);
        }

        let mut lfo_waveform = [[0i16; LFO_WAVEFORM_LENGTH]; 4];
        for index in 0..LFO_WAVEFORM_LENGTH {
            let idx = index as u8;
            let am0 = idx ^ 0xff;
            let pm0 = idx;
            lfo_waveform[0][index] = i16::from(am0) | (i16::from(pm0 as i8) << 8);

            let am1: u8 = if (index & 0x80) != 0 { 0 } else { 0xff };
            let pm1 = am1 ^ 0x80;
            lfo_waveform[1][index] = i16::from(am1) | (i16::from(pm1 as i8) << 8);

            let am2 = if (index & 0x80) != 0 { idx.wrapping_shl(1) } else { (idx ^ 0xff).wrapping_shl(1) };
            let pm2 = if (index & 0x40) != 0 { am2 } else { !am2 };
            lfo_waveform[2][index] = i16::from(am2) | (i16::from(pm2 as i8) << 8);
        }

        let mut regs = Self {
            lfo_counter: 0,
            noise_lfsr: 1,
            noise_counter: 0,
            noise_state: 0,
            lfo_am: 0,
            regdata: [0; 0x100],
            lfo_waveform,
            waveform,
        };
        regs.reset();
        regs
    }

    #[inline]
    fn byte(&self, offset: u32, start: u32, count: u32, extra: u32) -> u32 {
        bitfield(u32::from(self.regdata[(offset + extra) as usize]), start, count)
    }

    #[inline]
    fn word(&self, off1: u32, s1: u32, c1: u32, off2: u32, s2: u32, c2: u32, extra: u32) -> u32 {
        (self.byte(off1, s1, c1, extra) << c2) | self.byte(off2, s2, c2, extra)
    }

    fn lfo_reset(&self) -> bool { self.byte(0x01, 1, 1, 0) != 0 }
    fn noise_frequency(&self) -> u32 { self.byte(0x0f, 0, 5, 0) ^ 0x1f }
    fn lfo_rate(&self) -> u32 { self.byte(0x18, 0, 8, 0) }
    fn lfo_am_depth(&self) -> u32 { self.byte(0x19, 0, 7, 0) }
    fn lfo_pm_depth(&self) -> u32 { self.byte(0x1a, 0, 7, 0) }
    fn lfo_waveform_sel(&self) -> usize { self.byte(0x1b, 0, 2, 0) as usize }

    fn ch_block_freq(&self, choffs: u32) -> u32 { self.word(0x28, 0, 7, 0x30, 2, 6, choffs) }
    fn ch_lfo_pm_sens(&self, choffs: u32) -> u32 { self.byte(0x38, 4, 3, choffs) }
    fn ch_lfo_am_sens(&self, choffs: u32) -> u32 { self.byte(0x38, 0, 2, choffs) }

    fn op_detune(&self, opoffs: u32) -> u32 { self.byte(0x40, 4, 3, opoffs) }
    fn op_multiple(&self, opoffs: u32) -> u32 { self.byte(0x40, 0, 4, opoffs) }
    fn op_total_level(&self, opoffs: u32) -> u32 { self.byte(0x60, 0, 7, opoffs) }
    fn op_ksr(&self, opoffs: u32) -> u32 { self.byte(0x80, 6, 2, opoffs) }
    fn op_attack_rate(&self, opoffs: u32) -> u32 { self.byte(0x80, 0, 5, opoffs) }
    fn op_decay_rate(&self, opoffs: u32) -> u32 { self.byte(0xa0, 0, 5, opoffs) }
    fn op_detune2(&self, opoffs: u32) -> u32 { self.byte(0xc0, 6, 2, opoffs) }
    fn op_sustain_rate(&self, opoffs: u32) -> u32 { self.byte(0xc0, 0, 5, opoffs) }
    fn op_sustain_level(&self, opoffs: u32) -> u32 { self.byte(0xe0, 4, 4, opoffs) }
    fn op_release_rate(&self, opoffs: u32) -> u32 { self.byte(0xe0, 0, 4, opoffs) }
}

impl FmRegisters for OpmRegisters {
    const OUTPUTS: usize = 2;
    const CHANNELS: usize = 8;
    const ALL_CHANNELS: u32 = (1 << 8) - 1;
    const OPERATORS: usize = 32;
    const DEFAULT_PRESCALE: u32 = 2;
    const EG_CLOCK_DIVIDER: u32 = 3;

    fn reset(&mut self) {
        self.regdata.fill(0);
        for ch in 0x20..=0x27 {
            self.regdata[ch] = 0xc0;
        }
    }

    fn channel_offset(chnum: usize) -> u32 { chnum as u32 }
    fn operator_offset(opnum: usize) -> u32 { opnum as u32 }

    fn operator_map(&self, dest: &mut [u32]) {
        const FIXED: [u32; 8] = [
            op_list(0, 16, 8, 24),
            op_list(1, 17, 9, 25),
            op_list(2, 18, 10, 26),
            op_list(3, 19, 11, 27),
            op_list(4, 20, 12, 28),
            op_list(5, 21, 13, 29),
            op_list(6, 22, 14, 30),
            op_list(7, 23, 15, 31),
        ];
        dest[..8].copy_from_slice(&FIXED);
    }

    fn write(&mut self, index: u16, data: u8) -> Option<(u32, u32)> {
        if index == 0x19 {
            self.regdata[(index + ((data >> 7) as u16)) as usize] = data;
        } else if index != 0x1a && (index as usize) < self.regdata.len() {
            self.regdata[index as usize] = data;
        }
        if index == 0x08 {
            return Some((u32::from(data & 7), bitfield(u32::from(data), 3, 4)));
        }
        None
    }

    fn clock_noise_and_lfo(&mut self) -> i32 {
        let freq = self.noise_frequency();
        for _ in 0..2 {
            self.noise_lfsr <<= 1;
            self.noise_lfsr |= bit(self.noise_lfsr, 17) ^ bit(self.noise_lfsr, 14) ^ 1;
            let prev = self.noise_counter;
            self.noise_counter = self.noise_counter.wrapping_add(1);
            if u32::from(prev) >= freq {
                self.noise_counter = 0;
                self.noise_state = bit(self.noise_lfsr, 17) as u8;
            }
        }

        let rate = self.lfo_rate();
        self.lfo_counter = self.lfo_counter.wrapping_add((0x10 | bitfield(rate, 0, 4)) << bitfield(rate, 4, 4));
        if self.lfo_reset() {
            self.lfo_counter = 0;
        }

        let lfo = bitfield(self.lfo_counter, 22, 8) as usize;
        let lfo_noise = bitfield(self.noise_lfsr, 17, 8) as u8;
        self.lfo_waveform[3][(lfo + 1) & 0xff] = i16::from(lfo_noise) | (i16::from(lfo_noise as i8) << 8);

        let ampm = i32::from(self.lfo_waveform[self.lfo_waveform_sel()][lfo]);
        self.lfo_am = (((ampm & 0xff) * self.lfo_am_depth() as i32) >> 7) as u8;
        ((ampm >> 8) * self.lfo_pm_depth() as i32) >> 7
    }

    fn lfo_am_offset(&self, choffs: u32) -> u32 {
        let sens = self.ch_lfo_am_sens(choffs);
        if sens == 0 { 0 } else { u32::from(self.lfo_am) << (sens - 1) }
    }

    fn noise_state(&self) -> u32 { u32::from(self.noise_state) }
    fn noise_enable(&self) -> bool { self.byte(0x0f, 7, 1, 0) != 0 }
    fn waveform_sample(&self, _wf: usize, index: usize) -> u16 { self.waveform[index] }

    fn cache_operator_data(&mut self, choffs: u32, opoffs: u32, cache: &mut OpDataCache) {
        cache.waveform_index = 0;
        let block_freq = self.ch_block_freq(choffs);
        cache.block_freq = block_freq;
        let keycode = bitfield(block_freq, 8, 5);
        cache.detune = detune_adjustment(self.op_detune(opoffs), keycode);
        let mult = self.op_multiple(opoffs) * 2;
        cache.multiple = if mult == 0 { 1 } else { mult };

        if self.lfo_pm_depth() == 0 || self.ch_lfo_pm_sens(choffs) == 0 {
            cache.phase_step = self.compute_phase_step(choffs, opoffs, cache, 0);
        } else {
            cache.phase_step = OpDataCache::PHASE_STEP_DYNAMIC;
        }

        cache.total_level = self.op_total_level(opoffs) << 3;
        let mut sus = self.op_sustain_level(opoffs);
        sus |= (sus + 1) & 0x10;
        cache.eg_sustain = sus << 5;

        let ksrval = keycode >> (self.op_ksr(opoffs) ^ 3);
        cache.eg_rate[EnvelopeState::Attack as usize] = effective_rate(self.op_attack_rate(opoffs) * 2, ksrval);
        cache.eg_rate[EnvelopeState::Decay as usize] = effective_rate(self.op_decay_rate(opoffs) * 2, ksrval);
        cache.eg_rate[EnvelopeState::Sustain as usize] = effective_rate(self.op_sustain_rate(opoffs) * 2, ksrval);
        cache.eg_rate[EnvelopeState::Release as usize] = effective_rate(self.op_release_rate(opoffs) * 4 + 2, ksrval);
    }

    fn compute_phase_step(&self, choffs: u32, opoffs: u32, cache: &OpDataCache, lfo_raw_pm: i32) -> u32 {
        const DETUNE2_DELTA: [i32; 4] = [0, (600 * 64 + 50) / 100, (781 * 64 + 50) / 100, (950 * 64 + 50) / 100];
        let mut delta = DETUNE2_DELTA[self.op_detune2(opoffs) as usize];
        let pm_sens = self.ch_lfo_pm_sens(choffs);
        if pm_sens != 0 {
            if pm_sens < 6 {
                delta += lfo_raw_pm >> (6 - pm_sens);
            } else {
                delta += lfo_raw_pm << (pm_sens - 5);
            }
        }
        let phase_step = (opm_key_code_to_phase_step(cache.block_freq, delta) as i32 + cache.detune) as u32;
        (phase_step.wrapping_mul(cache.multiple)) >> 1
    }

    fn op_lfo_am_enable(&self, opoffs: u32) -> bool { self.byte(0xa0, 7, 1, opoffs) != 0 }
    fn ch_output_any(&self, choffs: u32) -> u32 { self.byte(0x20, 6, 2, choffs) }
    fn ch_output_0(&self, choffs: u32) -> bool { self.byte(0x20, 6, 1, choffs) != 0 }
    fn ch_output_1(&self, choffs: u32) -> bool { self.byte(0x20, 7, 1, choffs) != 0 }
    fn ch_feedback(&self, choffs: u32) -> u32 { self.byte(0x20, 3, 3, choffs) }
    fn ch_algorithm(&self, choffs: u32) -> u32 { self.byte(0x20, 0, 3, choffs) }
}

pub(crate) struct Ym2151 {
    clock: u32,
    address: u8,
    fm: FmEngine<OpmRegisters>,
}

impl Ym2151 {
    pub(crate) fn new(clock: u32) -> Self {
        Self {
            clock,
            address: 0,
            fm: FmEngine::new(OpmRegisters::new()),
        }
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.fm.sample_rate(self.clock)
    }

    pub(crate) fn reset(&mut self) {
        self.fm.reset();
    }

    pub(crate) fn write(&mut self, offset: u32, data: u8) {
        if (offset & 1) == 0 {
            self.address = data;
        } else {
            self.fm.write(u16::from(self.address), data);
        }
    }

    pub(crate) fn generate(&mut self, output: &mut [i32]) {
        self.fm.clock(OpmRegisters::ALL_CHANNELS);
        let mut out = [0i32; 4];
        self.fm.output(&mut out, 0, 32_767, OpmRegisters::ALL_CHANNELS);
        output[0] = roundtrip_fp(out[0]);
        output[1] = roundtrip_fp(out[1]);
    }
}
