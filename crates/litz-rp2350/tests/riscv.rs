//! The RP2350's second processor choice: a Hazard3 (RV32IMAC) hart in the
//! same sockets, selected by `OTP.ARCHSEL`, running the same peripherals.
//!
//! The fixture builds the image twice, once in Thumb and once in RV32, so the
//! same Pico 2 boot handoff, UART and pin routing have to work for both.

use litz_board::{Chip, ImageKind};
use litz_rp2350::machine::{Architecture, Stop};
use litz_rp2350::{Machine, Rp2350};

const FLASH_BASE: u32 = 0x1000_0000;
const SRAM_BASE: u32 = 0x2000_0000;
const ROM_HANDOFF: u32 = 0x0000_0008;
const APP_CODE: u32 = FLASH_BASE + 0x108;
const SRAM_TOP: u32 = 0x2008_2000;

fn riscv_machine() -> Machine {
    let mut machine = Machine::new();
    machine.set_architecture(Architecture::Riscv);
    machine
        .load_flash(0, &litz_fixture::pico2::blink_riscv(15, 1))
        .unwrap();
    machine
}

#[test]
fn the_rom_hands_a_riscv_image_its_stack_and_entry_point() {
    let mut machine = riscv_machine();
    machine.boot();
    assert_eq!(machine.architecture(), Architecture::Riscv);
    assert_eq!(machine.pc(), SRAM_BASE);
    assert_eq!(machine.rv.x[2], SRAM_TOP);
    assert_eq!(machine.rv.x[1], ROM_HANDOFF);

    // lui, ret, then the ROM's handoff into the application.
    machine.step().unwrap();
    machine.step().unwrap();
    assert_eq!(machine.pc(), ROM_HANDOFF);
    machine.step().unwrap();
    // The handoff lands on the vector table's entry, and the step finishes
    // the first instruction there.
    assert_eq!(machine.pc(), APP_CODE + 4);
    assert_eq!(machine.rv.x[2], SRAM_TOP - 0x100);
    assert_eq!(machine.rv.x[1], 0);
}

#[test]
fn archsel_records_the_selection_the_way_the_otp_does() {
    let mut machine = Machine::new();
    assert_eq!(machine.architecture(), Architecture::Arm);
    assert_eq!(machine.periph_mut().otp.read(0x158), 0);

    machine.set_architecture(Architecture::Riscv);
    assert_eq!(machine.periph_mut().otp.read(0x158), 0x3);
    assert_eq!(machine.periph_mut().otp.read(0x15c), 0x3);

    // A reset rebuilds the peripherals, and the selection has to survive it.
    machine.reset();
    assert_eq!(machine.periph_mut().otp.read(0x158), 0x3);

    machine.set_architecture(Architecture::Arm);
    assert_eq!(machine.periph_mut().otp.read(0x158), 0);
}

#[test]
fn a_riscv_pico2_prints_the_banner_and_blinks() {
    let mut machine = riscv_machine();
    machine.boot();
    let stop = machine.run(2_000_000);
    assert!(
        matches!(stop, Stop::Budget | Stop::Idle),
        "the RISC-V image stopped with {stop:?}: {:?}",
        machine.fault()
    );
    let console = String::from_utf8_lossy(&machine.take_console()).into_owned();
    assert!(console.contains("litz: pico2"), "{console:?}");

    let toggle = machine
        .take_outputs()
        .into_iter()
        .find(|&(pin, _)| pin == 15);
    assert!(toggle.is_some(), "GP15 never moved");
}

#[test]
fn the_chip_debug_surface_reports_the_hazard3_hart() {
    let mut chip = Rp2350::new();
    chip.set_architecture(Architecture::Riscv);
    chip.load_image(
        ImageKind::Firmware,
        0,
        &litz_fixture::pico2::blink_riscv(15, 1),
    )
    .unwrap();
    let entry = chip.boot().unwrap();
    assert_eq!(entry, SRAM_BASE);

    // Through stage 2 and into the application.
    for _ in 0..4 {
        let _ = chip.machine_mut().step();
    }
    let file = chip
        .debug_register_file()
        .expect("the hazard3 reports its registers");
    assert_eq!(file[32], chip.machine().pc());
    assert_eq!(file[2], SRAM_TOP - 0x100);
    let text = chip.registers();
    assert!(text.contains("x10="), "{text}");
    assert!(text.contains("mstatus="), "{text}");

    let listing = chip.debug_disassemble(APP_CODE, 2);
    assert!(listing.contains("lui"), "{listing}");
}

#[test]
fn both_sockets_can_hold_a_hazard3() {
    let mut machine = riscv_machine();
    machine.boot();
    assert_eq!(machine.rv.hart, 0);
    assert_eq!(machine.rv1.hart, 1);
    // The second hart stays parked until the FIFO handoff starts it.
    assert!(!machine.core1_started());
}

#[test]
fn the_vector_entry_word_picks_the_socket_pair() {
    let mut chip = Rp2350::new();
    chip.load_image(ImageKind::Firmware, 0, &litz_fixture::pico2::blink(15, 1))
        .unwrap();
    assert_eq!(chip.architecture(), litz_rp2350::Architecture::Arm);
    chip.load_image(
        ImageKind::Firmware,
        0,
        &litz_fixture::pico2::blink_riscv(15, 1),
    )
    .unwrap();
    assert_eq!(chip.architecture(), litz_rp2350::Architecture::Riscv);
}
