//! YM2612 (OPN2) and YM3438 (OPN2C) translated from `ymfm_opn`.

#![allow(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::cast_possible_wrap,
    clippy::too_many_arguments
)]

use super::fm::{
    EnvelopeState, FmEngine, FmRegisters, OpDataCache, WAVEFORM_LENGTH, abs_sin_attenuation,
    bit, bitfield, detune_adjustment, effective_rate, op_list, opn_lfo_pm_phase_adjustment,
};

pub(crate) struct OpnaRegisters {
    lfo_counter: u32,
    lfo_am: u8,
    regdata: [u8; 0x200],
    waveform: [u16; WAVEFORM_LENGTH],
}

impl OpnaRegisters {
    pub(crate) fn new() -> Self {
        let mut waveform = [0u16; WAVEFORM_LENGTH];
        for (index, slot) in waveform.iter_mut().enumerate() {
            *slot = abs_sin_attenuation(index as u32) | ((bit(index as u32, 9) as u16) << 15);
        }
        let mut regs = Self {
            lfo_counter: 0,
            lfo_am: 0,
            regdata: [0; 0x200],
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

    fn lfo_enable(&self) -> bool { self.byte(0x22, 3, 1, 0) != 0 }
    fn lfo_rate(&self) -> usize { self.byte(0x22, 0, 3, 0) as usize }
    fn multi_freq(&self) -> bool { self.byte(0x27, 6, 2, 0) != 0 }
    fn multi_block_freq(&self, num: u32) -> u32 { self.word(0xac, 0, 6, 0xa8, 0, 8, num) }
    fn ch_block_freq(&self, choffs: u32) -> u32 { self.word(0xa4, 0, 6, 0xa0, 0, 8, choffs) }
    fn ch_lfo_am_sens(&self, choffs: u32) -> u32 { self.byte(0xb4, 4, 2, choffs) }
    fn ch_lfo_pm_sens(&self, choffs: u32) -> u32 { self.byte(0xb4, 0, 3, choffs) }

    fn op_detune(&self, opoffs: u32) -> u32 { self.byte(0x30, 4, 3, opoffs) }
    fn op_multiple(&self, opoffs: u32) -> u32 { self.byte(0x30, 0, 4, opoffs) }
    fn op_total_level(&self, opoffs: u32) -> u32 { self.byte(0x40, 0, 7, opoffs) }
    fn op_ksr(&self, opoffs: u32) -> u32 { self.byte(0x50, 6, 2, opoffs) }
    fn op_attack_rate(&self, opoffs: u32) -> u32 { self.byte(0x50, 0, 5, opoffs) }
    fn op_decay_rate(&self, opoffs: u32) -> u32 { self.byte(0x60, 0, 5, opoffs) }
    fn op_sustain_rate(&self, opoffs: u32) -> u32 { self.byte(0x70, 0, 5, opoffs) }
    fn op_sustain_level(&self, opoffs: u32) -> u32 { self.byte(0x80, 4, 4, opoffs) }
    fn op_release_rate(&self, opoffs: u32) -> u32 { self.byte(0x80, 0, 4, opoffs) }
}

impl FmRegisters for OpnaRegisters {
    const OUTPUTS: usize = 2;
    const CHANNELS: usize = 6;
    const ALL_CHANNELS: u32 = (1 << 6) - 1;
    const OPERATORS: usize = 24;
    const DEFAULT_PRESCALE: u32 = 6;
    const EG_CLOCK_DIVIDER: u32 = 3;
    const EG_HAS_SSG: bool = true;

    fn reset(&mut self) {
        self.regdata.fill(0);
        self.regdata[0xb4] = 0xc0;
        self.regdata[0xb5] = 0xc0;
        self.regdata[0xb6] = 0xc0;
        self.regdata[0x1b4] = 0xc0;
        self.regdata[0x1b5] = 0xc0;
        self.regdata[0x1b6] = 0xc0;
    }

    fn channel_offset(chnum: usize) -> u32 {
        ((chnum % 3) + 0x100 * (chnum / 3)) as u32
    }

    fn operator_offset(opnum: usize) -> u32 {
        ((opnum % 12) + ((opnum % 12) / 3) + 0x100 * (opnum / 12)) as u32
    }

    fn operator_map(&self, dest: &mut [u32]) {
        const FIXED: [u32; 6] = [
            op_list(0, 6, 3, 9),
            op_list(1, 7, 4, 10),
            op_list(2, 8, 5, 11),
            op_list(12, 18, 15, 21),
            op_list(13, 19, 16, 22),
            op_list(14, 20, 17, 23),
        ];
        dest[..6].copy_from_slice(&FIXED);
    }

    fn write(&mut self, index: u16, data: u8) -> Option<(u32, u32)> {
        if (index & 0xf0) == 0xa0 {
            if (index & 3) == 3 {
                return None;
            }
            let latchindex = (0xb8 | bit(u32::from(index), 3)) as usize | (usize::from(index) & 0x100);
            if bit(u32::from(index), 2) != 0 {
                self.regdata[latchindex] = data & 0x3f;
            } else {
                self.regdata[index as usize] = data;
                self.regdata[(index | 4) as usize] = self.regdata[latchindex];
            }
            return None;
        } else if (index & 0xf8) == 0xb8 {
            return None;
        }

        self.regdata[index as usize] = data;
        if index == 0x28 {
            let mut ch = u32::from(data & 3);
            if ch == 3 {
                return None;
            }
            ch += bit(u32::from(data), 2) * 3;
            let opmask = bitfield(u32::from(data), 4, 4);
            return Some((ch, opmask));
        }
        None
    }

    fn clock_noise_and_lfo(&mut self) -> i32 {
        if !self.lfo_enable() {
            self.lfo_counter = 0;
            self.lfo_am = 0x3f;
            return 0;
        }

        const LFO_MAX_COUNT: [u32; 8] = [109, 78, 72, 68, 63, 45, 9, 6];
        let subcount = self.lfo_counter & 0xff;
        self.lfo_counter = self.lfo_counter.wrapping_add(1);
        if subcount >= LFO_MAX_COUNT[self.lfo_rate()] {
            self.lfo_counter = self.lfo_counter.wrapping_add(0x101 - subcount);
        }

        self.lfo_am = bitfield(self.lfo_counter, 8, 6) as u8;
        if bit(self.lfo_counter, 14) == 0 {
            self.lfo_am ^= 0x3f;
        }

        let mut pm = bitfield(self.lfo_counter, 10, 3) as i32;
        if bit(self.lfo_counter, 13) != 0 {
            pm ^= 7;
        }
        if bit(self.lfo_counter, 14) != 0 { -pm } else { pm }
    }

    fn lfo_am_offset(&self, choffs: u32) -> u32 {
        let am_shift = (1u32 << (self.ch_lfo_am_sens(choffs) ^ 3)) - 1;
        (u32::from(self.lfo_am) << 1) >> am_shift
    }

    fn noise_state(&self) -> u32 { 0 }
    fn waveform_sample(&self, _wf: usize, index: usize) -> u16 { self.waveform[index] }

    fn cache_operator_data(&mut self, choffs: u32, opoffs: u32, cache: &mut OpDataCache) {
        cache.waveform_index = 0;
        let mut block_freq = self.ch_block_freq(choffs);
        if self.multi_freq() && choffs == 2 {
            if opoffs == 2 {
                block_freq = self.multi_block_freq(1);
            } else if opoffs == 10 {
                block_freq = self.multi_block_freq(2);
            } else if opoffs == 6 {
                block_freq = self.multi_block_freq(0);
            }
        }
        cache.block_freq = block_freq;

        let mut keycode = bitfield(block_freq, 10, 4) << 1;
        keycode |= bit(0xfe80, bitfield(block_freq, 7, 4));
        cache.detune = detune_adjustment(self.op_detune(opoffs), keycode);
        let mult = self.op_multiple(opoffs) * 2;
        cache.multiple = if mult == 0 { 1 } else { mult };

        if !self.lfo_enable() || self.ch_lfo_pm_sens(choffs) == 0 {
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

    fn compute_phase_step(&self, choffs: u32, _opoffs: u32, cache: &OpDataCache, lfo_raw_pm: i32) -> u32 {
        let mut fnum = bitfield(cache.block_freq, 0, 11) << 1;
        let pm_sens = self.ch_lfo_pm_sens(choffs);
        if pm_sens != 0 {
            let adj = opn_lfo_pm_phase_adjustment(bitfield(cache.block_freq, 4, 7), pm_sens, lfo_raw_pm);
            fnum = ((fnum as i32).wrapping_add(adj) as u32) & 0xfff;
        }
        let block = bitfield(cache.block_freq, 11, 3);
        let mut phase_step = (((fnum << block) >> 2) as i32 + cache.detune) as u32;
        phase_step &= 0x1_ffff;
        (phase_step.wrapping_mul(cache.multiple)) >> 1
    }

    fn op_ssg_eg_enable(&self, opoffs: u32) -> bool { self.byte(0x90, 3, 1, opoffs) != 0 }
    fn op_ssg_eg_mode(&self, opoffs: u32) -> u32 { self.byte(0x90, 0, 3, opoffs) }
    fn op_lfo_am_enable(&self, opoffs: u32) -> bool { self.byte(0x60, 7, 1, opoffs) != 0 }

    fn ch_output_any(&self, choffs: u32) -> u32 { self.byte(0xb4, 6, 2, choffs) }
    fn ch_output_0(&self, choffs: u32) -> bool { self.byte(0xb4, 7, 1, choffs) != 0 }
    fn ch_output_1(&self, choffs: u32) -> bool { self.byte(0xb4, 6, 1, choffs) != 0 }
    fn ch_feedback(&self, choffs: u32) -> u32 { self.byte(0xb0, 3, 3, choffs) }
    fn ch_algorithm(&self, choffs: u32) -> u32 { self.byte(0xb0, 0, 3, choffs) }
}

pub(crate) struct Ym2612 {
    clock: u32,
    is_cmos: bool,
    address: u16,
    dac_data: u16,
    dac_enable: bool,
    fm: FmEngine<OpnaRegisters>,
}

impl Ym2612 {
    pub(crate) fn new(clock: u32, is_cmos: bool) -> Self {
        Self {
            clock,
            is_cmos,
            address: 0,
            dac_data: 0,
            dac_enable: false,
            fm: FmEngine::new(OpnaRegisters::new()),
        }
    }

    pub(crate) fn sample_rate(&self) -> u32 {
        self.fm.sample_rate(self.clock)
    }

    pub(crate) fn reset(&mut self) {
        self.fm.reset();
        self.address = 0;
        self.dac_data = 0;
        self.dac_enable = false;
    }

    pub(crate) fn write(&mut self, offset: u32, data: u8) {
        match offset & 3 {
            0 => self.address = u16::from(data),
            1 => {
                if (self.address & 0x100) != 0 {
                    return;
                }
                match self.address {
                    0x2a => self.dac_data = (self.dac_data & !0x1fe) | ((u16::from(data) ^ 0x80) << 1),
                    0x2b => self.dac_enable = (data & 0x80) != 0,
                    0x2c => self.dac_data = (self.dac_data & !1) | u16::from((data >> 3) & 1),
                    _ => self.fm.write(self.address, data),
                }
            }
            2 => self.address = 0x100 | u16::from(data),
            _ => {
                if (self.address & 0x100) != 0 {
                    self.fm.write(self.address, data);
                }
            }
        }
    }

    #[inline]
    const fn dac_discontinuity(value: i32) -> i32 {
        if value < 0 { value - 3 } else { value + 4 }
    }

    pub(crate) fn generate(&mut self, output: &mut [i32]) {
        self.fm.clock(OpnaRegisters::ALL_CHANNELS);
        if self.is_cmos {
            let mut out = [0i32; 4];
            if !self.dac_enable {
                self.fm.output(&mut out, 5, 256, OpnaRegisters::ALL_CHANNELS);
            } else {
                let dacval = i32::from(((self.dac_data << 7) as i16) >> 7);
                out[0] = if self.fm.regs.ch_output_0(0x102) { dacval } else { 0 };
                out[1] = if self.fm.regs.ch_output_1(0x102) { dacval } else { 0 };
                self.fm.output(&mut out, 5, 256, OpnaRegisters::ALL_CHANNELS ^ (1 << 5));
            }
            output[0] = (out[0] * 128) / 6;
            output[1] = (out[1] * 128) / 6;
        } else {
            let mut sum0 = 0i32;
            let mut sum1 = 0i32;
            let last_fm = if self.dac_enable { 5 } else { 6 };
            for chan in 0..last_fm {
                let mut temp = [0i32; 4];
                self.fm.output(&mut temp, 5, 256, 1 << chan);
                sum0 += Self::dac_discontinuity(temp[0]);
                sum1 += Self::dac_discontinuity(temp[1]);
            }
            if self.dac_enable {
                let dacval = Self::dac_discontinuity(i32::from(((self.dac_data << 7) as i16) >> 7));
                sum0 += if self.fm.regs.ch_output_0(0x102) { dacval } else { Self::dac_discontinuity(0) };
                sum1 += if self.fm.regs.ch_output_1(0x102) { dacval } else { Self::dac_discontinuity(0) };
            }
            output[0] = (sum0 * 128) * 64 / (6 * 65);
            output[1] = (sum1 * 128) * 64 / (6 * 65);
        }
    }
}
