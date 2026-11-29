//! Focused tests for the features that used to be simplifications: `SPM`,
//! the USB controller, the clock prescaler and power reduction, sleep modes,
//! watchdog reset, cycle-accurate bus timing, Timer4's complementary outputs
//! and differential ADC channels.

use litz_avr::peripherals::{addr, usb};
use litz_avr::{ATMEGA32U4, Machine, Peripherals, Stop, vector};

// -- a tiny assembler ------------------------------------------------------

const SEI: u16 = 0x9478;
const RETI: u16 = 0x9518;
const RJMP_SELF: u16 = 0xcfff;
const SPM: u16 = 0x95e8;

fn ldi(d: u8, k: u8) -> u16 {
    debug_assert!((16..=31).contains(&d));
    0xe000 | ((u16::from(k) & 0x00f0) << 4) | ((u16::from(d) - 16) << 4) | (u16::from(k) & 0x000f)
}

fn sts(r: u8, k: u16) -> [u16; 2] {
    [0x9200 | (u16::from(r) << 4), k]
}

fn load_words(machine: &mut Machine, word: usize, program: &[u16]) {
    let mut bytes = Vec::with_capacity(program.len() * 2);
    for instruction in program {
        bytes.extend_from_slice(&instruction.to_le_bytes());
    }
    machine.load_bin(&bytes, (word * 2) as u64).unwrap();
}

fn load_vector(machine: &mut Machine, vector_number: u8, program: &[u16]) {
    load_words(
        machine,
        usize::from(vector::word_address(vector_number)),
        program,
    );
}

fn advance(peripherals: &mut Peripherals, mut cycles: u32) {
    while cycles > 0 {
        let step = cycles.min(255) as u8;
        peripherals.advance(step);
        cycles -= u32::from(step);
    }
}

// -- 1. SPM ----------------------------------------------------------------

#[test]
fn spm_erases_and_programs_a_flash_page() {
    let mut machine = Machine::new();
    machine.load_bin(&[0xaa], 0x82).unwrap(); // a byte the erase must remove

    // Three SPMCSR operations with Z pointing at the page's first word:
    // page erase, page-buffer fill, then page write.
    let mut program = Vec::new();
    for control in [0x03u8, 0x01, 0x05] {
        program.push(ldi(18, control));
        program.extend_from_slice(&sts(18, addr::SPMCSR));
        program.push(SPM);
    }
    program.push(RJMP_SELF);
    load_words(&mut machine, 0, &program);

    machine.boot();
    // Z = word address 0x40 (byte 0x80), the first word of the page; the
    // buffer holds 0x3412 in R1:R0.
    machine.cpu_mut().set_reg(30, 0x40);
    machine.cpu_mut().set_reg(31, 0x00);
    machine.cpu_mut().set_reg(0, 0x12);
    machine.cpu_mut().set_reg(1, 0x34);

    assert_eq!(machine.run(100), Stop::Budget);

    assert_eq!(machine.flash()[0x80], 0x12, "the page write stored R0");
    assert_eq!(machine.flash()[0x81], 0x34, "the page write stored R1");
    assert_eq!(
        machine.flash()[0x82],
        0xff,
        "the page erase cleared the cell"
    );
    assert_eq!(
        machine.flash()[0x83],
        0xff,
        "the rest of the page is erased"
    );
}

// -- 2. USB ----------------------------------------------------------------

const DEVICE_DESCRIPTOR: [u8; 18] = [
    0x12, 0x01, 0x00, 0x02, 0x02, 0x00, 0x00, 0x40, 0x34, 0x12, 0x78, 0x56, 0x00, 0x01, 0x01, 0x02,
    0x00, 0x01,
];

const CONFIG_DESCRIPTOR: [u8; 32] = [
    0x09, 0x02, 0x20, 0x00, 0x01, 0x01, 0x00, 0x80, 0x32, // configuration
    0x09, 0x04, 0x00, 0x00, 0x01, 0x02, 0x02, 0x01, 0x00, // CDC interface
    0x07, 0x05, 0x02, 0x02, 0x40, 0x00, 0x00, // EP2 OUT, bulk, 64 bytes
    0x07, 0x05, 0x83, 0x02, 0x40, 0x00, 0x00, // EP3 IN, bulk, 64 bytes
];

struct Firmware {
    saw_general_vector: bool,
    saw_endpoint_vector: bool,
}

fn configure_endpoint(peripherals: &mut Peripherals, number: u8, config0: u8) {
    peripherals.write(usb::UENUM, number);
    peripherals.write(usb::UECFG0X, config0); // EPTYPE and direction
    peripherals.write(usb::UECFG1X, 0x32); // 64-byte bank, allocated
    peripherals.write(usb::UECONX, usb::EPEN);
}

/// One pass of the device firmware a CDC sketch would run: service endpoint 0
/// control requests and echo bulk OUT bytes on the bulk IN endpoint.
fn firmware_step(peripherals: &mut Peripherals, firmware: &mut Firmware) {
    // Endpoint 0 is reconfigured after every bus reset.
    peripherals.write(usb::UENUM, 0);
    if peripherals.read(usb::UECONX) & usb::EPEN == 0 {
        configure_endpoint(peripherals, 0, 0x00);
        peripherals.write(usb::UEIENX, usb::RXSTPI);
    }
    if peripherals.usb.general_interrupt_pending() {
        firmware.saw_general_vector = true;
        peripherals.write(usb::UDINT, 0xff); // write one to clear
    }

    // Control endpoint.
    peripherals.write(usb::UENUM, 0);
    let flags = peripherals.read(usb::UEINTX);
    if flags & usb::RXSTPI != 0 {
        if peripherals.usb.endpoint_interrupt_pending() {
            firmware.saw_endpoint_vector = true;
        }
        let mut request = [0u8; 8];
        for byte in &mut request {
            *byte = peripherals.read(usb::UEDATX);
        }
        peripherals.write(usb::UEINTX, 0xff & !usb::RXSTPI);
        match (request[0], request[1]) {
            (0x80, 0x06) => {
                let data: &[u8] = if request[3] == 1 {
                    &DEVICE_DESCRIPTOR
                } else {
                    &CONFIG_DESCRIPTOR
                };
                for &byte in data {
                    peripherals.write(usb::UEDATX, byte);
                }
                peripherals.write(usb::UEINTX, 0xff & !usb::TXINI);
            }
            (0x00, 0x05) => {
                // SET_ADDRESS: take the address and enable it.
                peripherals.write(usb::UDADDR, 0x80 | (request[2] & 0x7f));
                peripherals.write(usb::UENUM, 0);
                peripherals.write(usb::UEINTX, 0xff & !usb::TXINI);
            }
            (0x00, 0x09) => {
                configure_endpoint(peripherals, 2, 0x80); // bulk OUT
                configure_endpoint(peripherals, 3, 0x81); // bulk IN
                peripherals.write(usb::UENUM, 0);
                peripherals.write(usb::UEINTX, 0xff & !usb::TXINI);
            }
            (0x21, 0x20) => {
                // SET_LINE_CODING: its OUT data stage arrives separately.
            }
            _ => {
                // SET_ADDRESS, SET_CONTROL_LINE_STATE and anything else:
                // acknowledge with the zero-length status packet.
                peripherals.write(usb::UENUM, 0);
                peripherals.write(usb::UEINTX, 0xff & !usb::TXINI);
            }
        }
    }

    // The OUT data stage of SET_LINE_CODING, then its IN status.
    peripherals.write(usb::UENUM, 0);
    if peripherals.read(usb::UEINTX) & usb::RXOUTI != 0 {
        while peripherals.read(usb::UEBCLX) != 0 {
            let _ = peripherals.read(usb::UEDATX);
        }
        peripherals.write(usb::UEINTX, 0xff & !usb::RXOUTI);
        peripherals.write(usb::UEINTX, 0xff & !usb::TXINI);
    }

    // Data endpoint: echo every received byte back on the IN endpoint.
    peripherals.write(usb::UENUM, 2);
    if peripherals.read(usb::UEINTX) & usb::RXOUTI != 0 {
        let mut bytes = Vec::new();
        while peripherals.read(usb::UEBCLX) != 0 {
            bytes.push(peripherals.read(usb::UEDATX));
        }
        peripherals.write(usb::UEINTX, 0xff & !usb::RXOUTI);
        if !bytes.is_empty() {
            peripherals.write(usb::UENUM, 3);
            for byte in bytes {
                peripherals.write(usb::UEDATX, byte);
            }
            peripherals.write(usb::UEINTX, 0xff & !usb::TXINI);
        }
    }
}

fn usb_tick(machine: &mut Machine, firmware: &mut Firmware) {
    let peripherals = machine.peripherals_mut();
    firmware_step(peripherals, firmware);
    peripherals.advance(1);
}

#[test]
fn usb_cdc_enumerates_and_echoes_the_console() {
    let mut machine = Machine::for_device(&ATMEGA32U4);
    let mut firmware = Firmware {
        saw_general_vector: false,
        saw_endpoint_vector: false,
    };
    machine.boot();
    {
        let peripherals = machine.peripherals_mut();
        peripherals.write(usb::UDIEN, usb::EORSTI); // enable the bus-reset vector
        peripherals.write(usb::UDCON, 0x00); // release DETACH
        peripherals.write(usb::USBCON, usb::USBE);
    }

    for _ in 0..20_000 {
        usb_tick(&mut machine, &mut firmware);
        if machine.peripherals().usb.enumerated() {
            break;
        }
    }

    assert!(
        machine.peripherals().usb.enumerated(),
        "the host finished enumerating (stage {:?})",
        machine.peripherals().usb.host_stage()
    );
    assert_eq!(
        machine.peripherals().usb.host_address(),
        1,
        "the host assigned address 1"
    );
    assert_eq!(
        machine.peripherals().usb.udaddr & 0x7f,
        1,
        "the firmware took the address through UDADDR"
    );
    assert_eq!(
        machine.peripherals().usb.console_endpoints(),
        (Some(2), Some(3)),
        "the bulk OUT and IN endpoints the firmware configured"
    );
    assert!(
        firmware.saw_general_vector,
        "the bus reset raised the general USB vector"
    );
    assert!(
        firmware.saw_endpoint_vector,
        "a SETUP packet raised the endpoint USB vector"
    );

    machine.write_console(b"hello");
    let mut echoed = Vec::new();
    for _ in 0..20_000 {
        usb_tick(&mut machine, &mut firmware);
        echoed.extend(machine.peripherals_mut().usb.take_console());
        if echoed.len() >= 5 {
            break;
        }
    }
    assert_eq!(echoed, b"hello", "the bulk endpoints carried the console");
}

// -- 3. CLKPR and PRR ------------------------------------------------------

#[test]
fn the_clock_prescaler_divides_the_clock_and_prr_stops_a_peripheral() {
    let mut machine = Machine::new();
    load_words(&mut machine, 0, &[RJMP_SELF]);
    machine.boot();

    let before = machine.cycles();
    for _ in 0..10 {
        machine.step().unwrap();
    }
    let base = (machine.cycles() - before) / 10;
    assert_eq!(
        base, 2,
        "rjmp retires two oscillator cycles at the reset clock"
    );

    {
        let peripherals = machine.peripherals_mut();
        peripherals.write(0x61, 0x80); // CLKPCE
        peripherals.write(0x61, 0x01); // CLKPS = 1: divide by two
    }
    machine.step().unwrap(); // the new divider reaches the core
    assert_eq!(machine.peripherals().clock_divisor(), 2);
    assert_eq!(machine.cpu().clock_divisor(), 2);

    let before = machine.cycles();
    for _ in 0..10 {
        machine.step().unwrap();
    }
    let divided = (machine.cycles() - before) / 10;
    assert_eq!(
        divided,
        2 * base,
        "the same instruction costs twice the clocks"
    );

    // Gating Timer0 resets it and stops its clock.
    {
        let peripherals = machine.peripherals_mut();
        peripherals.timer0.tccr_b = 0x01;
        peripherals.timer0.count = 0x40;
        peripherals.write(0x64, 0x20); // PRTIM0
        assert_eq!(peripherals.timer0.tccr_b, 0, "the gated timer is reset");
        peripherals.write(addr::TCNT0, 0x55); // ignored while gated
    }
    assert_eq!(machine.peripherals().timer0.count, 0);
    assert_eq!(machine.peripherals_mut().read(addr::TCNT0), 0);
    assert_eq!(
        machine.peripherals_mut().read(0x64) & 0x20,
        0x20,
        "PRR keeps the gate bit"
    );
}

// -- 4. Sleep modes --------------------------------------------------------

#[test]
fn sleep_modes_choose_which_peripherals_keep_running() {
    // Power-down stops the system clock, so a running timer cannot advance or
    // wake the core.
    let mut machine = Machine::new();
    load_words(&mut machine, 0, &[SEI, 0x9588, RJMP_SELF]); // sei ; sleep ; rjmp .
    machine.boot();
    {
        let peripherals = machine.peripherals_mut();
        peripherals.timer0.tccr_b = 0x01;
        peripherals.timer0.count = 0;
        peripherals.timer0.timsk = 0x01;
        peripherals.write(0x53, 0x05); // SMCR: SE | power-down
    }
    assert_eq!(machine.peripherals().sleep_mode(), 2);
    assert_eq!(machine.peripherals().wake_cycles(), 16);
    assert_eq!(
        machine.run(2_000),
        Stop::Idle,
        "no clocked interrupt can wake power-down"
    );
    let frozen = machine.peripherals().timer0.count;
    assert!(
        frozen <= 2,
        "only the two instructions before the sleep ticked the timer"
    );
    machine.run(2_000);
    assert_eq!(
        machine.peripherals().timer0.count,
        frozen,
        "the timer is frozen in power-down"
    );

    // Idle keeps the peripherals clocked, so the same timer wakes the core
    // after the shorter wake-up delay.
    let mut machine = Machine::new();
    load_words(&mut machine, 0, &[SEI, 0x9588, RJMP_SELF]);
    let mut handler = vec![ldi(16, 1)];
    handler.extend_from_slice(&sts(16, 0x0100));
    handler.push(RETI);
    load_vector(&mut machine, vector::TIMER0_OVF, &handler);
    machine.boot();
    {
        let peripherals = machine.peripherals_mut();
        peripherals.timer0.tccr_b = 0x01;
        peripherals.timer0.count = 0xfe;
        peripherals.timer0.timsk = 0x01;
        peripherals.write(0x53, 0x01); // SMCR: SE | idle
    }
    assert_eq!(machine.peripherals().sleep_mode(), 0);
    assert_eq!(machine.peripherals().wake_cycles(), 4);
    assert_eq!(machine.run(500), Stop::Budget);
    assert_eq!(machine.sram()[0], 1, "the timer woke the core from idle");
    assert!(!machine.cpu().sleeping());
}

// -- 5. Watchdog reset -----------------------------------------------------

#[test]
fn the_watchdog_resets_the_core_and_wdr_services_it() {
    let mut machine = Machine::new();
    load_words(&mut machine, 0, &[RJMP_SELF]);
    machine.boot();
    machine.peripherals_mut().write(0x60, 0x08); // WDE, longest-free 16 ms

    assert_eq!(machine.run(300_000), Stop::Budget);
    assert_eq!(machine.watchdog_resets(), 1, "the timeout reset the core");
    assert_eq!(machine.pc(), 0, "the core restarted at the reset vector");
    assert_eq!(
        machine.peripherals().watchdog.read_control() & 0x08,
        0,
        "the reset cleared WDTCSR"
    );

    // A WDR before the timeout keeps the core alive.
    let mut machine = Machine::new();
    load_words(&mut machine, 0, &[RJMP_SELF]);
    machine.boot();
    machine.peripherals_mut().write(0x60, 0x08);
    machine.run(150_000);
    machine.peripherals_mut().watchdog_reset();
    machine.run(150_000);
    assert_eq!(machine.watchdog_resets(), 0, "WDR serviced the watchdog");
}

// -- 6. Bus timing ---------------------------------------------------------

#[test]
fn serial_and_bus_transfers_take_their_bit_periods() {
    let mut machine = Machine::new();
    machine.boot();
    let peripherals = machine.peripherals_mut();

    // USART: 8N1 at UBRR = 0 is ten bits of sixteen clocks.
    peripherals.write(addr::UCSR0C, 0x06); // 8 data bits, 1 stop, no parity
    peripherals.write(addr::UDR0, b'A');
    advance(peripherals, 159);
    assert!(
        peripherals.take_console().is_empty(),
        "the byte is still shifting out"
    );
    assert_eq!(peripherals.read(addr::UCSR0A) & 0x40, 0, "TXC0 is clear");
    advance(peripherals, 1);
    assert_eq!(peripherals.take_console(), b"A".to_vec());
    assert_eq!(peripherals.read(addr::UCSR0A) & 0x40, 0x40, "TXC0 rises");

    peripherals.receive(b'Z');
    advance(peripherals, 159);
    assert!(
        !peripherals.usart0.rxc(),
        "the received frame is not complete"
    );
    advance(peripherals, 1);
    assert!(peripherals.usart0.rxc(), "RXC0 rises after the frame time");

    // TWI: TWBR = 2 gives a 20-clock SCL period.
    peripherals.write(addr::TWBR, 2);
    peripherals.write(addr::TWCR, 0xa4); // TWINT | TWSTA | TWEN
    advance(peripherals, 19);
    assert_eq!(peripherals.read(addr::TWCR) & 0x80, 0, "START is in flight");
    advance(peripherals, 1);
    assert_eq!(peripherals.read(addr::TWCR) & 0x80, 0x80, "TWINT for START");
    assert_eq!(peripherals.read(addr::TWSR) & 0xf8, 0x08, "status START");

    peripherals.write(addr::TWDR, 0x84); // SLA+W, address 0x42
    peripherals.write(addr::TWCR, 0x84);
    advance(peripherals, 179);
    assert_eq!(
        peripherals.read(addr::TWCR) & 0x80,
        0,
        "the address byte is in flight"
    );
    advance(peripherals, 1);
    assert_eq!(
        peripherals.read(addr::TWSR) & 0xf8,
        0x18,
        "SLA+W acknowledged"
    );

    // SPI at /4 shifts eight bits in 32 clocks.
    peripherals.write(addr::SPCR, 0x50); // SPE | MSTR | /4
    peripherals.write(addr::SPDR, 0xa5);
    advance(peripherals, 31);
    assert_eq!(
        peripherals.read(addr::SPSR) & 0x80,
        0,
        "SPIF is still clear"
    );
    advance(peripherals, 1);
    assert_eq!(peripherals.read(addr::SPSR) & 0x80, 0x80, "SPIF rises");
}

// -- 7. Timer4 dead time ---------------------------------------------------

#[test]
fn timer4_complementary_outputs_hold_the_dead_time() {
    let mut machine = Machine::for_device(&ATMEGA32U4);
    machine.boot();
    let peripherals = machine.peripherals_mut();
    peripherals.gpio.set_ddr(1, 0xc0); // PC6 and PC7 are outputs
    {
        let timer = &mut peripherals.timer4;
        timer.tccr_b = 0x11; // CS = /1, DTPS = 01: two-clock dead time
        timer.tccr_a = 0x80; // COM4A = clear on match
        timer.tccr_e = 0x40; // ENHC4: complementary outputs on
        timer.ocr_a = 4;
        timer.ocr_c = 0x3ff; // TOP
        timer.count = 0;
    }
    assert_eq!(peripherals.timer4.dead_time(), 2);
    assert!(peripherals.timer4.complementary_enabled());
    assert_eq!(peripherals.timer4.oc_a_level(), Some(true));
    assert_eq!(
        peripherals.timer4.oc_a_complementary_level(),
        Some(false),
        "the dead time holds the inverted output low"
    );
    peripherals.advance(0);
    assert_eq!(
        peripherals.gpio.driven_level(1, 7),
        Some(true),
        "OC4A on PC7"
    );
    assert_eq!(
        peripherals.gpio.driven_level(1, 6),
        Some(false),
        "~OC4A on PC6 is low during the dead time"
    );

    peripherals.timer4.count = 8; // clear of both edges
    assert_eq!(peripherals.timer4.oc_a_level(), Some(false));
    assert_eq!(peripherals.timer4.oc_a_complementary_level(), Some(true));
    peripherals.advance(0);
    assert_eq!(peripherals.gpio.driven_level(1, 7), Some(false));
    assert_eq!(peripherals.gpio.driven_level(1, 6), Some(true));

    // With ENHC4 clear there is no complementary output at all.
    peripherals.timer4.tccr_e = 0;
    assert_eq!(peripherals.timer4.oc_a_complementary_level(), None);
}

// -- 8. Differential ADC ---------------------------------------------------

fn convert(machine: &mut Machine, mux: u8) -> u16 {
    let peripherals = machine.peripherals_mut();
    peripherals.write(addr::ADMUX, mux);
    peripherals.write(addr::ADCSRA, 0xc7); // ADEN | ADSC | /128
    advance(peripherals, 13 * 128); // thirteen ADC clocks
    u16::from(peripherals.adc.adcl) | (u16::from(peripherals.adc.adch) << 8)
}

#[test]
fn differential_adc_channels_apply_their_gain() {
    let mut machine = Machine::for_device(&ATMEGA32U4);
    machine.boot();
    {
        let peripherals = machine.peripherals_mut();
        peripherals.set_analog_input(0, 0);
        peripherals.set_analog_input(1, 1_000_000); // 1.0 V
        peripherals.adc.set_reference(5_000_000);
    }

    // MUX 0x10 is ADC0 - ADC1 with 1x gain: -1 V / 5 V * 512 = -102, which
    // is 1024 - 102 = 922 in two's complement.
    assert_eq!(convert(&mut machine, 0x10), 922);

    // MUX 0x12 is ADC2 - ADC1; with ADC2 at 1 V and ADC1 at 0 V it is +102.
    {
        let peripherals = machine.peripherals_mut();
        peripherals.set_analog_input(1, 0);
        peripherals.set_analog_input(2, 1_000_000);
    }
    assert_eq!(convert(&mut machine, 0x12), 102);

    // MUX 0x09 is ADC1 - ADC0 with 10x gain; 0.1 V becomes 1 V at the input.
    machine.peripherals_mut().set_analog_input(1, 100_000);
    assert_eq!(convert(&mut machine, 0x09), 102);

    // The same codes are single-ended on the ATmega328P, which has no
    // differential table: 0x10 names channel 0 (0 V here).
    let mut single = Machine::new();
    single.boot();
    assert_eq!(convert(&mut single, 0x10), 0);
}
