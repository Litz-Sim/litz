//! The STC89C52RC extensions beyond the classic 8052: INT2/INT3, the
//! auxiliary RAM behind `MOVX`, the watchdog, Timer 2's up/down and clock-out
//! modes, stopped-mode pin wake, the UART's ninth bit, and `DA A`'s
//! auxiliary-carry rule.

mod common;

use common::Asm;
use litz_8051::{
    DEBUG_XRAM_BASE, INT0_GPIO, INT2_GPIO, INT3_GPIO, Machine, T0_GPIO, T2_GPIO, T2EX_GPIO, auxr,
    ie, psw, scon, sfr, t2con, t2mod, tcon, wdt, xicon,
};

fn nop_machine() -> Machine {
    let mut machine = Machine::new();
    machine.load_bin(&vec![0x00; 1024], 0).unwrap();
    machine.boot();
    machine
}

fn boot(program: &[u8]) -> Machine {
    let mut machine = Machine::new();
    machine.load_bin(program, 0).unwrap();
    machine.boot();
    machine
}

// -- item 1: INT2/INT3 -----------------------------------------------------

#[test]
fn int2_on_p4_3_vectors_at_0033_in_edge_mode() {
    let mut machine = nop_machine();
    machine.write_sfr(sfr::IE, ie::EA);
    machine.write_sfr(sfr::XICON, xicon::EX2 | xicon::IT2);

    machine.set_input(INT2_GPIO, true);
    machine.set_input(INT2_GPIO, false);
    assert_ne!(machine.read_sfr(sfr::XICON) & xicon::IE2, 0, "edge latched");

    machine.step().unwrap();
    assert_eq!(machine.pc(), 0x0033, "INT2's vector");
    assert_eq!(
        machine.read_sfr(sfr::XICON) & xicon::IE2,
        0,
        "hardware cleared the edge flag on entry"
    );
}

#[test]
fn int3_follows_the_pin_in_level_mode() {
    let mut machine = nop_machine();
    machine.write_sfr(sfr::IE, ie::EA);
    machine.write_sfr(sfr::XICON, xicon::EX3); // IT3 = 0: low level

    machine.set_input(INT3_GPIO, false);
    assert_ne!(
        machine.read_sfr(sfr::XICON) & xicon::IE3,
        0,
        "a low level requests INT3"
    );
    machine.step().unwrap();
    assert_eq!(machine.pc(), 0x003B, "INT3's vector");

    // Level mode leaves the flag following the pin after vectoring.
    machine.set_input(INT3_GPIO, true);
    assert_eq!(machine.read_sfr(sfr::XICON) & xicon::IE3, 0);
}

#[test]
fn int2_and_int3_share_the_ip_and_iph_priority_ladder() {
    let mut machine = nop_machine();
    machine.write_sfr(sfr::IE, ie::EA);
    // Both edge-triggered, INT3 at level 1 (PX3) and INT2 at level 2
    // (IPH.PX2H), so INT2 wins even though INT3 polls first.
    machine.write_sfr(
        sfr::XICON,
        xicon::EX2 | xicon::EX3 | xicon::IT2 | xicon::IT3 | xicon::PX3,
    );
    machine.write_sfr(sfr::IPH, 0x40);

    machine.set_input(INT2_GPIO, true);
    machine.set_input(INT2_GPIO, false);
    machine.set_input(INT3_GPIO, true);
    machine.set_input(INT3_GPIO, false);

    machine.step().unwrap();
    assert_eq!(
        machine.pc(),
        0x0033,
        "level 2 (IPH:IP = 10) beats level 1 (01)"
    );
}

// -- item 2: auxiliary RAM behind MOVX -------------------------------------

#[test]
fn movx_hits_the_on_chip_auxiliary_ram_when_extram_is_clear() {
    let mut asm = Asm::new();
    asm.mov_dptr(0x0040);
    asm.mov_a(0x5A);
    asm.op(0xF0); // MOVX @DPTR, A
    asm.clr_a();
    asm.op(0xE0); // MOVX A, @DPTR
    asm.mov_direct_a(0x30);
    asm.label("here");
    asm.sjmp("here");

    let mut machine = boot(&asm.finish());
    for _ in 0..6 {
        machine.step().unwrap();
    }

    assert_eq!(machine.aux()[0x40], 0x5A, "the write landed in the aux RAM");
    assert_eq!(machine.read_xdata(0x40), 0, "external XDATA was untouched");
    assert_eq!(
        machine.read_iram(0x30),
        0x5A,
        "the read came back through A"
    );
    assert_eq!(
        machine.debug_read_memory(DEBUG_XRAM_BASE + 0x40, 1),
        vec![0x5A],
        "the debug map exposes the aux RAM"
    );
}

#[test]
fn movx_at_ri_also_reaches_the_auxiliary_ram() {
    let mut asm = Asm::new();
    asm.mov_direct(sfr::P2, 0x00); // MOVX @Ri takes its high byte from P2
    asm.mov_r(0, 0x40);
    asm.mov_a(0x33);
    asm.op(0xF2); // MOVX @R0, A
    asm.clr_a();
    asm.op(0xE2); // MOVX A, @R0
    asm.mov_direct_a(0x31);
    asm.label("here");
    asm.sjmp("here");

    let mut machine = boot(&asm.finish());
    for _ in 0..7 {
        machine.step().unwrap();
    }

    assert_eq!(machine.aux()[0x40], 0x33);
    assert_eq!(machine.read_iram(0x31), 0x33);
    assert_eq!(machine.read_xdata(0x40), 0, "external memory untouched");
}

#[test]
fn setting_extram_hands_the_low_page_back_to_external_memory() {
    let mut asm = Asm::new();
    asm.mov_direct(sfr::AUXR, auxr::EXTRAM);
    asm.mov_dptr(0x0040);
    asm.mov_a(0x77);
    asm.op(0xF0); // MOVX @DPTR, A
    asm.label("here");
    asm.sjmp("here");

    let mut machine = boot(&asm.finish());
    for _ in 0..4 {
        machine.step().unwrap();
    }

    assert_eq!(machine.read_xdata(0x40), 0x77, "the write went outside");
    assert_eq!(machine.aux()[0x40], 0, "the aux RAM stayed clear");
}

// -- item 3: watchdog ------------------------------------------------------

/// SJMP . — one instruction that burns two machine cycles without moving the
/// program counter, so a watchdog test can run for tens of thousands of
/// cycles inside an 8 KiB image.
fn spin_machine() -> Machine {
    let mut machine = Machine::new();
    machine.load_bin(&[0x80, 0xFE], 0).unwrap();
    machine.boot();
    machine
}

#[test]
fn the_watchdog_resets_the_machine_after_its_prescaled_period() {
    let mut machine = spin_machine();
    machine.set_acc(0x5A);
    machine.write_iram(0x20, 0xAA);
    // PS = 0: pre-scale 2, so 12 * 2 * 32768 oscillator clocks (65536
    // machine cycles, 32768 SJMPs) before the reset.
    machine.write_sfr(sfr::WDT_CONTR, wdt::EN_WDT);

    let mut reset = false;
    for _ in 0..40_000 {
        machine.step().unwrap();
        if machine.read_sfr(sfr::WDT_CONTR) & wdt::WDT_RESET != 0 {
            reset = true;
            break;
        }
    }

    assert!(reset, "the watchdog overflowed within its period");
    assert_eq!(machine.pc(), 0, "the reset vector is back at zero");
    assert_eq!(machine.acc(), 0, "the registers took their reset values");
    assert_eq!(
        machine.read_sfr(sfr::WDT_CONTR) & wdt::EN_WDT,
        0,
        "a watchdog reset leaves the watchdog stopped"
    );
    assert_eq!(machine.read_iram(0x20), 0xAA, "the reset is a warm start");
}

#[test]
fn clearing_the_watchdog_restarts_its_count() {
    let mut machine = spin_machine();
    machine.write_sfr(sfr::WDT_CONTR, wdt::EN_WDT);

    // 30000 SJMPs retire 60000 machine cycles, still inside the 65536-cycle
    // period.
    for _ in 0..30_000 {
        machine.step().unwrap();
    }
    machine.write_sfr(sfr::WDT_CONTR, wdt::EN_WDT | wdt::CLR_WDT);

    // Another 5000 SJMPs would have crossed the original deadline.
    for _ in 0..5_000 {
        machine.step().unwrap();
    }
    assert_eq!(
        machine.read_sfr(sfr::WDT_CONTR) & wdt::WDT_RESET,
        0,
        "CLR_WDT restarted the count"
    );
}

// -- item 4: T2MOD ---------------------------------------------------------

#[test]
fn dcen_counts_up_while_t2ex_is_high() {
    let mut machine = nop_machine();
    machine.write_sfr(sfr::T2MOD, t2mod::DCEN);
    machine.write_sfr(sfr::T2CON, t2con::TR2);
    machine.write_sfr(sfr::RCAP2H, 0x12);
    machine.write_sfr(sfr::RCAP2L, 0x34);
    machine.write_sfr(sfr::TH2, 0xFF);
    machine.write_sfr(sfr::TL2, 0xFF);
    machine.set_input(T2EX_GPIO, true);

    machine.step().unwrap(); // 0xffff -> overflow
    assert_ne!(machine.read_sfr(sfr::T2CON) & t2con::TF2, 0);
    assert_eq!(machine.read_sfr(sfr::TH2), 0x12, "reloaded from RCAP2");
    assert_eq!(machine.read_sfr(sfr::TL2), 0x34);
}

#[test]
fn dcen_counts_down_while_t2ex_is_low_and_reloads_ffff() {
    let mut machine = nop_machine();
    machine.write_sfr(sfr::T2MOD, t2mod::DCEN);
    machine.write_sfr(sfr::T2CON, t2con::TR2);
    machine.write_sfr(sfr::RCAP2H, 0x12);
    machine.write_sfr(sfr::RCAP2L, 0x34);
    machine.write_sfr(sfr::TH2, 0x12);
    machine.write_sfr(sfr::TL2, 0x35);
    machine.set_input(T2EX_GPIO, false);

    // 0x1235 -> 0x1234 equals RCAP2: underflow, flag, reload 0xffff.
    machine.step().unwrap();
    assert_ne!(machine.read_sfr(sfr::T2CON) & t2con::TF2, 0);
    assert_eq!(machine.read_sfr(sfr::TH2), 0xFF);
    assert_eq!(machine.read_sfr(sfr::TL2), 0xFF);
}

#[test]
fn t2oe_outputs_the_clock_on_p1_0_without_raising_tf2() {
    let mut machine = nop_machine();
    machine.write_sfr(sfr::T2MOD, t2mod::T2OE);
    machine.write_sfr(sfr::T2CON, t2con::TR2); // C/T2 = 0
    machine.write_sfr(sfr::RCAP2H, 0xFF);
    machine.write_sfr(sfr::RCAP2L, 0xFE);
    machine.write_sfr(sfr::TH2, 0xFF);
    machine.write_sfr(sfr::TL2, 0xFE);

    // Six increments per machine cycle over a period of two toggles P1.0
    // three times, and clock-out must never set TF2.
    machine.step().unwrap();

    assert_eq!(
        machine.read_sfr(sfr::T2CON) & t2con::TF2,
        0,
        "clock-out does not request an interrupt"
    );
    assert_eq!(machine.read_sfr(sfr::TH2), 0xFF, "reloaded from RCAP2");
    assert_eq!(machine.read_sfr(sfr::TL2), 0xFE);
    let edges = machine.take_outputs();
    assert!(
        edges.iter().any(|(gpio, _)| *gpio == T2_GPIO),
        "P1.0 toggled: {edges:?}"
    );
}

// -- item 5: stopped-mode pin wake -----------------------------------------

#[test]
fn idle_is_left_by_activity_on_a_wake_pin() {
    let mut machine = nop_machine();
    machine.write_sfr(sfr::PCON, 0x01); // IDL
    machine.step().unwrap();
    assert_ne!(machine.read_sfr(sfr::PCON) & 0x01, 0, "the core is idle");

    machine.set_input(T0_GPIO, false); // T0 is a wake source
    machine.step().unwrap(); // consumes the wake
    assert_eq!(machine.read_sfr(sfr::PCON) & 0x01, 0, "IDL was cleared");

    machine.step().unwrap();
    assert_eq!(machine.pc(), 1, "execution resumed at the next instruction");
}

#[test]
fn power_down_is_left_by_int0_but_not_by_an_ordinary_pin() {
    let mut machine = nop_machine();
    machine.write_sfr(sfr::PCON, 0x02); // PD
    machine.step().unwrap();
    assert_ne!(machine.read_sfr(sfr::PCON) & 0x02, 0);

    machine.set_input(5, false); // P0.5 is not a wake source
    machine.step().unwrap();
    assert_ne!(
        machine.read_sfr(sfr::PCON) & 0x02,
        0,
        "an ordinary pin does not wake power-down"
    );

    machine.set_input(INT0_GPIO, false);
    machine.step().unwrap();
    assert_eq!(machine.read_sfr(sfr::PCON) & 0x02, 0, "INT0 woke the core");
}

// -- item 6: the UART's ninth bit ------------------------------------------

#[test]
fn sm2_filters_frames_whose_ninth_bit_is_clear_in_modes_2_and_3() {
    let mut machine = nop_machine();
    machine.write_sfr(sfr::SCON, scon::SM0 | scon::SM2 | scon::REN); // mode 2

    machine.push_rx(0x11, false);
    machine.run(2_000);
    assert_eq!(
        machine.read_sfr(sfr::SCON) & scon::RI,
        0,
        "framed out by SM2"
    );
    assert_eq!(machine.read_sfr(sfr::SCON) & scon::RB8, 0);
    assert_eq!(machine.sbuf(), 0x11, "SBUF still took the byte");

    machine.push_rx(0x22, true);
    machine.run(2_000);
    assert_ne!(
        machine.read_sfr(sfr::SCON) & scon::RI,
        0,
        "address frame accepted"
    );
    assert_ne!(machine.read_sfr(sfr::SCON) & scon::RB8, 0);
    assert_eq!(machine.sbuf(), 0x22);
}

#[test]
fn mode_1_ignores_sm2_and_fills_rb8_with_the_stop_bit() {
    let mut machine = nop_machine();
    machine.write_sfr(sfr::TMOD, 0x20);
    machine.write_sfr(sfr::TH1, 0xFD);
    machine.write_sfr(sfr::SCON, 0x40 | scon::SM2 | scon::REN); // mode 1, SM2 set
    machine.write_sfr(sfr::TCON, tcon::TR1);

    machine.push_rx(0x5A, false);
    machine.run(50_000);

    assert_eq!(machine.sbuf(), 0x5A);
    assert_ne!(
        machine.read_sfr(sfr::SCON) & scon::RI,
        0,
        "SM2 does not filter mode 1"
    );
    assert_ne!(
        machine.read_sfr(sfr::SCON) & scon::RB8,
        0,
        "RB8 holds the stop bit"
    );
}

#[test]
fn tb8_is_a_writable_bit_of_scon() {
    let mut machine = nop_machine();
    machine.write_sfr(sfr::SCON, scon::TB8);
    assert_ne!(machine.read_sfr(sfr::SCON) & scon::TB8, 0);
    machine.write_sfr(sfr::SCON, 0);
    assert_eq!(machine.read_sfr(sfr::SCON) & scon::TB8, 0);
}

// -- item 7: DA A's auxiliary carry ----------------------------------------

#[test]
fn da_a_sets_ac_when_the_low_nibble_exceeds_nine() {
    let mut asm = Asm::new();
    asm.mov_a(0xFA);
    asm.da_a();
    asm.label("here");
    asm.sjmp("here");

    let mut machine = boot(&asm.finish());
    machine.step().unwrap(); // MOV A
    machine.step().unwrap(); // DA A

    assert_eq!(machine.acc(), 0x60);
    assert!(machine.carry(), "the high nibble adjusted");
    assert!(
        machine.auxiliary_carry(),
        "the low nibble was greater than 9"
    );
}

#[test]
fn da_a_does_not_set_ac_merely_because_the_carry_in_did() {
    let mut asm = Asm::new();
    asm.mov_a(0x10);
    asm.da_a();
    asm.label("here");
    asm.sjmp("here");

    let mut machine = boot(&asm.finish());
    machine.step().unwrap(); // MOV A
    // Inject AC = 1 with a low nibble that does not itself need adjusting.
    machine.write_sfr(sfr::PSW, psw::AC);
    machine.step().unwrap(); // DA A

    assert_eq!(machine.acc(), 0x16, "AC forced the low correction");
    assert!(
        !machine.auxiliary_carry(),
        "STC sets AC from the pre-adjust low nibble, not from the correction"
    );
    assert!(!machine.carry());
}
