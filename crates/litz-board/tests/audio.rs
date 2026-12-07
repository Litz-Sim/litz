//! The audio path through a real board: a source, an amplifier and a speaker,
//! with the board's sample clock carrying the waveform between them.

use litz_board::{Board, FlatBoard, audio};
use litz_catalog::Registry;
use litz_core::PartState;
use litz_diagram::Circuit;

const BOARD: &str = r#"{"id":"esp","type":"board-esp32-c3-devkitm-1","attrs":{}}"#;
const GEN: &str = r#"{"id":"gen","type":"litz-signal-generator","attrs":{"wave":"sine","frequency":"440","amplitude":"0.2","offset":"0"}}"#;
const AMP: &str = r#"{"id":"amp","type":"litz-lm386","attrs":{"gain":"20","supply":"3.3"}}"#;
const SPEAKER: &str =
    r#"{"id":"spk","type":"litz-speaker","attrs":{"resistance":"8","power":"0.5"}}"#;

fn board() -> Board {
    let json = [
        r#"{"version":1,"parts":["#,
        BOARD,
        ",",
        GEN,
        ",",
        AMP,
        ",",
        SPEAKER,
        r#"],"connections":["#,
        r#"["esp:GND.1","gen:GND","",[]],"#,
        r#"["gen:OUT","amp:IN+","",[]],"#,
        r#"["amp:IN-","esp:GND.1","",[]],"#,
        r#"["esp:3V3","amp:VS","",[]],"#,
        r#"["amp:GND","esp:GND.1","",[]],"#,
        r#"["amp:OUT","spk:1","",[]],"#,
        r#"["spk:2","esp:GND.1","",[]]"#,
        r#"]}"#,
    ]
    .concat();
    let circuit = Circuit::from_json(&json).unwrap();
    let flat = FlatBoard::build(&circuit, &Registry::builtin()).expect("the diagram flattens");
    Board::new(flat).expect("the board builds")
}

/// A millisecond at a time keeps the event loop under its round cap while the
/// generator's 32 steps per period still land in order.
fn run(board: &mut Board, millis: u64) {
    let mut now = board.now();
    for _ in 0..millis {
        now += 1_000_000;
        board.advance_to(now);
    }
}

#[test]
fn a_sine_through_an_lm386_reaches_the_speaker_at_the_right_rate_and_power() {
    let mut board = board();
    assert!(
        board.audio_enabled(),
        "the parts put an audio path on the board"
    );
    run(&mut board, 1_000);
    let Some(PartState::Speaker {
        sounding,
        hz,
        milliwatts,
        rated_milliwatts,
    }) = board.state("spk")
    else {
        panic!("the speaker reports its state: {:?}", board.state("spk"));
    };
    assert!(sounding, "the tone is audible");
    assert!((hz as i32 - 440).abs() <= 10, "the speaker hears {hz} Hz");
    assert!(milliwatts > 50, "the coil carries {milliwatts} mW");
    assert_eq!(rated_milliwatts, 500);
}

#[test]
fn the_recorder_writes_the_waveform_as_a_16_bit_mono_wav() {
    let mut board = board();
    board
        .start_audio_capture(None)
        .expect("the speaker is a capture target");
    run(&mut board, 100);
    let samples = board.take_audio().expect("a capture was running");
    assert!(
        samples.len() >= 4_700,
        "100 ms at 48 kHz is {} samples",
        samples.len()
    );
    let peak = samples.iter().map(|sample| sample.abs()).max().unwrap_or(0);
    assert!(peak > 1_000, "the capture carries the tone, peak {peak}");

    let bytes = audio::wav_bytes(&samples, board.audio_rate(), 1);
    assert_eq!(&bytes[0..4], b"RIFF");
    assert_eq!(&bytes[8..12], b"WAVE");
    assert_eq!(&bytes[12..16], b"fmt ");
    assert_eq!(&bytes[36..40], b"data");
    assert_eq!(
        u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize,
        samples.len() * 2
    );
    assert_eq!(
        u32::from_le_bytes(bytes[24..28].try_into().unwrap()),
        board.audio_rate()
    );
}

fn max_board() -> Board {
    let json = [
        r#"{"version":1,"parts":["#,
        BOARD,
        r#",{"id":"max","type":"litz-max98357a","attrs":{"gain":"3","supply":"3.3"}},"#,
        SPEAKER,
        r#"],"connections":["#,
        r#"["esp:GPIO0","max:BCLK","",[]],"#,
        r#"["esp:GPIO1","max:LRC","",[]],"#,
        r#"["esp:GPIO2","max:DIN","",[]],"#,
        r#"["esp:GPIO3","max:SD_MODE","",[]],"#,
        r#"["esp:3V3","max:VIN","",[]],"#,
        r#"["esp:GND.1","max:GND","",[]],"#,
        r#"["max:OUT+","spk:1","",[]],"#,
        r#"["max:OUT-","spk:2","",[]]"#,
        r#"]}"#,
    ]
    .concat();
    let circuit = Circuit::from_json(&json).unwrap();
    let flat = FlatBoard::build(&circuit, &Registry::builtin()).expect("the diagram flattens");
    Board::new(flat).expect("the board builds")
}

fn set(board: &mut Board, gpio: u8, level: litz_core::Level, now: litz_core::Tick) {
    board.set_chip_output(gpio, litz_core::Drive::strong(level), now);
}

/// One frame of 16-bit I2S at 16 kHz: LRC selects a channel, DIN carries the
/// sample MSB first, and BCLK clocks each bit on its rising edge.
fn i2s_frame(board: &mut Board, left: i16, right: i16, now: &mut litz_core::Tick) {
    for (channel, sample) in [left, right].into_iter().enumerate() {
        let lrc = if channel == 0 {
            litz_core::Level::Low
        } else {
            litz_core::Level::High
        };
        set(board, 1, lrc, *now);
        for bit in (0..16).rev() {
            let level = if sample & (1 << bit) != 0 {
                litz_core::Level::High
            } else {
                litz_core::Level::Low
            };
            set(board, 2, level, *now);
            *now += 976;
            set(board, 0, litz_core::Level::Low, *now);
            *now += 976;
            set(board, 0, litz_core::Level::High, *now);
        }
    }
}

#[test]
fn an_i2s_stream_drives_a_max98357a_and_reaches_the_speaker() {
    let mut board = max_board();
    set(&mut board, 3, litz_core::Level::High, 0);
    let mut now = 0;
    let frames = 16_000 / 5;
    for index in 0..frames {
        let phase = core::f64::consts::TAU * 440.0 * index as f64 / 16_000.0;
        let sample = (phase.sin() * 16_384.0) as i16;
        i2s_frame(&mut board, sample, sample, &mut now);
        board.advance_to(now);
    }
    let Some(PartState::Speaker {
        sounding,
        hz,
        milliwatts,
        ..
    }) = board.state("spk")
    else {
        panic!("the speaker reports its state: {:?}", board.state("spk"));
    };
    assert!(sounding, "the I2S stream is audible");
    assert!((hz as i32 - 440).abs() <= 10, "the speaker hears {hz} Hz");
    assert!(milliwatts > 10, "the coil carries {milliwatts} mW");
}

fn tpa_board() -> Board {
    let json = [
        r#"{"version":1,"parts":["#,
        BOARD,
        ",",
        GEN,
        r#",{"id":"amp","type":"litz-tpa2016","attrs":{"gain":"2","supply":"3.3"}},"#,
        SPEAKER,
        r#"],"connections":["#,
        r#"["esp:GND.1","gen:GND","",[]],"#,
        r#"["gen:OUT","amp:IN+","",[]],"#,
        r#"["amp:IN-","esp:GND.1","",[]],"#,
        r#"["esp:3V3","amp:VIN","",[]],"#,
        r#"["esp:GND.1","amp:GND","",[]],"#,
        r#"["esp:GPIO8","amp:SDA","",[]],"#,
        r#"["esp:GPIO9","amp:SCL","",[]],"#,
        r#"["amp:OUT+","spk:1","",[]],"#,
        r#"["amp:OUT-","spk:2","",[]]"#,
        r#"]}"#,
    ]
    .concat();
    let circuit = Circuit::from_json(&json).unwrap();
    let flat = FlatBoard::build(&circuit, &Registry::builtin()).expect("the diagram flattens");
    Board::new(flat).expect("the board builds")
}

fn speaker_milliwatts(board: &Board) -> u32 {
    match board.state("spk") {
        Some(PartState::Speaker { milliwatts, .. }) => milliwatts,
        other => panic!("the speaker reports its state: {other:?}"),
    }
}

/// A firmware writes register 5 to change the fixed gain. The audio path has
/// to hear it: the same tone at 0 dB is a quarter the power of +6 dB.
#[test]
fn an_i2c_gain_write_changes_what_the_tpa2016_plays() {
    let mut board = tpa_board();
    let mut now = 0;
    for _ in 0..400 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let loud = speaker_milliwatts(&board);
    assert!(loud > 0, "the default +6 dB tone is audible");

    assert_eq!(
        board.i2c_write_read(0, 0, 0x58, &[0x05], 1),
        Some(vec![6]),
        "register 5 powers up at +6 dB"
    );
    assert_eq!(
        board.i2c_write_read(0, 0, 0x58, &[0x05, 0x00], 0),
        Some(Vec::new()),
        "the write is acknowledged"
    );
    assert_eq!(
        board.i2c_write_read(0, 0, 0x58, &[0x05], 1),
        Some(vec![0]),
        "the register reads back what was written"
    );

    for _ in 0..400 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let quiet = speaker_milliwatts(&board);
    assert!(
        quiet < loud,
        "0 dB should be quieter than +6 dB: {quiet} mW against {loud} mW"
    );
}

fn bridge_board() -> Board {
    let json = [
        r#"{"version":1,"parts":["#,
        BOARD,
        ",",
        GEN,
        r#",{"id":"amp","type":"litz-lm4871","attrs":{"gain":"10","supply":"3.3"}},"#,
        SPEAKER,
        r#"],"connections":["#,
        r#"["esp:GND.1","gen:GND","",[]],"#,
        r#"["gen:OUT","amp:IN+","",[]],"#,
        r#"["amp:IN-","esp:GND.1","",[]],"#,
        r#"["esp:3V3","amp:VDD","",[]],"#,
        r#"["esp:3V3","amp:SHUTDOWN","",[]],"#,
        r#"["esp:GND.1","amp:GND","",[]],"#,
        r#"["amp:VO1","spk:1","",[]],"#,
        r#"["amp:VO2","spk:2","",[]]"#,
        r#"]}"#,
    ]
    .concat();
    let circuit = Circuit::from_json(&json).unwrap();
    let flat = FlatBoard::build(&circuit, &Registry::builtin()).expect("the diagram flattens");
    Board::new(flat).expect("the board builds")
}

/// A bridge part runs two class-AB stages in opposition. Each half sees half
/// the differential swing, so the speaker gets the full gain with no DC.
#[test]
fn a_bridge_class_ab_stage_drives_the_speaker() {
    let mut board = bridge_board();
    let mut now = 0;
    for _ in 0..600 {
        now += 1_000_000;
        board.advance_to(now);
    }
    let Some(PartState::Speaker {
        sounding,
        hz,
        milliwatts,
        ..
    }) = board.state("spk")
    else {
        panic!("the speaker reports its state: {:?}", board.state("spk"));
    };
    assert!(sounding, "the bridge output is audible");
    assert!((hz as i32 - 440).abs() <= 10, "the speaker hears {hz} Hz");
    assert!(milliwatts > 20, "the coil carries {milliwatts} mW");
}

#[test]
fn every_audio_part_manifest_builds_a_board() {
    for type_key in [
        "litz-lm386",
        "litz-tda2822m",
        "litz-lm4871",
        "litz-pam8403",
        "litz-pam8302",
        "litz-tpa2016",
        "litz-lm1875",
        "litz-max98357a",
        "litz-i2s-dac",
        "litz-mcp6001",
        "litz-mcp6002",
        "litz-mcp6004",
    ] {
        let connections = if type_key == "litz-tpa2016" {
            // The TPA2016 answers on I2C as well as playing audio, so its
            // bus pins have to reach the chip.
            r#"["esp:GPIO8","p:SDA","",[]],["esp:GPIO9","p:SCL","",[]],["esp:3V3","p:VIN","",[]],["esp:GND.1","p:GND","",[]]"#
        } else {
            ""
        };
        let json = format!(
            r#"{{"version":1,"parts":[{{"id":"esp","type":"board-esp32-c3-devkitm-1","attrs":{{}}}},{{"id":"p","type":"{type_key}","attrs":{{}}}}],"connections":[{connections}]}}"#
        );
        let circuit = Circuit::from_json(&json).unwrap();
        let flat = FlatBoard::build(&circuit, &Registry::builtin())
            .unwrap_or_else(|error| panic!("{type_key}: {error}"));
        let board = Board::new(flat).unwrap_or_else(|error| panic!("{type_key}: {error}"));
        assert!(board.audio_enabled(), "{type_key} joins the audio graph");
    }
}

#[test]
fn the_analog_solve_ignores_an_amplifier_it_does_not_model() {
    let mut board = board();
    board.set_analog(true);
    run(&mut board, 50);
    assert_eq!(board.audio_rate(), 48_000);
    assert!(board.analog_solve().is_ok());
}

// ---------------------------------------------------------------------------
// Mixers, followers and volume controls

fn audio_board(parts: &[&str], connections: &[&str]) -> Board {
    let json = [
        r#"{"version":1,"parts":["#,
        &parts.join(","),
        r#"],"connections":["#,
        &connections.join(","),
        r#"]}"#,
    ]
    .concat();
    let circuit = Circuit::from_json(&json).unwrap();
    let flat = FlatBoard::build(&circuit, &Registry::builtin()).expect("the diagram flattens");
    Board::new(flat).expect("the board builds")
}

fn captured_peak(samples: &[i16]) -> i32 {
    // The 5 Hz capture blocker is still settling in a short run. Remove the
    // window's mean as well, so the peak is the tone's own swing.
    let skip = samples.len().saturating_sub(960);
    let window = &samples[skip..];
    if window.is_empty() {
        return 0;
    }
    let mean = window.iter().map(|sample| f64::from(*sample)).sum::<f64>() / window.len() as f64;
    window
        .iter()
        .map(|sample| (f64::from(*sample) - mean).abs())
        .fold(0.0, f64::max) as i32
}

/// Two signal generators, each through a 10 kΩ input resistor into the
/// inverting input of an MCP6001, with 10 kΩ of feedback and the non-inverting
/// input biased at 1.65 V. The output is the sum of the two inputs around that
/// bias.
fn mixer(second: bool) -> Board {
    let gen2 = r#"{"id":"gen2","type":"litz-signal-generator","attrs":{"wave":"sine","frequency":"660","amplitude":"0.4","offset":"1.65"}},"#;
    let rin2 = r#"{"id":"rin2","type":"litz-resistor","attrs":{"value":"10k"}},"#;
    let wire2 =
        r#"["gen2:OUT","rin2:1","",[]],["rin2:2","u1:VIN-","",[]],["gen2:GND","esp:GND.1","",[]],"#;
    let json = [
        r#"{"version":1,"parts":["#,
        BOARD,
        r#","#,
        r#"{"id":"gen1","type":"litz-signal-generator","attrs":{"wave":"sine","frequency":"440","amplitude":"0.4","offset":"1.65"}},"#,
        if second { gen2 } else { "" },
        r#"{"id":"rin1","type":"litz-resistor","attrs":{"value":"10k"}},"#,
        if second { rin2 } else { "" },
        r#"{"id":"rf","type":"litz-resistor","attrs":{"value":"10k"}},"#,
        r#"{"id":"bias1","type":"litz-resistor","attrs":{"value":"10k"}},"#,
        r#"{"id":"bias2","type":"litz-resistor","attrs":{"value":"10k"}},"#,
        r#"{"id":"u1","type":"litz-mcp6001","attrs":{}}"#,
        r#"],"connections":["#,
        r#"["gen1:GND","esp:GND.1","",[]],"#,
        if second { wire2 } else { "" },
        r#"["gen1:OUT","rin1:1","",[]],"#,
        r#"["rin1:2","u1:VIN-","",[]],"#,
        r#"["u1:VIN-","rf:1","",[]],"#,
        r#"["rf:2","u1:VOUT","",[]],"#,
        r#"["esp:3V3","bias1:1","",[]],"#,
        r#"["bias1:2","u1:VIN+","",[]],"#,
        r#"["u1:VIN+","bias2:1","",[]],"#,
        r#"["bias2:2","esp:GND.1","",[]],"#,
        r#"["esp:3V3","u1:VDD","",[]],"#,
        r#"["u1:VSS","esp:GND.1","",[]]"#,
        r#"]}"#,
    ]
    .concat();
    let circuit = Circuit::from_json(&json).unwrap();
    let flat = FlatBoard::build(&circuit, &Registry::builtin()).expect("the diagram flattens");
    Board::new(flat).expect("the board builds")
}

#[test]
fn an_mcp6001_sums_two_inputs_through_their_resistors() {
    let mut one = mixer(false);
    one.start_audio_capture(Some("u1"))
        .expect("the op-amp output is a capture target");
    run(&mut one, 100);
    let one_peak = captured_peak(&one.take_audio().expect("a capture was running"));
    assert!(one_peak > 900, "one input peaked at {one_peak}");

    let mut two = mixer(true);
    two.start_audio_capture(Some("u1"))
        .expect("the op-amp output is a capture target");
    run(&mut two, 100);
    let two_peak = captured_peak(&two.take_audio().expect("a capture was running"));
    assert!(
        two_peak > one_peak * 3 / 2,
        "the second input only took the peak from {one_peak} to {two_peak}"
    );
    // 0.4 V of swing around 1.65 V is 0.08 of the 5 V capture scale.
    assert!(
        (1_800..=3_200).contains(&two_peak),
        "the summed output peaked at {two_peak}"
    );
}

#[test]
fn an_audio_potentiometer_at_half_travel_halves_the_signal() {
    let parts = [
        BOARD,
        r#"{"id":"gen","type":"litz-signal-generator","attrs":{"wave":"sine","frequency":"440","amplitude":"0.4","offset":"1.65"}}"#,
        r#"{"id":"vol","type":"litz-audio-potentiometer","attrs":{"value":"0","resistance":"10k"}}"#,
        r#"{"id":"u1","type":"litz-mcp6001","attrs":{}}"#,
    ];
    let connections = [
        r#"["gen:GND","esp:GND.1","",[]]"#,
        r#"["gen:OUT","vol:1","",[]]"#,
        r#"["vol:2","u1:VIN+","",[]]"#,
        r#"["vol:3","esp:GND.1","",[]]"#,
        r#"["u1:VOUT","u1:VIN-","",[]]"#,
        r#"["esp:3V3","u1:VDD","",[]]"#,
        r#"["u1:VSS","esp:GND.1","",[]]"#,
    ];
    let mut board = audio_board(&parts, &connections);
    board
        .start_audio_capture(Some("u1"))
        .expect("the follower output is a capture target");
    run(&mut board, 100);
    let full = captured_peak(&board.take_audio().expect("a capture was running"));
    assert!(full > 1_000, "full travel peaked at {full}");

    assert!(board.set_control("vol", 500, 100_000_000));
    run(&mut board, 100);
    let half = captured_peak(&board.take_audio().expect("a capture was running"));
    assert!(
        (half - full / 2).abs() < full / 5,
        "half travel peaked at {half}, full travel at {full}"
    );
}
