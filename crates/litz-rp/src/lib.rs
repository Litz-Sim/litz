//! A pure-Rust RP2040 for Litz.
//!
//! The RP2040 is a dual-core ARM Cortex-M0+ at 125 MHz with 264 KiB of SRAM,
//! no internal flash (code lives on a QSPI part behind the XIP cache) and a
//! peripheral set built around the SIO block, the 64-bit microsecond timer,
//! the IO mux and the PIO state machines.
//!
//! The crate is one chip backend beside `litz-avr`, `litz-8051`,
//! `litz-ch32v003`, the `esp32sim` adapters and the wasm components, and it
//! implements [`litz_board::Chip`] the same way, so a Pico can sit on a
//! diagram next to an ESP32 or an ATmega328P without the board runtime knowing
//! which is which.
//!
//! # What runs
//!
//! [`cpu`] is an ARMv6-M interpreter with the exception model: NVIC lines,
//! `SysTick`, stacked frames, `EXC_RETURN`, MSP/PSP banking. [`machine`] owns
//! the clock — one instruction, its cycles, then every peripheral ticked by
//! that amount, with a pending interrupt delivered between instructions and
//! never inside one.
//!
//! Boot follows the silicon: the ROM copies the first 256 bytes of flash into
//! SRAM, calls that copy with `LR` pointing back at itself, and reads the
//! application's vector table from the flash immediately after it once stage 2
//! returns. [`Machine::boot`] performs the same handoff, so a stock `boot2`
//! image and an image built here both run unchanged, and a program compiled by
//! `arm-none-eabi-gcc -mcpu=cortex-m0plus` runs as compiled.
//!
//! The blocks behind [`peripherals`] are SIO (GPIO, the inter-core FIFOs,
//! spinlocks and the hardware divider), IO_BANK0/PADS, the 64-bit timer with
//! four alarms, TICKS, the watchdog, RESETS, CLOCKS, PWM, ADC, DMA, the two
//! PL011 UARTs, SPI0/1, I2C0/1, the XIP controller and the QSPI SSI sequence
//! `boot2` uses, the USB device controller and its CDC console, plus the
//! system control space (`NVIC`, `SysTick`, `SCB`).
//!
//! PIO0 and PIO1 each run four state machines with their own clock dividers,
//! program memory, shift registers, delays, side-set, autopush/autopull and
//! the full nine-instruction set, and their pins drive and sample the pads
//! through IO_BANK0's function selects. SIO's interpolators compute the lane
//! result from both accumulators with the shift, mask, sign, cross-input and
//! blend controls, and the inter-core FIFOs carry words in both directions.
//!
//! Core 1 is a second [`cpu::Core`] with its own NVIC, `SysTick` and `VTOR`:
//! the word core 0 writes to SIO's FIFO releases it through the bootrom's
//! launch block, and from then on both cores step against one clock, the
//! machine advancing by the longer of their instructions.
//!
//! # Timing
//!
//! Every block advances on the core's clock at the granularity its hardware
//! uses. PIO runs one instruction per system clock after its divider, honours
//! the delay field, stalls a blocking `PULL` or `PUSH`, and lets a side-set
//! win over an `OUT` or `SET` that touches the same pin in the same cycle.
//! The ADC's successive approximation takes 96 ADC clocks, and `CS.READY`
//! reads low until the result lands. A UART transmitter and receiver each
//! spend the bit periods of the frame `LCR_H` selects — start, five to eight
//! data bits, optional parity and one or two stops — at the baud
//! `IBRD`/`FBRD` name, and the parity and framing checks raise `PE`/`FE` when
//! the line carries a bad frame. The glitchless mux in CLOCKS keeps
//! `SELECTED` on the old source for `SETTLE_CYCLES` after a write. SPI shifts a
//! frame at `CPSDVSR × (1 + SCR)` with `BSY` high for its duration and a
//! second queued word leaving on the next frame. An I²C phase occupies the SCL
//! periods its `HCNT`/`LCNT` divide out, with `ACTIVITY` high from the first
//! data command to the stop bit. SIO's divider reports `READY` for the eight
//! cycles the silicon's restore-and-complement divider takes, and the RP2040
//! has no square-root peripheral to model.
//!
//! None of these traps. The named [`cpu::Fault`]s are reserved for undefined
//! or unimplemented instructions, a bus access with no target, and a halt.
#![forbid(unsafe_code)]

pub mod bus;
pub mod chip;
pub mod cpu;
pub mod machine;
pub mod peripherals;
pub mod thumb;

pub use chip::{CPU_HZ, Rp2040, SIO_PINS};
pub use cpu::{Bus, Core, Fault};
pub use machine::{Machine, Stop};
