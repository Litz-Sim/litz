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
    let mut board = board(
        &[BOARD, &opl, BUZZER],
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
            &wire("opl:AUDIO", "buzz:1"),
            &wire("buzz:2", "esp:GND.1"),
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

    // Release the bus and let the audio clock run into the buzzer. Two
    // hundred samples at 49.7 kHz cover several 440 Hz periods.
    set(&mut board, 19, Level::High, now);
    for index in 0..200 {
        let at = board
            .next_event()
            .expect("the tone keeps scheduling samples");
        board.advance_to(at);
        assert_eq!(
            board.state("opl"),
            Some(PartState::Tone {
                sounding: true,
                hz: 440,
            }),
            "sample {index}"
        );
    }
    // The buzzer measures the last sampling-clock period, so allow one sample
    // of quantisation at 49.7 kHz around the 440 Hz carrier.
    let Some(PartState::Tone { hz, .. }) = board.state("buzz") else {
        panic!("the buzzer reports a tone: {:?}", board.state("buzz"));
    };
    assert!((hz as i32 - 440).abs() < 20, "buzzer heard {hz} Hz");
}
