//! A Raspberry Pi Pico 2 firmware image, assembled by hand.
//!
//! The RP2350 boots the same way the RP2040 does: the ROM copies the first
//! 256 bytes of flash into SRAM and calls them, and that stage 2 returns to
//! the ROM, which then loads the application's stack and entry point from the
//! vector table one sector in. [`blink`] writes both halves of that layout for
//! the RP2350's address map, so [`litz_rp2350::Machine::boot`] can run it
//! without special cases.
//!
//! The application configures GP0 as UART0 TX and blinks a GPIO, which is
//! enough for the CLI and any wasm host to show a Pico 2 doing something.
//! [`blink_riscv`] writes the same program for a Hazard3 socket, one
//! instruction set down.

use super::encoder::{self, A0, A1, T0, ZERO};
use super::thumb::{self, LR, Thumb};

/// The QSPI memory interface stage 2 exists to configure on real hardware.
pub const XIP_QMI_BASE: u32 = 0x400d_0000;
/// Where the ROM runs stage 2 from.
pub const SRAM_BASE: u32 = 0x2000_0000;

/// Where the RP2350 maps QSPI flash.
pub const FLASH_BASE: u32 = 0x1000_0000;
/// The top of SRAM (520 KiB), where the bootrom leaves the stack pointer.
pub const SRAM_TOP: u32 = 0x2008_2000;
/// Bytes the ROM copies out of flash before the first instruction.
pub const STAGE2_LEN: usize = 256;
/// The application's vector table, one copy block into flash.
pub const APP_ADDR: u32 = FLASH_BASE + STAGE2_LEN as u32;
/// First instruction of the application, right after its two vector words.
pub const APP_CODE: u32 = APP_ADDR + 8;

/// CPU clock in hertz. The delay loop is calibrated against this.
pub const CPU_HZ: u32 = 150_000_000;

const UART0_BASE: u32 = 0x4007_0000;
/// IO_BANK0: one 8-byte window per pin, the status word first and the
/// function select after it.
const IO_BANK0_BASE: u32 = 0x4002_8000;
/// Function selects: UART0's transmit signal, and SIO.
const FUNCSEL_UART: u32 = 2;
const FUNCSEL_SIO: u32 = 5;
// The RP2350 interleaves its second GPIO bank between the low-bank
// registers, so the low-bank set and clear words sit two words apart.
const SIO_OUT_SET: u32 = 0xd000_0018;
const SIO_OUT_CLR: u32 = 0xd000_0020;
const SIO_OE_SET: u32 = 0xd000_0038;

/// PL011 divisor for 115200 baud from the 150 MHz peripheral clock:
/// 150 MHz / (16 × 115200) = 81.38, so 81 and 24/64.
const IBRD: u32 = 81;
const FBRD: u32 = 24;

/// The 256-byte stage 2 the ROM copies into SRAM.
///
/// This is code, not a vector table: the ROM calls it with LR pointing at the
/// handoff, so returning is what starts the application. Touching the QMI
/// block first keeps the shape of a real flash second stage, which exists to
/// bring the external QSPI part up.
pub fn stage2() -> Vec<u8> {
    let mut t = Thumb::new();
    t.push(0);
    t.ldr_const(3, XIP_QMI_BASE);
    t.pop(0);
    let mut bytes = t.link(SRAM_BASE);
    bytes.resize(STAGE2_LEN, 0);
    bytes
}

/// A Pico 2 image that prints `litz: pico2` on UART0 (GP0) and blinks
/// `gpio` with a half-period of `period_ms`.
///
/// # Panics
///
/// Panics if `gpio` is not a pin the SIO block drives (`0..=29`).
pub fn blink(gpio: u8, period_ms: u32) -> Vec<u8> {
    assert!(gpio < 30, "the RP2350 has GPIO0 through GPIO29");
    let mask = 1u32 << gpio;
    // Two cycles per iteration: the counter and the branch.
    let count = (CPU_HZ / 1000 * period_ms / 2).max(1);

    let mut t = Thumb::new();
    t.push(0x00f0); // r4-r7, lr
    // IO_BANK0: GP0 carries UART0's transmitter and the blinking pin belongs
    // to SIO, the routing `gpio_set_function` performs. A pin the mux has not
    // handed to a block stays on its reset function and drives nothing.
    t.ldr_const(0, IO_BANK0_BASE + 0x004);
    t.ldr_const(1, FUNCSEL_UART);
    t.str(1, 0, 0);
    t.ldr_const(0, IO_BANK0_BASE + 0x004 + 8 * u32::from(gpio));
    t.ldr_const(1, FUNCSEL_SIO);
    t.str(1, 0, 0);

    // SIO: make the pin an output.
    t.ldr_const(5, SIO_OE_SET);
    t.ldr_const(7, mask);
    t.str(7, 5, 0);
    t.ldr_const(5, SIO_OUT_SET);
    t.ldr_const(6, SIO_OUT_CLR);

    // UART0 at 115200 8N1 with the FIFOs on.
    t.ldr_const(4, UART0_BASE);
    t.ldr_const(0, IBRD);
    t.str(0, 4, 0x24);
    t.ldr_const(0, FBRD);
    t.str(0, 4, 0x28);
    t.ldr_const(0, 0x70);
    t.str(0, 4, 0x2c);
    t.ldr_const(0, 0x0301); // UARTEN | TXE | RXE
    t.str(0, 4, 0x30);

    // Print the banner one byte at a time, waiting for TXFF to clear.
    let message = t.data(b"litz: pico2\r\n\0");
    t.ldr_data(1, message);
    t.ldr_const(3, 1 << 5); // FR.TXFF
    let print = t.here();
    t.ldrb(2, 1, 0);
    t.cmp(2, 0);
    let banner_done = t.bcond_forward(thumb::cond::EQ);
    let tx_full = t.here();
    t.ldr(0, 4, 0x18);
    t.tst(0, 3);
    t.bcond(thumb::cond::NE, tx_full);
    t.strb(2, 4, 0);
    t.adds(1, 1);
    t.b(print);

    // Blink forever.
    let spin = t.here();
    t.bind(banner_done, spin);
    t.str(7, 5, 0); // on
    t.ldr_const(0, count);
    let first_delay = t.bl_forward();
    t.str(7, 6, 0); // off
    t.ldr_const(0, count);
    let second_delay = t.bl_forward();
    t.b(spin);

    let delay = t.here();
    t.bind(first_delay, delay);
    t.bind(second_delay, delay);
    t.subs(0, 1);
    t.bcond(thumb::cond::NE, delay);
    t.bx(LR);

    let app = t.link(APP_CODE);

    let stage2 = stage2();

    let at = (APP_ADDR - FLASH_BASE) as usize;
    let mut image = vec![0u8; at + 8 + app.len()];
    image[..stage2.len()].copy_from_slice(&stage2);
    image[at..at + 4].copy_from_slice(&SRAM_TOP.to_le_bytes());
    image[at + 4..at + 8].copy_from_slice(&(APP_CODE | 1).to_le_bytes());
    image[at + 8..].copy_from_slice(&app);
    debug_assert!(stage2.len() <= STAGE2_LEN);
    image
}

/// Where the RISC-V image's banner sits, one sector past the vector table.
/// Fixing the address keeps the banner loadable with a `li` the assembler can
/// emit before the code length is known.
const RV_DATA: u32 = FLASH_BASE + 0x300;

/// The same 256-byte stage 2, written for a Hazard3 socket: touch the QMI
/// block and return to the ROM's handoff address in `ra`.
pub fn stage2_riscv() -> Vec<u8> {
    let mut bytes = Vec::new();
    for word in [encoder::lui(T0, XIP_QMI_BASE >> 12), encoder::ret()] {
        bytes.extend_from_slice(&word.to_le_bytes());
    }
    bytes.resize(STAGE2_LEN, 0);
    bytes
}

/// A Pico 2 image for the RISC-V sockets: the same UART banner and `gpio`
/// blink as [`blink`], emitted as RV32IMAC.
///
/// The application's vector table holds the stack pointer and the entry
/// point, the same two words the Arm image writes; only the entry word lacks
/// a Thumb bit, because a Hazard3 fetches whole instructions.
///
/// # Panics
///
/// Panics if `gpio` is not a pin the SIO block drives (`0..=29`).
pub fn blink_riscv(gpio: u8, period_ms: u32) -> Vec<u8> {
    assert!(gpio < 30, "the RP2350 has GPIO0 through GPIO29");
    let mask = 1u32 << gpio;
    // `addi` plus `bne`, two cycles per iteration.
    let count = (CPU_HZ / 1000 * period_ms / 2).max(1);

    // x8 and x9 hold the SIO set/clear words, x18 the UART, x19 the mask.
    const S0: u32 = 8;
    const S1: u32 = 9;
    const S2: u32 = 18;
    const S3: u32 = 19;
    const A2: u32 = 12;

    let mut code: Vec<u32> = Vec::new();

    // IO_BANK0: GP0 carries UART0's transmitter, `gpio` goes to SIO.
    code.extend(encoder::li(S0, IO_BANK0_BASE + 0x004));
    code.extend(encoder::li(T0, FUNCSEL_UART));
    code.push(encoder::sw(T0, S0, 0));
    code.extend(encoder::li(S0, IO_BANK0_BASE + 0x004 + 8 * u32::from(gpio)));
    code.extend(encoder::li(T0, FUNCSEL_SIO));
    code.push(encoder::sw(T0, S0, 0));

    // SIO: make the pin an output.
    code.extend(encoder::li(S0, SIO_OE_SET));
    code.extend(encoder::li(S3, mask));
    code.push(encoder::sw(S3, S0, 0));
    code.extend(encoder::li(S0, SIO_OUT_SET));
    code.extend(encoder::li(S1, SIO_OUT_CLR));

    // UART0 at 115200 8N1 with the FIFOs on.
    code.extend(encoder::li(S2, UART0_BASE));
    code.extend(encoder::li(T0, IBRD));
    code.push(encoder::sw(T0, S2, 0x24));
    code.extend(encoder::li(T0, FBRD));
    code.push(encoder::sw(T0, S2, 0x28));
    code.extend(encoder::li(T0, 0x70));
    code.push(encoder::sw(T0, S2, 0x2c));
    code.extend(encoder::li(T0, 0x0301)); // UARTEN | TXE | RXE
    code.push(encoder::sw(T0, S2, 0x30));

    // Print the banner one byte at a time, waiting for TXFF to clear.
    code.extend(encoder::li(A1, RV_DATA));
    let print = at(&code);
    code.push(encoder::lbu(A2, A1, 0));
    let banner_branch = code.len();
    code.push(0);
    let tx_full = at(&code);
    code.push(encoder::lw(A0, S2, 0x18));
    code.push(encoder::andi(A0, A0, 1 << 5)); // FR.TXFF
    let tx_full_branch = code.len();
    code.push(0);
    code.push(encoder::sb(A2, S2, 0));
    code.push(encoder::addi(A1, A1, 1));
    code.push(encoder::jal(ZERO, print - at(&code)));
    let banner_done = at(&code);
    code[banner_branch] = encoder::beq(A2, ZERO, banner_done - at_index(banner_branch));
    code[tx_full_branch] = encoder::bne(A0, ZERO, tx_full - at_index(tx_full_branch));

    // Blink forever.
    let spin = at(&code);
    code.push(encoder::sw(S3, S0, 0)); // on
    code.extend(encoder::li(A0, count));
    let first_delay_branch = code.len();
    code.push(0);
    code.push(encoder::sw(S3, S1, 0)); // off
    code.extend(encoder::li(A0, count));
    let second_delay_branch = code.len();
    code.push(0);
    code.push(encoder::jal(ZERO, spin - at(&code)));

    let delay = at(&code);
    code.push(encoder::addi(A0, A0, -1));
    let here = at(&code);
    code.push(encoder::bne(A0, ZERO, delay - here));
    code.push(encoder::ret());

    code[first_delay_branch] = encoder::jal(1, delay - at_index(first_delay_branch));
    code[second_delay_branch] = encoder::jal(1, delay - at_index(second_delay_branch));

    let app: Vec<u8> = code.iter().flat_map(|word| word.to_le_bytes()).collect();
    assert!(
        APP_CODE + app.len() as u32 <= RV_DATA,
        "the RISC-V application runs into its data"
    );

    let stage2 = stage2_riscv();

    let vector = (APP_ADDR - FLASH_BASE) as usize;
    let data = (RV_DATA - FLASH_BASE) as usize;
    let banner = b"litz: pico2\r\n\0";
    let mut image = vec![0u8; data + banner.len()];
    image[..stage2.len()].copy_from_slice(&stage2);
    // A stack word below the ROM's own handoff stack, so the handoff can be
    // seen to take the application's value rather than keep the ROM's.
    image[vector..vector + 4].copy_from_slice(&(SRAM_TOP - 0x100).to_le_bytes());
    image[vector + 4..vector + 8].copy_from_slice(&APP_CODE.to_le_bytes());
    image[vector + 8..vector + 8 + app.len()].copy_from_slice(&app);
    image[data..data + banner.len()].copy_from_slice(banner);
    image
}

/// The byte offset of the next instruction to be emitted.
fn at(code: &[u32]) -> i32 {
    (code.len() * 4) as i32
}

/// The byte offset of the instruction already emitted at `index`.
fn at_index(index: usize) -> i32 {
    (index * 4) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word(bytes: &[u8], at: usize) -> u32 {
        u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap())
    }

    #[test]
    fn stage_two_saves_lr_touches_the_qmi_block_and_returns() {
        let image = blink(15, 100);
        assert_eq!(u16::from_le_bytes([image[0], image[1]]), 0xb500); // push {lr}
        assert_eq!(u16::from_le_bytes([image[2], image[3]]), 0x4b01); // ldr r3, [pc, #4]
        assert_eq!(u16::from_le_bytes([image[4], image[5]]), 0xbd00); // pop {pc}
        assert_eq!(word(&image, 8), XIP_QMI_BASE);
    }

    #[test]
    fn the_application_has_its_own_vector_table() {
        let image = blink(15, 100);
        let at = (APP_ADDR - FLASH_BASE) as usize;
        assert_eq!(word(&image, at), SRAM_TOP);
        assert_eq!(word(&image, at + 4), APP_CODE | 1);
        // push {r4-r7, lr}
        assert_eq!(u16::from_le_bytes([image[at + 8], image[at + 9]]), 0xb5f0);
    }

    #[test]
    fn the_banner_is_in_the_image() {
        let image = blink(15, 100);
        let needle = b"litz: pico2\r\n";
        assert!(
            image.windows(needle.len()).any(|window| window == needle),
            "the banner string is not in the image"
        );
    }

    #[test]
    fn the_riscv_stage_two_touches_the_qmi_block_and_returns() {
        let image = blink_riscv(15, 100);
        assert_eq!(word(&image, 0), encoder::lui(5, XIP_QMI_BASE >> 12));
        assert_eq!(word(&image, 4), encoder::ret());
        // Past the two instructions the block is zero padding, as the ROM expects.
        assert_eq!(word(&image, 8), 0);
    }

    #[test]
    fn the_riscv_application_has_its_own_vector_table() {
        let image = blink_riscv(15, 100);
        let at = (APP_ADDR - FLASH_BASE) as usize;
        assert_eq!(word(&image, at), SRAM_TOP - 0x100);
        assert_eq!(word(&image, at + 4), APP_CODE);
        // li a0? No: the first instruction is `lui s0, ...` for IO_BANK0.
        assert_eq!(word(&image, at + 8) & 0x7f, 0x37);
    }

    #[test]
    fn the_riscv_banner_is_in_the_image() {
        let image = blink_riscv(15, 100);
        let needle = b"litz: pico2\r\n";
        assert!(
            image.windows(needle.len()).any(|window| window == needle),
            "the banner string is not in the image"
        );
        // The banner lives at the address the code loads, not anywhere else.
        let at = (RV_DATA - FLASH_BASE) as usize;
        assert_eq!(&image[at..at + needle.len()], needle);
    }

    #[test]
    fn the_riscv_image_stays_inside_the_flash_layout() {
        let image = blink_riscv(15, 100);
        assert!(image.len() > (RV_DATA - FLASH_BASE) as usize);
        // The application's code must end before the banner starts.
        assert!((APP_ADDR - FLASH_BASE) as usize >= STAGE2_LEN);
    }

    #[test]
    fn stage_two_stays_inside_the_copied_block() {
        let image = blink(15, 100);
        // Everything the ROM copies is the first 256 bytes; the application
        // must sit beyond them or the copy would clobber it.
        assert!((APP_ADDR - FLASH_BASE) as usize >= STAGE2_LEN);
        assert!(image.len() > STAGE2_LEN);
    }
}
