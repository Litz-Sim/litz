//! Shared FM synthesis core translated from BSD-3-Clause `ymfm` (Aaron Giles).
//!
//! Pure safe Rust implementation of the Yamaha operator, channel, envelope
//! generator, phase generator, and lookup tables used by OPLL, OPL3, OPM,
//! and OPN2.

#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_possible_wrap)]

pub(crate) const WAVEFORM_LENGTH: usize = 0x400;
pub(crate) const RHYTHM_CHANNEL: u32 = 0xff;
const EG_QUIET: u32 = 0x380;

#[inline]
pub(crate) const fn bitfield(value: u32, start: u32, length: u32) -> u32 {
    (value >> start) & ((1u32 << length) - 1)
}

#[inline]
pub(crate) const fn bit(value: u32, pos: u32) -> u32 {
    (value >> pos) & 1
}

#[inline]
pub(crate) fn clamp_i32(value: i32, min: i32, max: i32) -> i32 {
    value.clamp(min, max)
}

#[inline]
pub(crate) fn roundtrip_fp(value: i32) -> i32 {
    if value < -32_768 {
        return -32_768;
    }
    if value > 32_767 {
        return 32_767;
    }
    let scanvalue = (value ^ (value >> 31)) as u32;
    let lz = (scanvalue << 17).leading_zeros() as i32;
    let exponent = (7 - lz).max(1) - 1;
    let mask = (1i32 << exponent) - 1;
    value & !mask
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(usize)]
pub(crate) enum EnvelopeState {
    Depress = 0,
    Attack = 1,
    Decay = 2,
    Sustain = 3,
    Release = 4,
    Reverb = 5,
}

#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub(crate) enum KeyonType {
    Normal = 0,
    Rhythm = 1,
    Csm = 2,
}

#[inline]
pub(crate) fn abs_sin_attenuation(input: u32) -> u16 {
    #[rustfmt::skip]
    const SIN_TABLE: [u16; 256] = [
        0x859,0x6c3,0x607,0x58b,0x52e,0x4e4,0x4a6,0x471,0x443,0x41a,0x3f5,0x3d3,0x3b5,0x398,0x37e,0x365,
        0x34e,0x339,0x324,0x311,0x2ff,0x2ed,0x2dc,0x2cd,0x2bd,0x2af,0x2a0,0x293,0x286,0x279,0x26d,0x261,
        0x256,0x24b,0x240,0x236,0x22c,0x222,0x218,0x20f,0x206,0x1fd,0x1f5,0x1ec,0x1e4,0x1dc,0x1d4,0x1cd,
        0x1c5,0x1be,0x1b7,0x1b0,0x1a9,0x1a2,0x19b,0x195,0x18f,0x188,0x182,0x17c,0x177,0x171,0x16b,0x166,
        0x160,0x15b,0x155,0x150,0x14b,0x146,0x141,0x13c,0x137,0x133,0x12e,0x129,0x125,0x121,0x11c,0x118,
        0x114,0x10f,0x10b,0x107,0x103,0x0ff,0x0fb,0x0f8,0x0f4,0x0f0,0x0ec,0x0e9,0x0e5,0x0e2,0x0de,0x0db,
        0x0d7,0x0d4,0x0d1,0x0cd,0x0ca,0x0c7,0x0c4,0x0c1,0x0be,0x0bb,0x0b8,0x0b5,0x0b2,0x0af,0x0ac,0x0a9,
        0x0a7,0x0a4,0x0a1,0x09f,0x09c,0x099,0x097,0x094,0x092,0x08f,0x08d,0x08a,0x088,0x086,0x083,0x081,
        0x07f,0x07d,0x07a,0x078,0x076,0x074,0x072,0x070,0x06e,0x06c,0x06a,0x068,0x066,0x064,0x062,0x060,
        0x05e,0x05c,0x05b,0x059,0x057,0x055,0x053,0x052,0x050,0x04e,0x04d,0x04b,0x04a,0x048,0x046,0x045,
        0x043,0x042,0x040,0x03f,0x03e,0x03c,0x03b,0x039,0x038,0x037,0x035,0x034,0x033,0x031,0x030,0x02f,
        0x02e,0x02d,0x02b,0x02a,0x029,0x028,0x027,0x026,0x025,0x024,0x023,0x022,0x021,0x020,0x01f,0x01e,
        0x01d,0x01c,0x01b,0x01a,0x019,0x018,0x017,0x017,0x016,0x015,0x014,0x014,0x013,0x012,0x011,0x011,
        0x010,0x00f,0x00f,0x00e,0x00d,0x00d,0x00c,0x00c,0x00b,0x00a,0x00a,0x009,0x009,0x008,0x008,0x007,
        0x007,0x007,0x006,0x006,0x005,0x005,0x005,0x004,0x004,0x004,0x003,0x003,0x003,0x002,0x002,0x002,
        0x002,0x001,0x001,0x001,0x001,0x001,0x001,0x001,0x000,0x000,0x000,0x000,0x000,0x000,0x000,0x000,
    ];
    let idx = if bit(input, 8) != 0 { !input } else { input };
    SIN_TABLE[(idx & 0xff) as usize]
}

#[inline]
pub(crate) fn attenuation_to_volume(input: u32) -> i32 {
    const fn p(a: u16) -> u16 {
        (a | 0x400) << 2
    }
    #[rustfmt::skip]
    const POWER_TABLE: [u16; 256] = [
        p(0x3fa),p(0x3f5),p(0x3ef),p(0x3ea),p(0x3e4),p(0x3df),p(0x3da),p(0x3d4),
        p(0x3cf),p(0x3c9),p(0x3c4),p(0x3bf),p(0x3b9),p(0x3b4),p(0x3ae),p(0x3a9),
        p(0x3a4),p(0x39f),p(0x399),p(0x394),p(0x38f),p(0x38a),p(0x384),p(0x37f),
        p(0x37a),p(0x375),p(0x370),p(0x36a),p(0x365),p(0x360),p(0x35b),p(0x356),
        p(0x351),p(0x34c),p(0x347),p(0x342),p(0x33d),p(0x338),p(0x333),p(0x32e),
        p(0x329),p(0x324),p(0x31f),p(0x31a),p(0x315),p(0x310),p(0x30b),p(0x306),
        p(0x302),p(0x2fd),p(0x2f8),p(0x2f3),p(0x2ee),p(0x2e9),p(0x2e5),p(0x2e0),
        p(0x2db),p(0x2d6),p(0x2d2),p(0x2cd),p(0x2c8),p(0x2c4),p(0x2bf),p(0x2ba),
        p(0x2b5),p(0x2b1),p(0x2ac),p(0x2a8),p(0x2a3),p(0x29e),p(0x29a),p(0x295),
        p(0x291),p(0x28c),p(0x288),p(0x283),p(0x27f),p(0x27a),p(0x276),p(0x271),
        p(0x26d),p(0x268),p(0x264),p(0x25f),p(0x25b),p(0x257),p(0x252),p(0x24e),
        p(0x249),p(0x245),p(0x241),p(0x23c),p(0x238),p(0x234),p(0x230),p(0x22b),
        p(0x227),p(0x223),p(0x21e),p(0x21a),p(0x216),p(0x212),p(0x20e),p(0x209),
        p(0x205),p(0x201),p(0x1fd),p(0x1f9),p(0x1f5),p(0x1f0),p(0x1ec),p(0x1e8),
        p(0x1e4),p(0x1e0),p(0x1dc),p(0x1d8),p(0x1d4),p(0x1d0),p(0x1cc),p(0x1c8),
        p(0x1c4),p(0x1c0),p(0x1bc),p(0x1b8),p(0x1b4),p(0x1b0),p(0x1ac),p(0x1a8),
        p(0x1a4),p(0x1a0),p(0x19c),p(0x199),p(0x195),p(0x191),p(0x18d),p(0x189),
        p(0x185),p(0x181),p(0x17e),p(0x17a),p(0x176),p(0x172),p(0x16f),p(0x16b),
        p(0x167),p(0x163),p(0x160),p(0x15c),p(0x158),p(0x154),p(0x151),p(0x14d),
        p(0x149),p(0x146),p(0x142),p(0x13e),p(0x13b),p(0x137),p(0x134),p(0x130),
        p(0x12c),p(0x129),p(0x125),p(0x122),p(0x11e),p(0x11b),p(0x117),p(0x114),
        p(0x110),p(0x10c),p(0x109),p(0x106),p(0x102),p(0x0ff),p(0x0fb),p(0x0f8),
        p(0x0f4),p(0x0f1),p(0x0ed),p(0x0ea),p(0x0e7),p(0x0e3),p(0x0e0),p(0x0dc),
        p(0x0d9),p(0x0d6),p(0x0d2),p(0x0cf),p(0x0cc),p(0x0c8),p(0x0c5),p(0x0c2),
        p(0x0be),p(0x0bb),p(0x0b8),p(0x0b5),p(0x0b1),p(0x0ae),p(0x0ab),p(0x0a8),
        p(0x0a4),p(0x0a1),p(0x09e),p(0x09b),p(0x098),p(0x094),p(0x091),p(0x08e),
        p(0x08b),p(0x088),p(0x085),p(0x082),p(0x07e),p(0x07b),p(0x078),p(0x075),
        p(0x072),p(0x06f),p(0x06c),p(0x069),p(0x066),p(0x063),p(0x060),p(0x05d),
        p(0x05a),p(0x057),p(0x054),p(0x051),p(0x04e),p(0x04b),p(0x048),p(0x045),
        p(0x042),p(0x03f),p(0x03c),p(0x039),p(0x036),p(0x033),p(0x030),p(0x02d),
        p(0x02a),p(0x028),p(0x025),p(0x022),p(0x01f),p(0x01c),p(0x019),p(0x016),
        p(0x014),p(0x011),p(0x00e),p(0x00b),p(0x008),p(0x006),p(0x003),p(0x000),
    ];
    let shift = input >> 8;
    if shift >= 16 {
        return 0;
    }
    i32::from(POWER_TABLE[(input & 0xff) as usize] >> shift)
}

#[inline]
pub(crate) fn attenuation_increment(rate: u32, index: u32) -> u32 {
    #[rustfmt::skip]
    const INCREMENT_TABLE: [u32; 64] = [
        0x00000000, 0x00000000, 0x10101010, 0x10101010,
        0x10101010, 0x10101010, 0x11101110, 0x11101110,
        0x10101010, 0x10111010, 0x11101110, 0x11111110,
        0x10101010, 0x10111010, 0x11101110, 0x11111110,
        0x10101010, 0x10111010, 0x11101110, 0x11111110,
        0x10101010, 0x10111010, 0x11101110, 0x11111110,
        0x10101010, 0x10111010, 0x11101110, 0x11111110,
        0x10101010, 0x10111010, 0x11101110, 0x11111110,
        0x10101010, 0x10111010, 0x11101110, 0x11111110,
        0x10101010, 0x10111010, 0x11101110, 0x11111110,
        0x10101010, 0x10111010, 0x11101110, 0x11111110,
        0x10101010, 0x10111010, 0x11101110, 0x11111110,
        0x11111111, 0x21112111, 0x21212121, 0x22212221,
        0x22222222, 0x42224222, 0x42424242, 0x44424442,
        0x44444444, 0x84448444, 0x84848484, 0x88848884,
        0x88888888, 0x88888888, 0x88888888, 0x88888888,
    ];
    bitfield(INCREMENT_TABLE[rate.min(63) as usize], 4 * index, 4)
}

#[inline]
pub(crate) fn detune_adjustment(detune: u32, keycode: u32) -> i32 {
    #[rustfmt::skip]
    const DETUNE_TABLE: [[u8; 4]; 32] = [
        [ 0,  0,  1,  2 ], [ 0,  0,  1,  2 ], [ 0,  0,  1,  2 ], [ 0,  0,  1,  2 ],
        [ 0,  1,  2,  2 ], [ 0,  1,  2,  3 ], [ 0,  1,  2,  3 ], [ 0,  1,  2,  3 ],
        [ 0,  1,  2,  4 ], [ 0,  1,  3,  4 ], [ 0,  1,  3,  4 ], [ 0,  1,  3,  5 ],
        [ 0,  2,  4,  5 ], [ 0,  2,  4,  6 ], [ 0,  2,  4,  6 ], [ 0,  2,  5,  7 ],
        [ 0,  2,  5,  8 ], [ 0,  3,  6,  8 ], [ 0,  3,  6,  9 ], [ 0,  3,  7, 10 ],
        [ 0,  4,  8, 11 ], [ 0,  4,  8, 12 ], [ 0,  4,  9, 13 ], [ 0,  5, 10, 14 ],
        [ 0,  5, 11, 16 ], [ 0,  6, 12, 17 ], [ 0,  6, 13, 19 ], [ 0,  7, 14, 20 ],
        [ 0,  8, 16, 22 ], [ 0,  8, 16, 22 ], [ 0,  8, 16, 22 ], [ 0,  8, 16, 22 ],
    ];
    let result = i32::from(DETUNE_TABLE[(keycode & 31) as usize][(detune & 3) as usize]);
    if bit(detune, 2) != 0 { -result } else { result }
}

#[inline]
pub(crate) fn opm_key_code_to_phase_step(block_freq: u32, delta: i32) -> u32 {
    #[rustfmt::skip]
    const PHASE_STEP: [u32; 12 * 64] = [
        41568,41600,41632,41664,41696,41728,41760,41792,41856,41888,41920,41952,42016,42048,42080,42112,
        42176,42208,42240,42272,42304,42336,42368,42400,42464,42496,42528,42560,42624,42656,42688,42720,
        42784,42816,42848,42880,42912,42944,42976,43008,43072,43104,43136,43168,43232,43264,43296,43328,
        43392,43424,43456,43488,43552,43584,43616,43648,43712,43744,43776,43808,43872,43904,43936,43968,
        44032,44064,44096,44128,44192,44224,44256,44288,44352,44384,44416,44448,44512,44544,44576,44608,
        44672,44704,44736,44768,44832,44864,44896,44928,44992,45024,45056,45088,45152,45184,45216,45248,
        45312,45344,45376,45408,45472,45504,45536,45568,45632,45664,45728,45760,45792,45824,45888,45920,
        45984,46016,46048,46080,46144,46176,46208,46240,46304,46336,46368,46400,46464,46496,46528,46560,
        46656,46688,46720,46752,46816,46848,46880,46912,46976,47008,47072,47104,47136,47168,47232,47264,
        47328,47360,47392,47424,47488,47520,47552,47584,47648,47680,47744,47776,47808,47840,47904,47936,
        48032,48064,48096,48128,48192,48224,48288,48320,48384,48416,48448,48480,48544,48576,48640,48672,
        48736,48768,48800,48832,48896,48928,48992,49024,49088,49120,49152,49184,49248,49280,49344,49376,
        49440,49472,49504,49536,49600,49632,49696,49728,49792,49824,49856,49888,49952,49984,50048,50080,
        50144,50176,50208,50240,50304,50336,50400,50432,50496,50528,50560,50592,50656,50688,50752,50784,
        50880,50912,50944,50976,51040,51072,51136,51168,51232,51264,51328,51360,51424,51456,51488,51520,
        51616,51648,51680,51712,51776,51808,51872,51904,51968,52000,52064,52096,52160,52192,52224,52256,
        52384,52416,52448,52480,52544,52576,52640,52672,52736,52768,52832,52864,52928,52960,52992,53024,
        53120,53152,53216,53248,53312,53344,53408,53440,53504,53536,53600,53632,53696,53728,53792,53824,
        53920,53952,54016,54048,54112,54144,54208,54240,54304,54336,54400,54432,54496,54528,54592,54624,
        54688,54720,54784,54816,54880,54912,54976,55008,55072,55104,55168,55200,55264,55296,55360,55392,
        55488,55520,55584,55616,55680,55712,55776,55808,55872,55936,55968,56032,56064,56128,56160,56224,
        56288,56320,56384,56416,56480,56512,56576,56608,56672,56736,56768,56832,56864,56928,56960,57024,
        57120,57152,57216,57248,57312,57376,57408,57472,57536,57568,57632,57664,57728,57792,57824,57888,
        57952,57984,58048,58080,58144,58208,58240,58304,58368,58400,58464,58496,58560,58624,58656,58720,
        58784,58816,58880,58912,58976,59040,59072,59136,59200,59232,59296,59328,59392,59456,59488,59552,
        59648,59680,59744,59776,59840,59904,59936,60000,60064,60128,60160,60224,60288,60320,60384,60416,
        60512,60544,60608,60640,60704,60768,60800,60864,60928,60992,61024,61088,61152,61184,61248,61280,
        61376,61408,61472,61536,61600,61632,61696,61760,61824,61856,61920,61984,62048,62080,62144,62208,
        62272,62304,62368,62432,62496,62528,62592,62656,62720,62752,62816,62880,62944,62976,63040,63104,
        63200,63232,63296,63360,63424,63456,63520,63584,63648,63680,63744,63808,63872,63904,63968,64032,
        64096,64128,64192,64256,64320,64352,64416,64480,64544,64608,64672,64704,64768,64832,64896,64928,
        65024,65056,65120,65184,65248,65312,65376,65408,65504,65536,65600,65664,65728,65792,65856,65888,
        65984,66016,66080,66144,66208,66272,66336,66368,66464,66496,66560,66624,66688,66752,66816,66848,
        66944,66976,67040,67104,67168,67232,67296,67328,67424,67456,67520,67584,67648,67712,67776,67808,
        67904,67936,68000,68064,68128,68192,68256,68288,68384,68448,68512,68544,68640,68672,68736,68800,
        68896,68928,68992,69056,69120,69184,69248,69280,69376,69440,69504,69536,69632,69664,69728,69792,
        69920,69952,70016,70080,70144,70208,70272,70304,70400,70464,70528,70560,70656,70688,70752,70816,
        70912,70976,71040,71104,71136,71232,71264,71360,71424,71488,71552,71616,71648,71744,71776,71872,
        71968,72032,72096,72160,72192,72288,72320,72416,72480,72544,72608,72672,72704,72800,72832,72928,
        72992,73056,73120,73184,73216,73312,73344,73440,73504,73568,73632,73696,73728,73824,73856,73952,
        74080,74144,74208,74272,74304,74400,74432,74528,74592,74656,74720,74784,74816,74912,74944,75040,
        75136,75200,75264,75328,75360,75456,75488,75584,75648,75712,75776,75840,75872,75968,76000,76096,
        76224,76288,76352,76416,76448,76544,76576,76672,76736,76800,76864,76928,77024,77120,77152,77248,
        77344,77408,77472,77536,77568,77664,77696,77792,77856,77920,77984,78048,78144,78240,78272,78368,
        78464,78528,78592,78656,78688,78784,78816,78912,78976,79040,79104,79168,79264,79360,79392,79488,
        79616,79680,79744,79808,79840,79936,79968,80064,80128,80192,80256,80320,80416,80512,80544,80640,
        80768,80832,80896,80960,80992,81088,81120,81216,81280,81344,81408,81472,81568,81664,81696,81792,
        81952,82016,82080,82144,82176,82272,82304,82400,82464,82528,82592,82656,82752,82848,82880,82976,
    ];
    let mut block = bitfield(block_freq, 10, 3);
    let adjusted_code = bitfield(block_freq, 6, 4).wrapping_sub(bitfield(block_freq, 8, 2));
    let mut eff_freq = ((adjusted_code << 6) | bitfield(block_freq, 0, 6)) as i32 + delta;
    if (eff_freq as u32) >= 768 {
        if eff_freq < 0 {
            eff_freq += 768;
            if block == 0 {
                return PHASE_STEP[0] >> 7;
            }
            block -= 1;
        } else {
            eff_freq -= 768;
            if eff_freq >= 768 {
                block += 1;
                eff_freq -= 768;
            }
            if block >= 7 {
                return PHASE_STEP[767];
            }
            block += 1;
        }
    }
    PHASE_STEP[eff_freq as usize] >> (block ^ 7)
}

#[inline]
pub(crate) fn opn_lfo_pm_phase_adjustment(fnum_bits: u32, pm_sensitivity: u32, lfo_raw_pm: i32) -> i32 {
    #[rustfmt::skip]
    const LFO_PM_SHIFTS: [[u8; 8]; 8] = [
        [ 0x77, 0x77, 0x77, 0x77, 0x77, 0x77, 0x77, 0x77 ],
        [ 0x77, 0x77, 0x77, 0x77, 0x72, 0x72, 0x72, 0x72 ],
        [ 0x77, 0x77, 0x77, 0x72, 0x72, 0x72, 0x17, 0x17 ],
        [ 0x77, 0x77, 0x72, 0x72, 0x17, 0x17, 0x12, 0x12 ],
        [ 0x77, 0x77, 0x72, 0x17, 0x17, 0x17, 0x12, 0x07 ],
        [ 0x77, 0x77, 0x17, 0x12, 0x07, 0x07, 0x02, 0x01 ],
        [ 0x77, 0x77, 0x17, 0x12, 0x07, 0x07, 0x02, 0x01 ],
        [ 0x77, 0x77, 0x17, 0x12, 0x07, 0x07, 0x02, 0x01 ],
    ];
    let abs_pm = lfo_raw_pm.unsigned_abs();
    let shifts = u32::from(LFO_PM_SHIFTS[(pm_sensitivity & 7) as usize][(abs_pm & 7) as usize]);
    let mut adjust = ((fnum_bits >> (shifts & 0x0f)) + (fnum_bits >> ((shifts >> 4) & 0x0f))) as i32;
    if pm_sensitivity > 5 {
        adjust <<= pm_sensitivity - 5;
    }
    adjust >>= 2;
    if lfo_raw_pm < 0 { -adjust } else { adjust }
}

#[inline]
pub(crate) const fn effective_rate(rawrate: u32, ksr: u32) -> u8 {
    if rawrate == 0 {
        0
    } else {
        let sum = rawrate + ksr;
        if sum > 63 { 63 } else { sum as u8 }
    }
}

#[inline]
pub(crate) const fn op_list(o1: u8, o2: u8, o3: u8, o4: u8) -> u32 {
    (o1 as u32) | ((o2 as u32) << 8) | ((o3 as u32) << 16) | ((o4 as u32) << 24)
}

#[derive(Clone, Default)]
pub(crate) struct OpDataCache {
    pub(crate) waveform_index: usize,
    pub(crate) phase_step: u32,
    pub(crate) total_level: u32,
    pub(crate) block_freq: u32,
    pub(crate) detune: i32,
    pub(crate) multiple: u32,
    pub(crate) eg_sustain: u32,
    pub(crate) eg_rate: [u8; 6],
    pub(crate) eg_shift: u8,
}

impl OpDataCache {
    pub(crate) const PHASE_STEP_DYNAMIC: u32 = 1;
}

pub(crate) trait FmRegisters {
    const OUTPUTS: usize;
    const CHANNELS: usize;
    const ALL_CHANNELS: u32;
    const OPERATORS: usize;
    const DEFAULT_PRESCALE: u32;
    const EG_CLOCK_DIVIDER: u32;
    const DYNAMIC_OPS: bool = false;
    const EG_HAS_DEPRESS: bool = false;
    const EG_HAS_REVERB: bool = false;
    const EG_HAS_SSG: bool = false;
    const MODULATOR_DELAY: bool = false;

    fn reset(&mut self);
    fn channel_offset(chnum: usize) -> u32;
    fn operator_offset(opnum: usize) -> u32;
    fn operator_map(&self, dest: &mut [u32]);
    fn write(&mut self, index: u16, data: u8) -> Option<(u32, u32)>;
    fn clock_noise_and_lfo(&mut self) -> i32;
    fn lfo_am_offset(&self, choffs: u32) -> u32;
    fn noise_state(&self) -> u32;
    fn noise_enable(&self) -> bool { false }
    fn rhythm_enable(&self) -> bool { false }
    fn waveform_sample(&self, waveform_index: usize, index: usize) -> u16;
    fn cache_operator_data(&mut self, choffs: u32, opoffs: u32, cache: &mut OpDataCache);
    fn compute_phase_step(&self, choffs: u32, opoffs: u32, cache: &OpDataCache, lfo_raw_pm: i32) -> u32;

    fn op_ssg_eg_enable(&self, _opoffs: u32) -> bool { false }
    fn op_ssg_eg_mode(&self, _opoffs: u32) -> u32 { 0 }
    fn op_lfo_am_enable(&self, opoffs: u32) -> bool;

    fn ch_output_any(&self, choffs: u32) -> u32;
    fn ch_output_0(&self, choffs: u32) -> bool;
    fn ch_output_1(&self, choffs: u32) -> bool;
    fn ch_output_2(&self, _choffs: u32) -> bool { false }
    fn ch_output_3(&self, _choffs: u32) -> bool { false }
    fn ch_feedback(&self, choffs: u32) -> u32;
    fn ch_algorithm(&self, choffs: u32) -> u32;
}

#[derive(Clone)]
pub(crate) struct FmOperator {
    choffs: u32,
    opoffs: u32,
    phase: u32,
    env_attenuation: u16,
    env_state: EnvelopeState,
    ssg_inverted: bool,
    key_state: u8,
    keyon_live: u8,
    cache: OpDataCache,
}

impl FmOperator {
    pub(crate) fn new(opoffs: u32) -> Self {
        Self {
            choffs: 0,
            opoffs,
            phase: 0,
            env_attenuation: 0x3ff,
            env_state: EnvelopeState::Release,
            ssg_inverted: false,
            key_state: 0,
            keyon_live: 0,
            cache: OpDataCache::default(),
        }
    }

    pub(crate) fn reset(&mut self) {
        self.phase = 0;
        self.env_attenuation = 0x3ff;
        self.env_state = EnvelopeState::Release;
        self.ssg_inverted = false;
        self.key_state = 0;
        self.keyon_live = 0;
    }

    pub(crate) fn set_choffs(&mut self, choffs: u32) {
        self.choffs = choffs;
    }

    #[inline]
    pub(crate) fn phase(&self) -> u32 {
        self.phase >> 10
    }

    pub(crate) fn keyonoff(&mut self, on: u32, kind: KeyonType) {
        let bit_idx = kind as u8;
        self.keyon_live = (self.keyon_live & !(1 << bit_idx)) | (((on & 1) as u8) << bit_idx);
    }

    pub(crate) fn prepare<R: FmRegisters>(&mut self, regs: &mut R) -> bool {
        regs.cache_operator_data(self.choffs, self.opoffs, &mut self.cache);
        self.clock_keystate::<R>(regs, u32::from(self.keyon_live != 0));
        self.keyon_live &= !(1 << (KeyonType::Csm as u8));
        let quiet_state = if R::EG_HAS_REVERB { EnvelopeState::Reverb } else { EnvelopeState::Release };
        self.env_state != quiet_state || u32::from(self.env_attenuation) < EG_QUIET
    }

    pub(crate) fn clock<R: FmRegisters>(&mut self, regs: &R, env_counter: u32, lfo_raw_pm: i32) {
        if regs.op_ssg_eg_enable(self.opoffs) {
            self.clock_ssg_eg_state(regs);
        } else {
            self.ssg_inverted = false;
        }
        if (env_counter & 3) == 0 {
            self.clock_envelope::<R>(regs, env_counter >> 2);
        }
        self.clock_phase(regs, lfo_raw_pm);
    }

    #[inline]
    pub(crate) fn compute_volume<R: FmRegisters>(&self, regs: &R, phase: u32, am_offset: u32) -> i32 {
        if u32::from(self.env_attenuation) > EG_QUIET {
            return 0;
        }
        let sin_attenuation = regs.waveform_sample(self.cache.waveform_index, (phase as usize) & (WAVEFORM_LENGTH - 1));
        let env_attenuation = self.envelope_attenuation::<R>(regs, am_offset) << 2;
        let result = attenuation_to_volume(u32::from(sin_attenuation & 0x7fff) + env_attenuation);
        if (sin_attenuation & 0x8000) != 0 { -result } else { result }
    }

    #[inline]
    pub(crate) fn compute_noise_volume<R: FmRegisters>(&self, regs: &R, am_offset: u32) -> i32 {
        let result = ((self.envelope_attenuation::<R>(regs, am_offset) ^ 0x3ff) << 1) as i32;
        if (regs.noise_state() & 1) != 0 { -result } else { result }
    }

    fn start_attack<R: FmRegisters>(&mut self, regs: &R, is_restart: bool) {
        if self.env_state == EnvelopeState::Attack {
            return;
        }
        self.env_state = EnvelopeState::Attack;
        if R::EG_HAS_SSG && !is_restart {
            let en = u8::from(regs.op_ssg_eg_enable(self.opoffs));
            let m = bit(regs.op_ssg_eg_mode(self.opoffs), 2) as u8;
            self.ssg_inverted = (en & m) != 0;
        }
        if !is_restart {
            self.phase = 0;
        }
        if self.cache.eg_rate[EnvelopeState::Attack as usize] >= 62 {
            self.env_attenuation = 0;
        }
    }

    fn start_release<R: FmRegisters>(&mut self) {
        if self.env_state >= EnvelopeState::Release {
            return;
        }
        self.env_state = EnvelopeState::Release;
        if R::EG_HAS_SSG && self.ssg_inverted {
            self.env_attenuation = (0x200u16.wrapping_sub(self.env_attenuation)) & 0x3ff;
            self.ssg_inverted = false;
        }
    }

    fn clock_keystate<R: FmRegisters>(&mut self, regs: &R, keystate: u32) {
        let ks = (keystate & 1) as u8;
        if (ks ^ self.key_state) != 0 {
            self.key_state = ks;
            if ks != 0 {
                if R::EG_HAS_DEPRESS && self.env_attenuation < 0x200 {
                    self.env_state = EnvelopeState::Depress;
                } else {
                    self.start_attack::<R>(regs, false);
                }
            } else {
                self.start_release::<R>();
            }
        }
    }

    fn clock_ssg_eg_state<R: FmRegisters>(&mut self, regs: &R) {
        if (self.env_attenuation & 0x200) == 0 {
            return;
        }
        let mode = regs.op_ssg_eg_mode(self.opoffs);
        if bit(mode, 0) != 0 {
            self.ssg_inverted = (bit(mode, 2) ^ bit(mode, 1)) != 0;
            if self.env_state != EnvelopeState::Attack {
                self.env_attenuation = if self.ssg_inverted { 0x200 } else { 0x3ff };
            }
        } else {
            self.ssg_inverted ^= bit(mode, 1) != 0;
            if self.env_state == EnvelopeState::Decay || self.env_state == EnvelopeState::Sustain {
                self.start_attack::<R>(regs, true);
            }
            if bit(mode, 1) == 0 {
                self.phase = 0;
            }
        }
        if self.env_state == EnvelopeState::Release {
            self.env_attenuation = 0x3ff;
        }
    }

    fn clock_envelope<R: FmRegisters>(&mut self, regs: &R, mut env_counter: u32) {
        if self.env_state == EnvelopeState::Attack && self.env_attenuation == 0 {
            self.env_state = EnvelopeState::Decay;
        }
        if self.env_state == EnvelopeState::Decay && u32::from(self.env_attenuation) >= self.cache.eg_sustain {
            self.env_state = EnvelopeState::Sustain;
        }

        let rate = u32::from(self.cache.eg_rate[self.env_state as usize]);
        let rate_shift = rate >> 2;
        env_counter = env_counter.wrapping_shl(rate_shift);
        if bitfield(env_counter, 0, 11) != 0 {
            return;
        }

        let relevant_bits = bitfield(env_counter, if rate_shift <= 11 { 11 } else { rate_shift }, 3);
        let increment = attenuation_increment(rate, relevant_bits);

        if self.env_state == EnvelopeState::Attack {
            if rate < 62 {
                let delta = ((!u32::from(self.env_attenuation)) * increment) >> 4;
                self.env_attenuation = self.env_attenuation.wrapping_add(delta as u16);
            }
        } else {
            if !regs.op_ssg_eg_enable(self.opoffs) {
                self.env_attenuation = self.env_attenuation.saturating_add(increment as u16);
            } else if self.env_attenuation < 0x200 {
                self.env_attenuation = self.env_attenuation.saturating_add((4 * increment) as u16);
            }

            if self.env_attenuation >= 0x400 {
                self.env_attenuation = 0x3ff;
            }

            if R::EG_HAS_DEPRESS && self.env_state == EnvelopeState::Depress && self.env_attenuation >= 0x200 {
                self.start_attack::<R>(regs, false);
            }
            if R::EG_HAS_REVERB && self.env_state == EnvelopeState::Release && self.env_attenuation >= 0xc0 {
                self.env_state = EnvelopeState::Reverb;
            }
        }
    }

    #[inline]
    fn clock_phase<R: FmRegisters>(&mut self, regs: &R, lfo_raw_pm: i32) {
        let mut phase_step = self.cache.phase_step;
        if phase_step == OpDataCache::PHASE_STEP_DYNAMIC {
            phase_step = regs.compute_phase_step(self.choffs, self.opoffs, &self.cache, lfo_raw_pm);
        }
        self.phase = self.phase.wrapping_add(phase_step);
    }

    #[inline]
    fn envelope_attenuation<R: FmRegisters>(&self, regs: &R, am_offset: u32) -> u32 {
        let mut result = u32::from(self.env_attenuation >> self.cache.eg_shift);
        if R::EG_HAS_SSG && self.ssg_inverted {
            result = 0x200u32.wrapping_sub(result) & 0x3ff;
        }
        if regs.op_lfo_am_enable(self.opoffs) {
            result += am_offset;
        }
        result += self.cache.total_level;
        result.min(0x3ff)
    }
}

#[derive(Clone)]
pub(crate) struct FmChannel {
    choffs: u32,
    feedback: [i16; 2],
    feedback_in: i16,
    op_idx: [Option<usize>; 4],
}

impl FmChannel {
    pub(crate) fn new(choffs: u32) -> Self {
        Self {
            choffs,
            feedback: [0, 0],
            feedback_in: 0,
            op_idx: [None; 4],
        }
    }

    pub(crate) fn reset(&mut self) {
        self.feedback = [0, 0];
        self.feedback_in = 0;
    }

    pub(crate) fn assign(&mut self, index: usize, op: Option<usize>, ops: &mut [FmOperator]) {
        self.op_idx[index] = op;
        if let Some(i) = op {
            ops[i].set_choffs(self.choffs);
        }
    }

    pub(crate) fn is4op<R: FmRegisters>(&self) -> bool {
        if R::DYNAMIC_OPS {
            self.op_idx[2].is_some()
        } else {
            R::OPERATORS / R::CHANNELS == 4
        }
    }

    pub(crate) fn keyonoff(&self, states: u32, kind: KeyonType, ops: &mut [FmOperator]) {
        for (opnum, maybe) in self.op_idx.iter().enumerate() {
            if let Some(idx) = maybe {
                ops[*idx].keyonoff(bit(states, opnum as u32), kind);
            }
        }
    }

    pub(crate) fn prepare<R: FmRegisters>(&self, regs: &mut R, ops: &mut [FmOperator]) -> bool {
        let mut active = false;
        for idx in self.op_idx.iter().flatten() {
            if ops[*idx].prepare(regs) {
                active = true;
            }
        }
        active
    }

    pub(crate) fn clock<R: FmRegisters>(&mut self, regs: &R, ops: &mut [FmOperator], env_counter: u32, lfo_raw_pm: i32) {
        self.feedback[0] = self.feedback[1];
        self.feedback[1] = self.feedback_in;
        for idx in self.op_idx.iter().flatten() {
            ops[*idx].clock(regs, env_counter, lfo_raw_pm);
        }
    }

    fn add_to_output<R: FmRegisters>(&self, regs: &R, output: &mut [i32; 4], value: i32) {
        if R::OUTPUTS == 1 || regs.ch_output_0(self.choffs) {
            output[0] += value;
        }
        if R::OUTPUTS >= 2 && regs.ch_output_1(self.choffs) {
            output[1] += value;
        }
        if R::OUTPUTS >= 3 && regs.ch_output_2(self.choffs) {
            output[2] += value;
        }
        if R::OUTPUTS >= 4 && regs.ch_output_3(self.choffs) {
            output[3] += value;
        }
    }

    pub(crate) fn output_2op<R: FmRegisters>(&mut self, regs: &R, ops: &[FmOperator], output: &mut [i32; 4], rshift: u32, clipmax: i32) {
        let Some(op0) = self.op_idx[0] else { return };
        let Some(op1) = self.op_idx[1] else { return };
        let am_offset = regs.lfo_am_offset(self.choffs);

        let mut opmod = 0i32;
        let feedback = regs.ch_feedback(self.choffs);
        if feedback != 0 {
            opmod = (i32::from(self.feedback[0]) + i32::from(self.feedback[1])) >> (10 - feedback);
        }

        let op1value = ops[op0].compute_volume(regs, ops[op0].phase().wrapping_add(opmod as u32), am_offset);
        self.feedback_in = op1value as i16;

        if regs.ch_output_any(self.choffs) == 0 {
            return;
        }

        let result = if (regs.ch_algorithm(self.choffs) & 1) == 0 {
            let mod_val = if R::MODULATOR_DELAY { i32::from(self.feedback[1]) } else { op1value } >> 1;
            ops[op1].compute_volume(regs, ops[op1].phase().wrapping_add(mod_val as u32), am_offset) >> rshift
        } else {
            let v0 = (if R::MODULATOR_DELAY { i32::from(self.feedback[1]) } else { op1value }) >> rshift;
            let v1 = ops[op1].compute_volume(regs, ops[op1].phase(), am_offset) >> rshift;
            clamp_i32(v0 + v1, -clipmax - 1, clipmax)
        };
        self.add_to_output(regs, output, result);
    }

    pub(crate) fn output_4op<R: FmRegisters>(&mut self, regs: &R, ops: &[FmOperator], output: &mut [i32; 4], rshift: u32, clipmax: i32) {
        let (Some(i0), Some(i1), Some(i2), Some(i3)) = (self.op_idx[0], self.op_idx[1], self.op_idx[2], self.op_idx[3]) else {
            return;
        };
        let am_offset = regs.lfo_am_offset(self.choffs);

        let mut opmod = 0i32;
        let feedback = regs.ch_feedback(self.choffs);
        if feedback != 0 {
            opmod = (i32::from(self.feedback[0]) + i32::from(self.feedback[1])) >> (10 - feedback);
        }

        let op1value = ops[i0].compute_volume(regs, ops[i0].phase().wrapping_add(opmod as u32), am_offset);
        self.feedback_in = op1value as i16;

        if regs.ch_output_any(self.choffs) == 0 {
            return;
        }

        const fn alg(op2in: u16, op3in: u16, op4in: u16, o1: u16, o2: u16, o3: u16) -> u16 {
            op2in | (op3in << 1) | (op4in << 4) | (o1 << 7) | (o2 << 8) | (o3 << 9)
        }
        const ALG_OPS: [u16; 12] = [
            alg(1,2,3, 0,0,0),
            alg(0,5,3, 0,0,0),
            alg(0,2,6, 0,0,0),
            alg(1,0,7, 0,0,0),
            alg(1,0,3, 0,1,0),
            alg(1,1,1, 0,1,1),
            alg(1,0,0, 0,1,1),
            alg(0,0,0, 1,1,1),
            alg(1,2,3, 0,0,0),
            alg(0,2,3, 1,0,0),
            alg(1,0,3, 0,1,0),
            alg(0,2,0, 1,0,1),
        ];
        let aops = u32::from(ALG_OPS[regs.ch_algorithm(self.choffs) as usize]);

        let mut opout = [0i32; 8];
        opout[1] = op1value;

        let mod2 = opout[bitfield(aops, 0, 1) as usize] >> 1;
        opout[2] = ops[i1].compute_volume(regs, ops[i1].phase().wrapping_add(mod2 as u32), am_offset);
        opout[5] = opout[1] + opout[2];

        let mod3 = opout[bitfield(aops, 1, 3) as usize] >> 1;
        opout[3] = ops[i2].compute_volume(regs, ops[i2].phase().wrapping_add(mod3 as u32), am_offset);
        opout[6] = opout[1] + opout[3];
        opout[7] = opout[2] + opout[3];

        let mut result = if regs.noise_enable() && self.choffs == 7 {
            ops[i3].compute_noise_volume(regs, am_offset)
        } else {
            let mod4 = opout[bitfield(aops, 4, 3) as usize] >> 1;
            ops[i3].compute_volume(regs, ops[i3].phase().wrapping_add(mod4 as u32), am_offset)
        };
        result >>= rshift;

        let clipmin = -clipmax - 1;
        if bit(aops, 7) != 0 {
            result = clamp_i32(result + (opout[1] >> rshift), clipmin, clipmax);
        }
        if bit(aops, 8) != 0 {
            result = clamp_i32(result + (opout[2] >> rshift), clipmin, clipmax);
        }
        if bit(aops, 9) != 0 {
            result = clamp_i32(result + (opout[3] >> rshift), clipmin, clipmax);
        }
        self.add_to_output(regs, output, result);
    }

    pub(crate) fn output_rhythm_ch6<R: FmRegisters>(&mut self, regs: &R, ops: &[FmOperator], output: &mut [i32; 4], rshift: u32) {
        let (Some(i0), Some(i1)) = (self.op_idx[0], self.op_idx[1]) else { return };
        let am_offset = regs.lfo_am_offset(self.choffs);
        let mut opmod = 0i32;
        let feedback = regs.ch_feedback(self.choffs);
        if feedback != 0 {
            opmod = (i32::from(self.feedback[0]) + i32::from(self.feedback[1])) >> (10 - feedback);
        }
        let opout1 = ops[i0].compute_volume(regs, ops[i0].phase().wrapping_add(opmod as u32), am_offset);
        self.feedback_in = opout1 as i16;
        let mod_val = if (regs.ch_algorithm(self.choffs) & 1) != 0 { 0 } else { opout1 >> 1 };
        let result = ops[i1].compute_volume(regs, ops[i1].phase().wrapping_add(mod_val as u32), am_offset) >> rshift;
        self.add_to_output(regs, output, result * 2);
    }

    pub(crate) fn output_rhythm_ch7<R: FmRegisters>(&self, regs: &R, ops: &[FmOperator], phase_select: u32, output: &mut [i32; 4], rshift: u32, clipmax: i32) {
        let (Some(i0), Some(i1)) = (self.op_idx[0], self.op_idx[1]) else { return };
        let am_offset = regs.lfo_am_offset(self.choffs);
        let noise_state = regs.noise_state() & 1;
        let phase_hh = (phase_select << 9) | (0xd0 >> (2 * (noise_state ^ phase_select)));
        let mut result = ops[i0].compute_volume(regs, phase_hh, am_offset) >> rshift;
        let op13phase = ops[i0].phase();
        let phase_sd = (0x100 << bit(op13phase, 8)) ^ (noise_state << 8);
        result += ops[i1].compute_volume(regs, phase_sd, am_offset) >> rshift;
        result = clamp_i32(result, -clipmax - 1, clipmax);
        self.add_to_output(regs, output, result * 2);
    }

    pub(crate) fn output_rhythm_ch8<R: FmRegisters>(&self, regs: &R, ops: &[FmOperator], phase_select: u32, output: &mut [i32; 4], rshift: u32, clipmax: i32) {
        let (Some(i0), Some(i1)) = (self.op_idx[0], self.op_idx[1]) else { return };
        let am_offset = regs.lfo_am_offset(self.choffs);
        let mut result = ops[i0].compute_volume(regs, ops[i0].phase(), am_offset) >> rshift;
        let phase_tc = 0x100 | (phase_select << 9);
        result += ops[i1].compute_volume(regs, phase_tc, am_offset) >> rshift;
        result = clamp_i32(result, -clipmax - 1, clipmax);
        self.add_to_output(regs, output, result * 2);
    }
}

pub(crate) struct FmEngine<R: FmRegisters> {
    pub(crate) regs: R,
    env_counter: u32,
    clock_prescale: u32,
    active_channels: u32,
    modified_channels: u32,
    prepare_count: u32,
    channels: Vec<FmChannel>,
    operators: Vec<FmOperator>,
}

impl<R: FmRegisters> FmEngine<R> {
    pub(crate) fn new(regs: R) -> Self {
        let mut channels = Vec::with_capacity(R::CHANNELS);
        for chnum in 0..R::CHANNELS {
            channels.push(FmChannel::new(R::channel_offset(chnum)));
        }
        let mut operators = Vec::with_capacity(R::OPERATORS);
        for opnum in 0..R::OPERATORS {
            operators.push(FmOperator::new(R::operator_offset(opnum)));
        }
        let mut engine = Self {
            regs,
            env_counter: 0,
            clock_prescale: R::DEFAULT_PRESCALE,
            active_channels: R::ALL_CHANNELS,
            modified_channels: R::ALL_CHANNELS,
            prepare_count: 0,
            channels,
            operators,
        };
        engine.assign_operators();
        engine
    }

    pub(crate) fn reset(&mut self) {
        self.regs.reset();
        for ch in &mut self.channels {
            ch.reset();
        }
        for op in &mut self.operators {
            op.reset();
        }
        self.env_counter = 0;
        self.active_channels = R::ALL_CHANNELS;
        self.modified_channels = R::ALL_CHANNELS;
        self.prepare_count = 0;
        self.assign_operators();
    }

    pub(crate) fn sample_rate(&self, baseclock: u32) -> u32 {
        baseclock / (self.clock_prescale * R::OPERATORS as u32)
    }

    pub(crate) fn write(&mut self, regnum: u16, data: u8) {
        self.modified_channels = R::ALL_CHANNELS;
        if let Some((keyon_channel, keyon_opmask)) = self.regs.write(regnum, data) {
            if (keyon_channel as usize) < R::CHANNELS {
                self.channels[keyon_channel as usize].keyonoff(keyon_opmask, KeyonType::Normal, &mut self.operators);
            } else if R::CHANNELS >= 9 && keyon_channel == RHYTHM_CHANNEL {
                self.channels[6].keyonoff(if bit(keyon_opmask, 4) != 0 { 3 } else { 0 }, KeyonType::Rhythm, &mut self.operators);
                self.channels[7].keyonoff(bit(keyon_opmask, 0) | (bit(keyon_opmask, 3) << 1), KeyonType::Rhythm, &mut self.operators);
                self.channels[8].keyonoff(bit(keyon_opmask, 2) | (bit(keyon_opmask, 1) << 1), KeyonType::Rhythm, &mut self.operators);
            }
        }
    }

    pub(crate) fn clock(&mut self, chanmask: u32) {
        if self.modified_channels != 0 || self.prepare_count >= 4096 {
            if R::DYNAMIC_OPS {
                self.assign_operators();
            }
            self.active_channels = 0;
            for (chnum, ch) in self.channels.iter().enumerate() {
                if bit(chanmask, chnum as u32) != 0 && ch.prepare(&mut self.regs, &mut self.operators) {
                    self.active_channels |= 1 << chnum;
                }
            }
            self.modified_channels = 0;
            self.prepare_count = 0;
        } else {
            self.prepare_count += 1;
        }

        if R::EG_CLOCK_DIVIDER == 1 {
            self.env_counter = self.env_counter.wrapping_add(4);
        } else {
            self.env_counter = self.env_counter.wrapping_add(1);
            if (self.env_counter & 3) == R::EG_CLOCK_DIVIDER {
                self.env_counter = self.env_counter.wrapping_add(4 - R::EG_CLOCK_DIVIDER);
            }
        }

        let lfo_raw_pm = self.regs.clock_noise_and_lfo();
        for (chnum, ch) in self.channels.iter_mut().enumerate() {
            if bit(chanmask, chnum as u32) != 0 {
                ch.clock(&self.regs, &mut self.operators, self.env_counter, lfo_raw_pm);
            }
        }
    }

    pub(crate) fn output(&mut self, output: &mut [i32; 4], rshift: u32, clipmax: i32, chanmask: u32) {
        let active_mask = chanmask & self.active_channels;
        if self.regs.rhythm_enable() && R::CHANNELS >= 9 {
            let op13phase = self.operators[13].phase();
            let op17phase = self.operators[17].phase();
            let phase_select = (bit(op13phase, 2) ^ bit(op13phase, 7))
                | bit(op13phase, 3)
                | (bit(op17phase, 5) ^ bit(op17phase, 3));

            for (chnum, ch) in self.channels.iter_mut().enumerate() {
                if bit(active_mask, chnum as u32) != 0 {
                    match chnum {
                        6 => ch.output_rhythm_ch6(&self.regs, &self.operators, output, rshift),
                        7 => ch.output_rhythm_ch7(&self.regs, &self.operators, phase_select, output, rshift, clipmax),
                        8 => ch.output_rhythm_ch8(&self.regs, &self.operators, phase_select, output, rshift, clipmax),
                        _ if ch.is4op::<R>() => ch.output_4op(&self.regs, &self.operators, output, rshift, clipmax),
                        _ => ch.output_2op(&self.regs, &self.operators, output, rshift, clipmax),
                    }
                }
            }
        } else {
            for (chnum, ch) in self.channels.iter_mut().enumerate() {
                if bit(active_mask, chnum as u32) != 0 {
                    if ch.is4op::<R>() {
                        ch.output_4op(&self.regs, &self.operators, output, rshift, clipmax);
                    } else {
                        ch.output_2op(&self.regs, &self.operators, output, rshift, clipmax);
                    }
                }
            }
        }
    }

    fn assign_operators(&mut self) {
        let mut map = [0u32; 18];
        self.regs.operator_map(&mut map[..R::CHANNELS]);
        for (chnum, ch) in self.channels.iter_mut().enumerate() {
            for index in 0..4 {
                let opnum = bitfield(map[chnum], (8 * index) as u32, 8);
                let op = if opnum == 0xff { None } else { Some(opnum as usize) };
                ch.assign(index, op, &mut self.operators);
            }
        }
    }
}
