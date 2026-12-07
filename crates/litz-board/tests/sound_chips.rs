//! The builtin sound chips on a real board: a manifest puts each part on pins,
//! the diagram wires its bus and its audio output, and the runtime reports what
//! the part hears and drives.

use litz_board::{Board, FlatBoard};
use litz_catalog::Registry;
use litz_core::{Drive, Level, PartState, Tick};
use litz_diagram::Circuit;

const BOARD: &str = r#"{"id":"esp","type":"board-esp32-c3-devkitm-1","attrs":{}}"#;
const BUZZER: &str = r#"{"id":"buzz","type":"litz-buzzer","attrs":{"buzzerType":"passive"}}"#;

fn circuit(parts: &[&str], connections: &[&str]) -> Circuit {
    let json = [
        r#"{"version":1,"parts":["#,
        &parts.join(","),
        r#"],"connections":["#,
        &connections.join(","),
        r#"]}"#,
    ]
    .concat();
    Circuit::from_json(&json).unwrap()
}

fn board(parts: &[&str], connections: &[&str]) -> Board {
    let circuit = circuit(parts, connections);
    let registry = Registry::builtin();
    Board::new(FlatBoard::build(&circuit, &registry).expect("the diagram flattens"))
        .expect("the board builds")
}

fn part(id: &str, type_key: &str, attrs: &str) -> String {
    format!(r#"{{"id":"{id}","type":"{type_key}","attrs":{attrs}}}"#)
}

fn wire(from: &str, to: &str) -> String {
    format!(r#"["{from}","{to}","",[]]"#)
}

fn set(board: &mut Board, gpio: u8, level: Level, now: Tick) {
    board.set_chip_output(gpio, Drive::strong(level), now);
}

fn data_byte(board: &mut Board, gpios: [u8; 8], byte: u8, now: &mut Tick) {
    for (bit, gpio) in gpios.iter().enumerate() {
        *now += 1_000;
        set(
            board,
            *gpio,
            if byte & (1 << bit) != 0 {
                Level::High
            } else {
                Level::Low
            },
            *now,
        );
    }
}

fn pulse(board: &mut Board, gpio: u8, now: &mut Tick) {
    *now += 1_000;
    set(board, gpio, Level::Low, *now);
    *now += 1_000;
    set(board, gpio, Level::High, *now);
    *now += 1_000;
    set(board, gpio, Level::Low, *now);
}

const SN_DATA: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

fn sn_write(board: &mut Board, byte: u8, now: &mut Tick) {
    data_byte(board, SN_DATA, byte, now);
    pulse(board, 10, now);
}

#[test]
fn a_sn76489_plays_a_440_hz_tone_through_a_passive_buzzer() {
    let psg = part("psg", "litz-sn76489", "{}");
    let mut board = board(
        &[BOARD, &psg, BUZZER],
        &[
            &wire("esp:GPIO0", "psg:D0"),
            &wire("esp:GPIO1", "psg:D1"),
            &wire("esp:GPIO2", "psg:D2"),
            &wire("esp:GPIO3", "psg:D3"),
            &wire("esp:GPIO4", "psg:D4"),
            &wire("esp:GPIO5", "psg:D5"),
            &wire("esp:GPIO6", "psg:D6"),
            &wire("esp:GPIO7", "psg:D7"),
            &wire("esp:GPIO10", "psg:WE"),
            &wire("esp:GND.1", "psg:CE"),
            &wire("esp:3V3", "psg:VCC"),
            &wire("esp:GND.1", "psg:GND"),
            &wire("psg:AUDIO", "buzz:1"),
            &wire("buzz:2", "esp:GND.1"),
        ],
    );
    set(&mut board, 10, Level::Low, 0);
    let mut now = 0;
    sn_write(&mut board, 0x80 | 0x0e, &mut now); // channel 0 tone low nibble
    sn_write(&mut board, 0x0f, &mut now); // high six bits: 0x0fe
    sn_write(&mut board, 0x90, &mut now); // channel 0 volume, full
    assert_eq!(
        board.state("psg"),
        Some(PartState::Tone {
            sounding: true,
            hz: 440
        })
    );

    // A square wave toggles at twice its frequency, so two half-periods make
    // one rising edge at the buzzer.
    let first = board.next_event().expect("the tone schedules an edge");
    board.advance_to(first);
    let second = board
        .next_event()
        .expect("the tone schedules the next edge");
    board.advance_to(second);
    assert_eq!(
        board.state("buzz"),
        Some(PartState::Tone {
            sounding: true,
            hz: 440
        })
    );
}

const YM_DATA: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

fn ym_write(board: &mut Board, address: u8, value: u8, now: &mut Tick) {
    data_byte(board, YM_DATA, address, now);
    set(board, 10, Level::Low, *now); // A0 = address
    pulse(board, 18, now); // /WR
    data_byte(board, YM_DATA, value, now);
    set(board, 10, Level::High, *now); // A0 = data
    pulse(board, 18, now); // /WR
}

#[test]
fn a_ym3812_plays_a_440_hz_tone_and_answers_a_status_read() {
    let opl = part("opl", "litz-ym3812", "{}");
    let dac = part("dac", "litz-ym3014b", r#"{"supply":"3.3"}"#);
    let spk = part("spk", "litz-speaker", r#"{"power":"0.5","resistance":"8"}"#);
    let mut board = board(
        &[BOARD, &opl, &dac, &spk],
        &[
            &wire("esp:GPIO0", "opl:D0"),
            &wire("esp:GPIO1", "opl:D1"),
            &wire("esp:GPIO2", "opl:D2"),
            &wire("esp:GPIO3", "opl:D3"),
            &wire("esp:GPIO4", "opl:D4"),
            &wire("esp:GPIO5", "opl:D5"),
            &wire("esp:GPIO6", "opl:D6"),
            &wire("esp:GPIO7", "opl:D7"),
            &wire("esp:GPIO10", "opl:A0"),
            &wire("esp:GPIO18", "opl:WR"),
            &wire("esp:GPIO19", "opl:RD"),
            &wire("esp:GPIO20", "opl:CS"),
            &wire("esp:3V3", "opl:VCC"),
            &wire("esp:GND.1", "opl:GND"),
            &wire("esp:3V3", "dac:VDD"),
            &wire("esp:GND.1", "dac:GND"),
            &wire("opl:MO", "dac:SD"),
            &wire("opl:SY", "dac:CLOCK"),
            &wire("opl:SH", "dac:LOAD"),
            &wire("dac:OUT", "spk:1"),
            &wire("spk:2", "esp:GND.1"),
        ],
    );
    // /CS tied low, /RD released, /WR idle high.
    set(&mut board, 20, Level::Low, 0);
    set(&mut board, 19, Level::High, 0);
    set(&mut board, 18, Level::High, 0);
    set(&mut board, 10, Level::Low, 0);

    let mut now = 0;
    for (address, value) in [
        (0x20, 0x21), // modulator mult = 1, sustaining
        (0x23, 0x21), // carrier mult = 1, sustaining
        (0x40, 0x3f), // modulator silent
        (0x43, 0x00), // carrier loud
        (0x60, 0xf0), // fast attack
        (0x63, 0xf0),
        (0x80, 0x00),
        (0x83, 0x0f), // fastest release
        (0xc0, 0x00), // FM, no feedback
        (0xa0, 0x44), // A4: fnum 0x244
        (0xb0, 0x32), // key-on, block 4
    ] {
        ym_write(&mut board, address, value, &mut now);
    }
    assert_eq!(
        board.state("opl"),
        Some(PartState::Tone {
            sounding: true,
            hz: 440
        })
    );

    // A status read: the MCU releases the data bus, then /CS and /RD low with
    // A0 low make the chip drive 0x06.
    for gpio in YM_DATA {
        board.set_chip_output(gpio, Drive::HIGH_Z, now);
    }
    set(&mut board, 10, Level::Low, now);
    set(&mut board, 19, Level::Low, now);
    let levels = board.input_levels();
    assert_eq!(
        levels
            .iter()
            .find(|(pin, _)| *pin == 2)
            .map(|(_, level)| *level),
        Some(Level::High),
        "D2 reads 0x06"
    );

    // Release the bus and let the audio clock run into the DAC. The chip sends
    // a 16-bit frame every 72 master clocks, so step in pieces a little under
    // one sample long instead of jumping over dozens of serial edges at once.
    set(&mut board, 19, Level::High, now);
    let step = 24_000; // 24 µs, a bit over one 20 µs sample
    while now < 10_000_000 {
        now += step;
        board.advance_to(now);
        assert_eq!(
            board.state("opl"),
            Some(PartState::Tone {
                sounding: true,
                hz: 440,
            }),
            "at {now} ns"
        );
    }
    let Some(PartState::Speaker {
        sounding,
        milliwatts,
        ..
    }) = board.state("spk")
    else {
        panic!("the speaker reports: {:?}", board.state("spk"));
    };
    assert!(sounding, "the DAC output reaches the speaker");
    assert!(milliwatts > 10, "the tone drives {milliwatts} mW");
}

const AY_DATA: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];
const AY_BDIR: u8 = 10;
const AY_BC1: u8 = 18;
const AY_BC2: u8 = 19;

fn ay_write(board: &mut Board, register: u8, value: u8, now: &mut Tick) {
    // Idle: BDIR low, BC2 low, BC1 low.
    set(board, AY_BDIR, Level::Low, *now);
    set(board, AY_BC2, Level::Low, *now);
    set(board, AY_BC1, Level::Low, *now);
    *now += 1_000;
    data_byte(board, AY_DATA, register, now);
    // BDIR high, BC2 low, BC1 low latches the register number.
    set(board, AY_BDIR, Level::High, *now);
    *now += 1_000;
    set(board, AY_BDIR, Level::Low, *now);
    *now += 1_000;
    data_byte(board, AY_DATA, value, now);
    // BDIR high, BC2 high, BC1 low writes the value.
    set(board, AY_BC2, Level::High, *now);
    *now += 1_000;
    set(board, AY_BDIR, Level::High, *now);
    *now += 1_000;
    set(board, AY_BDIR, Level::Low, *now);
    *now += 1_000;
}

#[test]
fn an_ay_3_8910_plays_a_440_hz_tone_through_its_channel_a_output() {
    let psg = part("ay", "litz-ay-3-8910", "{}");
    let spk = part("spk", "litz-speaker", r#"{"power":"0.5","resistance":"8"}"#);
    let mut board = board(
        &[BOARD, &psg, &spk],
        &[
            &wire("esp:GPIO0", "ay:D0"),
            &wire("esp:GPIO1", "ay:D1"),
            &wire("esp:GPIO2", "ay:D2"),
            &wire("esp:GPIO3", "ay:D3"),
            &wire("esp:GPIO4", "ay:D4"),
            &wire("esp:GPIO5", "ay:D5"),
            &wire("esp:GPIO6", "ay:D6"),
            &wire("esp:GPIO7", "ay:D7"),
            &wire("esp:GPIO10", "ay:BDIR"),
            &wire("esp:GPIO18", "ay:BC1"),
            &wire("esp:GPIO19", "ay:BC2"),
            &wire("esp:3V3", "ay:VCC"),
            &wire("esp:3V3", "ay:/RESET"),
            &wire("esp:GND.1", "ay:GND"),
            &wire("ay:OUTA", "spk:1"),
            &wire("spk:2", "esp:GND.1"),
        ],
    );
    set(&mut board, AY_BDIR, Level::Low, 0);
    set(&mut board, AY_BC1, Level::Low, 0);
    set(&mut board, AY_BC2, Level::Low, 0);

    let mut now = 0;
    ay_write(&mut board, 0, 0xfe, &mut now); // channel A period low byte
    ay_write(&mut board, 1, 0x00, &mut now); // high nibble: 0x0fe = 254
    ay_write(&mut board, 7, 0x38, &mut now); // tone on all channels, noise off
    ay_write(&mut board, 8, 0x0f, &mut now); // channel A at full volume
    assert_eq!(
        board.state("ay"),
        Some(PartState::Tone {
            sounding: true,
            hz: 440
        })
    );

    board
        .start_audio_capture(None)
        .expect("the speaker is a capture target");
    for _ in 0..1_000 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let samples = board.take_audio().expect("a capture was running");
    assert!(
        samples.len() >= 47_000,
        "one second at 48 kHz is {} samples",
        samples.len()
    );
    let peak = samples.iter().map(|sample| sample.abs()).max().unwrap_or(0);
    assert!(peak > 500, "channel A carries the tone, peak {peak}");

    let Some(PartState::Speaker { sounding, hz, .. }) = board.state("spk") else {
        panic!("the speaker reports: {:?}", board.state("spk"));
    };
    assert!(sounding, "the coil hears the tone");
    assert!((hz as i32 - 440).abs() <= 10, "the speaker hears {hz} Hz");
}

const SID_DATA: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

const SID_ADDRESS: [u8; 5] = [8, 9, 10, 20, 21];

fn sid_write(board: &mut Board, address: u8, value: u8, now: &mut Tick) {
    for (bit, gpio) in SID_ADDRESS.iter().enumerate() {
        set(
            board,
            *gpio,
            if address & (1 << bit) != 0 {
                Level::High
            } else {
                Level::Low
            },
            *now,
        );
    }
    data_byte(board, SID_DATA, value, now);
    set(board, 18, Level::Low, *now); // R/W low: write, /CS is tied low
    *now += 1_000;
    set(board, 19, Level::High, *now); // PHI2 rising edge latches the write
    *now += 1_000;
    set(board, 19, Level::Low, *now);
    *now += 1_000;
}

#[test]
fn a_6581_sid_plays_a_440_hz_tone_through_its_audio_output() {
    let sid = part("sid", "litz-sid-6581", "{}");
    let spk = part("spk", "litz-speaker", r#"{"power":"0.5","resistance":"8"}"#);
    let mut board = board(
        &[BOARD, &sid, &spk],
        &[
            &wire("esp:GPIO0", "sid:D0"),
            &wire("esp:GPIO1", "sid:D1"),
            &wire("esp:GPIO2", "sid:D2"),
            &wire("esp:GPIO3", "sid:D3"),
            &wire("esp:GPIO4", "sid:D4"),
            &wire("esp:GPIO5", "sid:D5"),
            &wire("esp:GPIO6", "sid:D6"),
            &wire("esp:GPIO7", "sid:D7"),
            &wire("esp:GPIO8", "sid:A0"),
            &wire("esp:GPIO9", "sid:A1"),
            &wire("esp:GPIO10", "sid:A2"),
            &wire("esp:GPIO20", "sid:A3"),
            &wire("esp:GPIO21", "sid:A4"),
            &wire("esp:GPIO19", "sid:PHI2"),
            &wire("esp:GPIO18", "sid:R/W"),
            &wire("esp:GND.1", "sid:/CS"),
            &wire("esp:3V3", "sid:VCC"),
            &wire("esp:3V3", "sid:VDD"),
            &wire("esp:GND.1", "sid:GND"),
            &wire("sid:AUDIO OUT", "spk:1"),
            &wire("spk:2", "esp:GND.1"),
        ],
    );
    set(&mut board, 19, Level::Low, 0);
    set(&mut board, 18, Level::High, 0);

    let mut now = 0;
    // Voice 1 frequency 7491: 7491 * 985248 / 16777216 = 440 Hz.
    sid_write(&mut board, 0x00, 0x43, &mut now);
    sid_write(&mut board, 0x01, 0x1d, &mut now);
    sid_write(&mut board, 0x05, 0x09, &mut now); // attack 0, decay 9
    sid_write(&mut board, 0x06, 0xf0, &mut now); // sustain 15, release 0
    sid_write(&mut board, 0x18, 0x0f, &mut now); // full volume
    sid_write(&mut board, 0x04, 0x21, &mut now); // gate on, sawtooth
    assert_eq!(
        board.state("sid"),
        Some(PartState::Tone {
            sounding: true,
            hz: 440
        })
    );

    for _ in 0..1_000 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let Some(PartState::Speaker { sounding, hz, .. }) = board.state("spk") else {
        panic!("the speaker reports: {:?}", board.state("spk"));
    };
    assert!(sounding, "the SID output reaches the speaker");
    assert!((hz as i32 - 440).abs() <= 10, "the speaker hears {hz} Hz");
}

const OPLL_DATA: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

fn ym2413_write(board: &mut Board, address: u8, value: u8, now: &mut Tick) {
    set(board, 8, Level::Low, *now); // A0 low: register address
    data_byte(board, OPLL_DATA, address, now);
    *now += 1_000;
    set(board, 18, Level::Low, *now); // /WE falling edge latches
    *now += 1_000;
    set(board, 18, Level::High, *now);
    set(board, 8, Level::High, *now); // A0 high: register data
    data_byte(board, OPLL_DATA, value, now);
    *now += 1_000;
    set(board, 18, Level::Low, *now);
    *now += 1_000;
    set(board, 18, Level::High, *now);
    *now += 1_000;
}

#[test]
fn a_ym2413_plays_a_440_hz_tone_through_its_melody_output() {
    let opll = part("opll", "litz-ym2413", "{}");
    let spk = part("spk", "litz-speaker", r#"{"power":"0.5","resistance":"8"}"#);
    let mut board = board(
        &[BOARD, &opll, &spk],
        &[
            &wire("esp:GPIO0", "opll:D0"),
            &wire("esp:GPIO1", "opll:D1"),
            &wire("esp:GPIO2", "opll:D2"),
            &wire("esp:GPIO3", "opll:D3"),
            &wire("esp:GPIO4", "opll:D4"),
            &wire("esp:GPIO5", "opll:D5"),
            &wire("esp:GPIO6", "opll:D6"),
            &wire("esp:GPIO7", "opll:D7"),
            &wire("esp:GPIO8", "opll:A0"),
            &wire("esp:GPIO18", "opll:/WE"),
            &wire("esp:GND.1", "opll:/CS"),
            &wire("esp:3V3", "opll:/IC"),
            &wire("esp:3V3", "opll:VCC"),
            &wire("esp:GND.1", "opll:GND"),
            &wire("opll:MO", "spk:1"),
            &wire("spk:2", "esp:GND.1"),
        ],
    );
    set(&mut board, 18, Level::High, 0);
    set(&mut board, 8, Level::Low, 0);

    let mut now = 0;
    ym2413_write(&mut board, 0x30, 0x10, &mut now); // ROM violin, full volume
    ym2413_write(&mut board, 0x10, 0x22, &mut now); // F-number: 0x122
    ym2413_write(&mut board, 0x20, 0x19, &mut now); // block 4, key on
    assert_eq!(
        board.state("opll"),
        Some(PartState::Tone {
            sounding: true,
            hz: 440
        })
    );

    for _ in 0..1_000 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let Some(PartState::Speaker { sounding, hz, .. }) = board.state("spk") else {
        panic!("the speaker reports: {:?}", board.state("spk"));
    };
    assert!(sounding, "the OPLL output reaches the speaker");
    assert!((hz as i32 - 440).abs() <= 10, "the speaker hears {hz} Hz");
}

const POKEY_DATA: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];
const POKEY_ADDRESS: [u8; 4] = [8, 9, 10, 20];

fn pokey_write(board: &mut Board, register: u8, value: u8, now: &mut Tick) {
    for (bit, gpio) in POKEY_ADDRESS.iter().enumerate() {
        set(
            board,
            *gpio,
            if register & (1 << bit) != 0 {
                Level::High
            } else {
                Level::Low
            },
            *now,
        );
    }
    data_byte(board, POKEY_DATA, value, now);
    set(board, 18, Level::Low, *now);
    *now += 1_000;
    set(board, 19, Level::High, *now);
    *now += 1_000;
    set(board, 19, Level::Low, *now);
    *now += 1_000;
}

#[test]
fn a_pokey_plays_its_channel_one_tone_through_the_audio_pin() {
    let pokey = part("pokey", "litz-pokey", "{}");
    let spk = part("spk", "litz-speaker", r#"{"power":"0.5","resistance":"8"}"#);
    let mut board = board(
        &[BOARD, &pokey, &spk],
        &[
            &wire("esp:GPIO0", "pokey:D0"),
            &wire("esp:GPIO1", "pokey:D1"),
            &wire("esp:GPIO2", "pokey:D2"),
            &wire("esp:GPIO3", "pokey:D3"),
            &wire("esp:GPIO4", "pokey:D4"),
            &wire("esp:GPIO5", "pokey:D5"),
            &wire("esp:GPIO6", "pokey:D6"),
            &wire("esp:GPIO7", "pokey:D7"),
            &wire("esp:GPIO8", "pokey:A0"),
            &wire("esp:GPIO9", "pokey:A1"),
            &wire("esp:GPIO10", "pokey:A2"),
            &wire("esp:GPIO20", "pokey:A3"),
            &wire("esp:GPIO18", "pokey:R/W"),
            &wire("esp:GPIO19", "pokey:PHI2"),
            &wire("esp:GND.1", "pokey:/CS0"),
            &wire("esp:3V3", "pokey:CS1"),
            &wire("esp:3V3", "pokey:VCC"),
            &wire("esp:GND.1", "pokey:VSS"),
            &wire("pokey:AUD", "spk:1"),
            &wire("spk:2", "esp:GND.1"),
        ],
    );
    set(&mut board, 18, Level::High, 0);
    set(&mut board, 19, Level::Low, 0);

    let mut now = 0;
    pokey_write(&mut board, 0x0f, 0x03, &mut now); // SKCTL: enable the audio counters
    pokey_write(&mut board, 0x00, 0x03, &mut now); // divider 3: 7989 Hz
    pokey_write(&mut board, 0x01, 0xaf, &mut now); // pure tone, full volume
    assert_eq!(
        board.state("pokey"),
        Some(PartState::Tone {
            sounding: true,
            hz: 7990
        })
    );

    for _ in 0..1_000 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let Some(PartState::Speaker { sounding, hz, .. }) = board.state("spk") else {
        panic!("the speaker reports: {:?}", board.state("spk"));
    };
    assert!(sounding, "POKEY's AUD pin reaches the speaker");
    assert!((hz as i32 - 7990).abs() <= 60, "the speaker hears {hz} Hz");
}

const SAA_DATA: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

fn saa_write(board: &mut Board, register: u8, value: u8, now: &mut Tick) {
    set(board, 8, Level::High, *now); // A0 high: register select
    data_byte(board, SAA_DATA, register, now);
    set(board, 9, Level::Low, *now);
    *now += 1_000;
    set(board, 9, Level::High, *now);
    set(board, 8, Level::Low, *now); // A0 low: register data
    data_byte(board, SAA_DATA, value, now);
    set(board, 9, Level::Low, *now);
    *now += 1_000;
    set(board, 9, Level::High, *now);
    *now += 1_000;
}

#[test]
fn a_saa1099_plays_a_440_hz_tone_on_both_stereo_outputs() {
    let saa = part("saa", "litz-saa1099", "{}");
    let left_spk = part(
        "left",
        "litz-speaker",
        r#"{"power":"0.5","resistance":"8"}"#,
    );
    let right_spk = part(
        "right",
        "litz-speaker",
        r#"{"power":"0.5","resistance":"8"}"#,
    );
    let mut board = board(
        &[BOARD, &saa, &left_spk, &right_spk],
        &[
            &wire("esp:GPIO0", "saa:D0"),
            &wire("esp:GPIO1", "saa:D1"),
            &wire("esp:GPIO2", "saa:D2"),
            &wire("esp:GPIO3", "saa:D3"),
            &wire("esp:GPIO4", "saa:D4"),
            &wire("esp:GPIO5", "saa:D5"),
            &wire("esp:GPIO6", "saa:D6"),
            &wire("esp:GPIO7", "saa:D7"),
            &wire("esp:GPIO8", "saa:A0"),
            &wire("esp:GPIO9", "saa:/WR"),
            &wire("esp:GND.1", "saa:/CS"),
            &wire("esp:3V3", "saa:VDD"),
            &wire("esp:GND.1", "saa:GND"),
            &wire("saa:OUTL", "left:1"),
            &wire("left:2", "esp:GND.1"),
            &wire("saa:OUTR", "right:1"),
            &wire("right:2", "esp:GND.1"),
        ],
    );
    set(&mut board, 9, Level::High, 0);
    set(&mut board, 8, Level::Low, 0);

    let mut now = 0;
    saa_write(&mut board, 0x08, 0xe3, &mut now); // channel 0 frequency 227
    saa_write(&mut board, 0x00, 0xff, &mut now); // both amplitudes at maximum
    saa_write(&mut board, 0x10, 0x03, &mut now); // channel 0 octave 3
    saa_write(&mut board, 0x14, 0x01, &mut now); // channel 0 tone on
    saa_write(&mut board, 0x18, 0x00, &mut now); // envelope 0 off: fixed amplitude
    saa_write(&mut board, 0x1c, 0x01, &mut now); // enable the generator
    // With an 8 MHz clock, octave 3 and 227 give 8 MHz / (2 * 284 * 32) = 440 Hz.
    let state = board.state("saa");
    let Some(PartState::Tone { sounding, hz }) = state else {
        panic!("the SAA1099 reports: {state:?}");
    };
    assert!(sounding, "the SAA1099 is generating");
    assert!((hz as i32 - 440).abs() <= 2, "the divider runs at {hz} Hz");

    board
        .start_audio_capture(Some("saa"))
        .expect("the SAA1099 has a stereo output pair");
    assert_eq!(board.audio_channels(), 2);
    for _ in 0..1_000 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let samples = board.take_audio().expect("a capture was running");
    assert!(
        samples.len() >= 2 * 48_000 && samples.len().is_multiple_of(2),
        "one second of interleaved stereo is {} samples",
        samples.len()
    );
    let left = samples
        .iter()
        .step_by(2)
        .map(|sample| i32::from(*sample).abs())
        .max()
        .unwrap_or(0);
    let right = samples
        .iter()
        .skip(1)
        .step_by(2)
        .map(|sample| i32::from(*sample).abs())
        .max()
        .unwrap_or(0);
    assert!(left > 500, "the left output carries the tone, peak {left}");
    assert!(
        right > 500,
        "the right output carries the tone, peak {right}"
    );
}

const OPL3_DATA: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

fn opl3_write(board: &mut Board, a1: bool, address: u8, value: u8, now: &mut Tick) {
    set(board, 9, if a1 { Level::High } else { Level::Low }, *now);
    set(board, 8, Level::Low, *now); // A0 low: address
    data_byte(board, OPL3_DATA, address, now);
    set(board, 18, Level::Low, *now);
    *now += 1_000;
    set(board, 18, Level::High, *now); // /WR rising latches
    *now += 1_000;
    set(board, 8, Level::High, *now); // A0 high: data
    data_byte(board, OPL3_DATA, value, now);
    set(board, 18, Level::Low, *now);
    *now += 1_000;
    set(board, 18, Level::High, *now);
    *now += 1_000;
}

#[test]
fn a_ymf262_plays_a_440_hz_tone_on_both_yac512_channels() {
    let opl3 = part("opl3", "litz-ymf262", "{}");
    let dac = part("dac", "litz-yac512", r#"{"supply":"3.3"}"#);
    let left = part(
        "left",
        "litz-speaker",
        r#"{"power":"0.5","resistance":"8"}"#,
    );
    let right = part(
        "right",
        "litz-speaker",
        r#"{"power":"0.5","resistance":"8"}"#,
    );
    let mut board = board(
        &[BOARD, &opl3, &dac, &left, &right],
        &[
            &wire("esp:GPIO0", "opl3:D0"),
            &wire("esp:GPIO1", "opl3:D1"),
            &wire("esp:GPIO2", "opl3:D2"),
            &wire("esp:GPIO3", "opl3:D3"),
            &wire("esp:GPIO4", "opl3:D4"),
            &wire("esp:GPIO5", "opl3:D5"),
            &wire("esp:GPIO6", "opl3:D6"),
            &wire("esp:GPIO7", "opl3:D7"),
            &wire("esp:GPIO8", "opl3:A0"),
            &wire("esp:GPIO9", "opl3:A1"),
            &wire("esp:GPIO18", "opl3:WR"),
            &wire("esp:GPIO19", "opl3:RD"),
            &wire("esp:GPIO20", "opl3:CS"),
            &wire("esp:3V3", "opl3:IC"),
            &wire("esp:3V3", "opl3:VDD"),
            &wire("esp:GND.1", "opl3:GND"),
            &wire("opl3:DOAB", "dac:DIN"),
            &wire("opl3:SY", "dac:CLK"),
            &wire("opl3:SMPAC", "dac:SMP2"),
            &wire("opl3:SMPBD", "dac:SMP1"),
            &wire("esp:3V3", "dac:FSEL"),
            &wire("esp:3V3", "dac:TST1"),
            &wire("esp:3V3", "dac:VDD.1"),
            &wire("esp:3V3", "dac:VDD.2"),
            &wire("esp:GND.1", "dac:GND"),
            &wire("dac:CH1", "left:1"),
            &wire("left:2", "esp:GND.1"),
            &wire("dac:CH2", "right:1"),
            &wire("right:2", "esp:GND.1"),
        ],
    );
    set(&mut board, 20, Level::Low, 0); // /CS tied low
    set(&mut board, 19, Level::High, 0); // /RD released
    set(&mut board, 18, Level::High, 0); // /WR idle high
    set(&mut board, 8, Level::Low, 0);
    set(&mut board, 9, Level::Low, 0);

    let mut now = 0;
    opl3_write(&mut board, true, 0x05, 0x01, &mut now); // OPL3 mode
    for (address, value) in [
        (0x20, 0x21),
        (0x23, 0x21),
        (0x40, 0x3f),
        (0x43, 0x00),
        (0x60, 0xf0),
        (0x63, 0xf0),
        (0x80, 0x00),
        (0x83, 0x0f),
        (0xc0, 0x30), // route the channel to both output pins
        (0xa0, 0x44), // fnum 0x244
        (0xb0, 0x32), // key-on, block 4
    ] {
        opl3_write(&mut board, false, address, value, &mut now);
    }
    assert_eq!(
        board.state("opl3"),
        Some(PartState::Tone {
            sounding: true,
            hz: 440
        })
    );

    board
        .start_audio_capture(None)
        .expect("the left speaker is a capture target");
    // `SY` runs at 1.79 MHz, so a step must stay well under the runtime's
    // 64-event settling budget per call. Ten microseconds leaves room for
    // about 36 serial edges.
    while now < 500_000_000 {
        now += 10_000;
        board.advance_to(now);
    }
    let samples = board.take_audio().expect("a capture was running");
    let peak = samples.iter().map(|sample| sample.abs()).max().unwrap_or(0);
    assert!(peak > 200, "the DAC drives the speaker, peak {peak}");
    for id in ["left", "right"] {
        let Some(PartState::Speaker { sounding, hz, .. }) = board.state(id) else {
            panic!("{id} reports: {:?}", board.state(id));
        };
        assert!(sounding, "{id} hears the tone");
        assert!((hz as i32 - 440).abs() <= 10, "{id} hears {hz} Hz");
    }
}

const OPN2_DATA: [u8; 8] = [0, 1, 2, 3, 4, 5, 6, 7];

fn opn2_write(board: &mut Board, bank: bool, address: u8, value: u8, now: &mut Tick) {
    set(board, 9, if bank { Level::High } else { Level::Low }, *now);
    set(board, 8, Level::Low, *now); // A0 low: address
    data_byte(board, OPN2_DATA, address, now);
    set(board, 18, Level::Low, *now);
    *now += 1_000;
    set(board, 18, Level::High, *now); // /WR rising latches
    *now += 1_000;
    set(board, 8, Level::High, *now); // A0 high: data
    data_byte(board, OPN2_DATA, value, now);
    set(board, 18, Level::Low, *now);
    *now += 1_000;
    set(board, 18, Level::High, *now);
    *now += 1_000;
}

fn an_opn2_plays_a_440_hz_tone_on_both_outputs(type_key: &str) {
    let chip = part("opn", type_key, "{}");
    let left = part(
        "left",
        "litz-speaker",
        r#"{"power":"0.5","resistance":"8"}"#,
    );
    let right = part(
        "right",
        "litz-speaker",
        r#"{"power":"0.5","resistance":"8"}"#,
    );
    let mut board = board(
        &[BOARD, &chip, &left, &right],
        &[
            &wire("esp:GPIO0", "opn:D0"),
            &wire("esp:GPIO1", "opn:D1"),
            &wire("esp:GPIO2", "opn:D2"),
            &wire("esp:GPIO3", "opn:D3"),
            &wire("esp:GPIO4", "opn:D4"),
            &wire("esp:GPIO5", "opn:D5"),
            &wire("esp:GPIO6", "opn:D6"),
            &wire("esp:GPIO7", "opn:D7"),
            &wire("esp:GPIO8", "opn:A0"),
            &wire("esp:GPIO9", "opn:A1"),
            &wire("esp:GPIO18", "opn:WR"),
            &wire("esp:GPIO19", "opn:RD"),
            &wire("esp:GPIO20", "opn:CS"),
            &wire("esp:3V3", "opn:IC"),
            &wire("esp:3V3", "opn:VCC"),
            &wire("esp:GND.1", "opn:GND"),
            &wire("opn:MOL", "left:1"),
            &wire("left:2", "esp:GND.1"),
            &wire("opn:MOR", "right:1"),
            &wire("right:2", "esp:GND.1"),
        ],
    );
    set(&mut board, 20, Level::Low, 0); // /CS tied low
    set(&mut board, 19, Level::High, 0); // /RD released
    set(&mut board, 18, Level::High, 0); // /WR idle high
    set(&mut board, 8, Level::Low, 0);
    set(&mut board, 9, Level::Low, 0);

    let mut now = 0;
    opn2_write(&mut board, false, 0x22, 0x00, &mut now); // LFO off
    opn2_write(&mut board, false, 0x27, 0x00, &mut now); // no timers
    opn2_write(&mut board, false, 0x2b, 0x80, &mut now); // DAC on
    for operator in [0x30, 0x34, 0x38, 0x3c] {
        for (register, value) in [
            (0x00, 0x01), // multiplier 1
            (0x10, 0x00), // total level, full
            (0x20, 0x1f), // attack rate, fastest
            (0x30, 0x00), // decay rate
            (0x40, 0x00), // sustain rate
            (0x50, 0x0f), // release rate
            (0x60, 0x00), // no SSG-EG
        ] {
            opn2_write(&mut board, false, operator + register, value, &mut now);
        }
    }
    opn2_write(&mut board, false, 0xb0, 0x07, &mut now); // algorithm 7
    opn2_write(&mut board, false, 0xb4, 0xc0, &mut now); // both channels
    // The chip latches the high half of the frequency word, so it is written
    // first; the low-half write applies the pair.
    opn2_write(&mut board, false, 0xa4, 0x24, &mut now); // block 4, fnum high 4
    opn2_write(&mut board, false, 0xa0, 0x3b, &mut now); // fnum low, 440 Hz
    opn2_write(&mut board, false, 0x28, 0xf0, &mut now); // key on
    assert_eq!(
        board.state("opn"),
        Some(PartState::Tone {
            sounding: true,
            hz: 440
        })
    );

    board
        .start_audio_capture(Some("opn"))
        .expect("the OPN2 has a stereo output pair");
    assert_eq!(board.audio_channels(), 2);
    while now < 500_000_000 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let samples = board.take_audio().expect("a capture was running");
    let left_peak = samples
        .iter()
        .step_by(2)
        .map(|sample| i32::from(*sample).abs())
        .max()
        .unwrap_or(0);
    let right_peak = samples
        .iter()
        .skip(1)
        .step_by(2)
        .map(|sample| i32::from(*sample).abs())
        .max()
        .unwrap_or(0);
    assert!(
        left_peak > 100,
        "the left output carries the tone, peak {left_peak}"
    );
    assert!(
        right_peak > 100,
        "the right output carries the tone, peak {right_peak}"
    );
    for id in ["left", "right"] {
        let Some(PartState::Speaker { sounding, hz, .. }) = board.state(id) else {
            panic!("{id} reports: {:?}", board.state(id));
        };
        assert!(sounding, "{id} hears the tone");
        assert!((hz as i32 - 440).abs() <= 10, "{id} hears {hz} Hz");
    }
}

#[test]
fn a_ym2612_plays_a_440_hz_tone_on_both_outputs() {
    an_opn2_plays_a_440_hz_tone_on_both_outputs("litz-ym2612");
}

#[test]
fn a_ym3438_plays_a_440_hz_tone_on_both_outputs() {
    an_opn2_plays_a_440_hz_tone_on_both_outputs("litz-ym3438");
}

fn opm_write(board: &mut Board, address: u8, value: u8, now: &mut Tick) {
    set(board, 8, Level::Low, *now); // A0 low: address
    data_byte(board, OPN2_DATA, address, now);
    set(board, 18, Level::Low, *now);
    *now += 1_000;
    set(board, 18, Level::High, *now);
    *now += 1_000;
    set(board, 8, Level::High, *now); // A0 high: data
    data_byte(board, OPN2_DATA, value, now);
    set(board, 18, Level::Low, *now);
    *now += 1_000;
    set(board, 18, Level::High, *now);
    *now += 1_000;
}

#[test]
fn a_ym2151_plays_a_440_hz_tone_through_a_ym3012() {
    let opm = part("opm", "litz-ym2151", "{}");
    let dac = part("dac", "litz-ym3012", r#"{"supply":"5"}"#);
    let left = part(
        "left",
        "litz-speaker",
        r#"{"power":"0.5","resistance":"8"}"#,
    );
    let right = part(
        "right",
        "litz-speaker",
        r#"{"power":"0.5","resistance":"8"}"#,
    );
    let mut board = board(
        &[BOARD, &opm, &dac, &left, &right],
        &[
            &wire("esp:GPIO0", "opm:D0"),
            &wire("esp:GPIO1", "opm:D1"),
            &wire("esp:GPIO2", "opm:D2"),
            &wire("esp:GPIO3", "opm:D3"),
            &wire("esp:GPIO4", "opm:D4"),
            &wire("esp:GPIO5", "opm:D5"),
            &wire("esp:GPIO6", "opm:D6"),
            &wire("esp:GPIO7", "opm:D7"),
            &wire("esp:GPIO8", "opm:A0"),
            &wire("esp:GPIO18", "opm:WR"),
            &wire("esp:GPIO19", "opm:RD"),
            &wire("esp:GPIO20", "opm:CS"),
            &wire("esp:3V3", "opm:IC"),
            &wire("esp:3V3", "opm:VDD"),
            &wire("esp:GND.1", "opm:GND"),
            // SH1 carries the right word, SH2 the left; crossing them into
            // SAM2 and SAM1 puts left on channel 1 and right on channel 2.
            &wire("opm:SO", "dac:SD"),
            &wire("opm:PHI1", "dac:CLOCK"),
            &wire("opm:SH1", "dac:SAM2"),
            &wire("opm:SH2", "dac:SAM1"),
            &wire("esp:3V3", "dac:ICL"),
            &wire("esp:3V3", "dac:VDD"),
            &wire("esp:GND.1", "dac:GND"),
            &wire("dac:CH1", "left:1"),
            &wire("left:2", "esp:GND.1"),
            &wire("dac:CH2", "right:1"),
            &wire("right:2", "esp:GND.1"),
        ],
    );
    set(&mut board, 20, Level::Low, 0); // /CS tied low
    set(&mut board, 19, Level::High, 0); // /RD released
    set(&mut board, 18, Level::High, 0); // /WR idle high
    set(&mut board, 8, Level::Low, 0);

    let mut now = 0;
    opm_write(&mut board, 0x20, 0xc7, &mut now); // both outputs, algorithm 7
    for slot in [0x00, 0x08, 0x10, 0x18] {
        for (register, value) in [
            (0x40, 0x01), // multiplier 1
            (0x60, 0x00), // total level, full
            (0x80, 0x1f), // attack rate, fastest
            (0xa0, 0x00), // decay 1 rate
            (0xc0, 0x00), // decay 2 rate
            (0xe0, 0x0f), // release rate
        ] {
            opm_write(&mut board, register + slot, value, &mut now);
        }
    }
    opm_write(&mut board, 0x28, 0x4a, &mut now); // KC: octave 4, A
    opm_write(&mut board, 0x30, 0x00, &mut now); // KF
    opm_write(&mut board, 0x08, 0x78, &mut now); // key on all four operators
    assert_eq!(
        board.state("opm"),
        Some(PartState::Tone {
            sounding: true,
            hz: 440
        })
    );

    board
        .start_audio_capture(None)
        .expect("the left speaker is a capture target");
    // PHI1 runs at 1.79 MHz and each sample is 32 clocks, so a step must stay
    // under the runtime's 64-event settling budget.
    while now < 500_000_000 {
        now += 10_000;
        board.advance_to(now);
    }
    let samples = board.take_audio().expect("a capture was running");
    let peak = samples.iter().map(|sample| sample.abs()).max().unwrap_or(0);
    assert!(peak > 100, "the DAC drives the speaker, peak {peak}");
    for id in ["left", "right"] {
        let Some(PartState::Speaker { sounding, hz, .. }) = board.state(id) else {
            panic!("{id} reports: {:?}", board.state(id));
        };
        assert!(sounding, "{id} hears the tone");
        assert!((hz as i32 - 440).abs() <= 10, "{id} hears {hz} Hz");
    }
}

const S3: &str = r#"{"id":"s3","type":"board-esp32-s3-devkitc-1","attrs":{}}"#;

fn bus_write(
    board: &mut Board,
    address_pins: &[u8],
    data_pins: [u8; 8],
    address: u16,
    value: u8,
    now: &mut Tick,
) {
    for (bit, gpio) in address_pins.iter().enumerate() {
        set(
            board,
            *gpio,
            if address & (1 << bit) != 0 {
                Level::High
            } else {
                Level::Low
            },
            *now,
        );
    }
    data_byte(board, data_pins, value, now);
}

fn k051649_write(board: &mut Board, address: u8, value: u8, now: &mut Tick) {
    bus_write(
        board,
        &[8, 9, 10, 11, 12, 13, 14, 15],
        [0, 1, 2, 3, 4, 5, 6, 7],
        u16::from(address),
        value,
        now,
    );
    set(board, 19, Level::Low, *now);
    *now += 1_000;
    set(board, 19, Level::High, *now);
    *now += 1_000;
}

fn an_scc_variant_plays_a_440_hz_tone(type_key: &str) {
    let scc = part("scc", type_key, "{}");
    let spk = part("spk", "litz-speaker", r#"{"power":"0.5","resistance":"8"}"#);
    let mut board = board(
        &[S3, &scc, &spk],
        &[
            &wire("s3:GPIO0", "scc:D0"),
            &wire("s3:GPIO1", "scc:D1"),
            &wire("s3:GPIO2", "scc:D2"),
            &wire("s3:GPIO3", "scc:D3"),
            &wire("s3:GPIO4", "scc:D4"),
            &wire("s3:GPIO5", "scc:D5"),
            &wire("s3:GPIO6", "scc:D6"),
            &wire("s3:GPIO7", "scc:D7"),
            &wire("s3:GPIO8", "scc:A0"),
            &wire("s3:GPIO9", "scc:A1"),
            &wire("s3:GPIO10", "scc:A2"),
            &wire("s3:GPIO11", "scc:A3"),
            &wire("s3:GPIO12", "scc:A4"),
            &wire("s3:GPIO13", "scc:A5"),
            &wire("s3:GPIO14", "scc:A6"),
            &wire("s3:GPIO15", "scc:A7"),
            &wire("s3:GPIO18", "scc:CS"),
            &wire("s3:GPIO19", "scc:WR"),
            &wire("s3:3V3", "scc:RESET"),
            &wire("s3:3V3", "scc:VDD"),
            &wire("s3:GND.1", "scc:GND"),
            &wire("scc:AUDIO", "spk:1"),
            &wire("spk:2", "s3:GND.1"),
        ],
    );
    set(&mut board, 18, Level::Low, 0); // /CS
    set(&mut board, 19, Level::High, 0); // /WR idle
    let mut now = 0;
    // A square wave in channel 1's 32-byte table.
    for (index, value) in (0..32u8).map(|index| (index, if index < 16 { 0x60 } else { 0xa0 })) {
        k051649_write(&mut board, index, value, &mut now);
    }
    k051649_write(&mut board, 0x80, 0xfd, &mut now); // frequency low
    k051649_write(&mut board, 0x81, 0x00, &mut now); // frequency high
    k051649_write(&mut board, 0x8a, 0x0f, &mut now); // volume
    k051649_write(&mut board, 0x8f, 0x01, &mut now); // key channel 1 on
    assert_eq!(
        board.state("scc"),
        Some(PartState::Tone {
            sounding: true,
            hz: 440
        })
    );

    board
        .start_audio_capture(None)
        .expect("the speaker is a capture target");
    while now < 500_000_000 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let samples = board.take_audio().expect("a capture was running");
    let peak = samples.iter().map(|sample| sample.abs()).max().unwrap_or(0);
    assert!(peak > 200, "the SCC drives the speaker, peak {peak}");
    let Some(PartState::Speaker { sounding, hz, .. }) = board.state("spk") else {
        panic!("the speaker reports: {:?}", board.state("spk"));
    };
    assert!(sounding, "the speaker hears the SCC");
    assert!((hz as i32 - 440).abs() <= 10, "the speaker hears {hz} Hz");
}

#[test]
fn an_scc_plays_a_440_hz_tone() {
    an_scc_variant_plays_a_440_hz_tone("litz-scc");
}

#[test]
fn an_scc_plus_plays_a_440_hz_tone() {
    an_scc_variant_plays_a_440_hz_tone("litz-scc-plus");
}

fn wsg_write(board: &mut Board, io_high: bool, address: u16, value: u8, now: &mut Tick) {
    set(
        board,
        18,
        if io_high { Level::High } else { Level::Low },
        *now,
    );
    bus_write(
        board,
        &[8, 9, 10, 11, 12, 13, 14, 15],
        [0, 1, 2, 3, 4, 5, 6, 7],
        address,
        value,
        now,
    );
    set(board, 20, Level::Low, *now);
    *now += 1_000;
    set(board, 20, Level::High, *now);
    *now += 1_000;
}

#[test]
fn a_wonderswan_wsg_plays_a_440_hz_tone_on_both_outputs() {
    let wsg = part("wsg", "litz-wonderswan-wsg", "{}");
    let left = part(
        "left",
        "litz-speaker",
        r#"{"power":"0.5","resistance":"8"}"#,
    );
    let right = part(
        "right",
        "litz-speaker",
        r#"{"power":"0.5","resistance":"8"}"#,
    );
    let mut board = board(
        &[S3, &wsg, &left, &right],
        &[
            &wire("s3:GPIO0", "wsg:D0"),
            &wire("s3:GPIO1", "wsg:D1"),
            &wire("s3:GPIO2", "wsg:D2"),
            &wire("s3:GPIO3", "wsg:D3"),
            &wire("s3:GPIO4", "wsg:D4"),
            &wire("s3:GPIO5", "wsg:D5"),
            &wire("s3:GPIO6", "wsg:D6"),
            &wire("s3:GPIO7", "wsg:D7"),
            &wire("s3:GPIO8", "wsg:A0"),
            &wire("s3:GPIO9", "wsg:A1"),
            &wire("s3:GPIO10", "wsg:A2"),
            &wire("s3:GPIO11", "wsg:A3"),
            &wire("s3:GPIO12", "wsg:A4"),
            &wire("s3:GPIO13", "wsg:A5"),
            &wire("s3:GPIO14", "wsg:A6"),
            &wire("s3:GPIO15", "wsg:A7"),
            &wire("s3:GND.1", "wsg:A8"),
            &wire("s3:GND.1", "wsg:A9"),
            &wire("s3:GND.1", "wsg:A10"),
            &wire("s3:GND.1", "wsg:A11"),
            &wire("s3:GND.1", "wsg:A12"),
            &wire("s3:GND.1", "wsg:A13"),
            &wire("s3:GPIO18", "wsg:IO"),
            &wire("s3:GND.1", "wsg:CS"),
            &wire("s3:GPIO20", "wsg:WR"),
            &wire("s3:3V3", "wsg:RESET"),
            &wire("s3:3V3", "wsg:VDD"),
            &wire("s3:GND.1", "wsg:GND"),
            &wire("wsg:OUTL", "left:1"),
            &wire("left:2", "s3:GND.1"),
            &wire("wsg:OUTR", "right:1"),
            &wire("right:2", "s3:GND.1"),
        ],
    );
    set(&mut board, 20, Level::High, 0); // /WR idle
    let mut now = 0;
    // Sixteen bytes of full-scale nibbles fill channel 1.s table; the first half is positive and the second negative.
    for (index, value) in (0..16u16).map(|index| (index, if index < 8 { 0xff } else { 0x00 })) {
        wsg_write(&mut board, false, index, value, &mut now);
    }
    wsg_write(&mut board, true, 0x00, 0x26, &mut now); // frequency low
    wsg_write(&mut board, true, 0x01, 0x07, &mut now); // frequency high, 1830
    wsg_write(&mut board, true, 0x08, 0xff, &mut now); // both channels full
    wsg_write(&mut board, true, 0x10, 0x01, &mut now); // channel 1 on
    wsg_write(&mut board, true, 0x11, 0x09, &mut now); // stereo output
    assert_eq!(
        board.state("wsg"),
        Some(PartState::Tone {
            sounding: true,
            hz: 440
        })
    );

    board
        .start_audio_capture(None)
        .expect("the left speaker is a capture target");
    while now < 500_000_000 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let samples = board.take_audio().expect("a capture was running");
    let peak = samples.iter().map(|sample| sample.abs()).max().unwrap_or(0);
    assert!(peak > 200, "the WSG drives the speaker, peak {peak}");
    for id in ["left", "right"] {
        let Some(PartState::Speaker { sounding, hz, .. }) = board.state(id) else {
            panic!("{id} reports: {:?}", board.state(id));
        };
        assert!(sounding, "{id} hears the tone");
        assert!((hz as i32 - 440).abs() <= 10, "{id} hears {hz} Hz");
    }
}

fn oki_write(board: &mut Board, register: u8, value: u8, now: &mut Tick) {
    bus_write(
        board,
        &[8, 9, 10, 11],
        [0, 1, 2, 3, 4, 5, 6, 7],
        u16::from(register),
        value,
        now,
    );
    set(board, 18, Level::Low, *now);
    *now += 1_000;
    set(board, 18, Level::High, *now);
    *now += 1_000;
}

#[test]
fn an_okim6295_plays_its_sample_rom() {
    // One sample: header at 0 points at bytes 8 to 15, which carry sixteen
    // positive full-scale nibbles.
    let oki = part(
        "oki",
        "litz-okim6295",
        r#"{"rom-hex":"00000800000f00007777777777777777"}"#,
    );
    let spk = part("spk", "litz-speaker", r#"{"power":"0.5","resistance":"8"}"#);
    let mut board = board(
        &[S3, &oki, &spk],
        &[
            &wire("s3:GPIO0", "oki:D0"),
            &wire("s3:GPIO1", "oki:D1"),
            &wire("s3:GPIO2", "oki:D2"),
            &wire("s3:GPIO3", "oki:D3"),
            &wire("s3:GPIO4", "oki:D4"),
            &wire("s3:GPIO5", "oki:D5"),
            &wire("s3:GPIO6", "oki:D6"),
            &wire("s3:GPIO7", "oki:D7"),
            &wire("s3:GPIO8", "oki:A0"),
            &wire("s3:GPIO9", "oki:A1"),
            &wire("s3:GPIO10", "oki:A2"),
            &wire("s3:GPIO11", "oki:A3"),
            &wire("s3:GND.1", "oki:CS"),
            &wire("s3:3V3", "oki:RD"),
            &wire("s3:GPIO18", "oki:WR"),
            &wire("s3:3V3", "oki:RESET"),
            &wire("s3:GND.1", "oki:SS"),
            &wire("s3:3V3", "oki:CLK"),
            &wire("s3:3V3", "oki:VDD"),
            &wire("s3:GND.1", "oki:GND"),
            &wire("oki:OUT", "spk:1"),
            &wire("spk:2", "s3:GND.1"),
        ],
    );
    set(&mut board, 18, Level::High, 0);
    let mut now = 0;
    oki_write(&mut board, 0, 0x80, &mut now); // latch sample 0
    oki_write(&mut board, 0, 0x11, &mut now); // start voice 1
    assert_eq!(
        board.state("oki"),
        Some(PartState::Tone {
            sounding: true,
            hz: 0
        })
    );

    board
        .start_audio_capture(None)
        .expect("the speaker is a capture target");
    while now < 200_000_000 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let samples = board.take_audio().expect("a capture was running");
    let peak = samples.iter().map(|sample| sample.abs()).max().unwrap_or(0);
    assert!(peak > 100, "the decoder drives the speaker, peak {peak}");
}
