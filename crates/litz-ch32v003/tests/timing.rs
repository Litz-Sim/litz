//! Bus timing: a tight load/store loop pays the SRAM and APB latency, and a
//! flash fetch pays the Flash wait state the RCC clock demands.

mod common;

use common::*;
use litz_ch32v003::bus::{APB_ACCESS_CYCLES, SRAM_ACCESS_CYCLES};
use litz_ch32v003::{Machine, Stop};

const SRAM: u32 = 0x2000_0000;
const GPIOC: u32 = 0x4001_1000;

/// Ten iterations of `lw; sw; addi; bne` over `base`.
///
/// The loop starts at 0x20 and branches back by three words (12 bytes). It
/// ends in `ebreak`, so the machine's cycle count is exactly the work done.
fn loop_image(base: u32) -> Vec<u8> {
    let [hi1, lo1] = li32(1, base);
    let mut image = Image::new();
    image.word(0, jal(0, 0x10));
    image.place(
        0x10,
        &[
            hi1,
            lo1,            // x1 = base
            addi(2, 0, 0),  // iteration counter
            addi(5, 0, 10), // ten iterations
            lw(3, 1, 0),    // loop at 0x20
            sw(3, 1, 4),
            addi(2, 2, 1),
            bne(2, 5, -12), // back to 0x20
            EBREAK,
        ],
    );
    image.bytes()
}

fn run_loop(base: u32) -> u64 {
    let mut machine = Machine::new();
    machine.load_flash(0, &loop_image(base)).unwrap();
    machine.boot();
    // Skip the reset jump so the measured count is only the loop's work.
    machine.cpu.pc = 0x10;
    assert_eq!(machine.run(10_000), Stop::Halted, "{:?}", machine.fault());
    machine.cycles()
}

#[test]
fn a_tight_load_store_loop_pays_the_sram_latency() {
    // Setup is 4 cycles (lui+addi+addi+addi). Each of nine taken iterations
    // costs lw (2 + 1 SRAM) + sw (2 + 1 SRAM) + addi (1) + bne (2) = 9
    // cycles; the last iteration's bne is not taken (1), so the loop is 89.
    let expected = 4
        + 9 * (2 + SRAM_ACCESS_CYCLES + 2 + SRAM_ACCESS_CYCLES + 1 + 2)
        + (2 + SRAM_ACCESS_CYCLES + 2 + SRAM_ACCESS_CYCLES + 1 + 1);
    assert_eq!(run_loop(SRAM), expected);
}

#[test]
fn an_apb_access_costs_more_than_an_sram_one() {
    let sram = run_loop(SRAM);
    let apb = run_loop(GPIOC);
    // Both the load and the store cross the APB bridge: one extra cycle each
    // per iteration, for ten iterations.
    assert_eq!(
        apb,
        sram + 2 * APB_ACCESS_CYCLES.saturating_sub(SRAM_ACCESS_CYCLES) * 10
    );
    assert!(apb > sram);
}
