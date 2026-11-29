//! A pure-Rust RP2350 for Litz.
//!
//! The RP2350 is a dual-core Raspberry Pi part: two processor sockets that
//! `OTP.ARCHSEL` fills with either Cortex-M33 cores or Hazard3 (RV32IMAC)
//! harts, at 150 MHz, with 520 KiB of SRAM, code on an external QSPI part
//! behind the XIP window, and a peripheral set that keeps the RP2040's PL011
//! UARTs, DW_apb SPI/I²C, PIO and SIO while adding a third PIO block, twelve
//! PWM slices, an eight channel ADC, HSTX, a TRNG, SHA-256 and the OTP array.
//!
//! [`cpu`] is the ARMv8-M interpreter: the 16-bit encodings ARMv6-M defined
//! plus the 32-bit Thumb-2 instructions a Cortex-M33 firmware emits, the
//! FPv5 single-precision FPU, `IT` predication and the exception model.
//! [`hazard3`] is the RISC-V interpreter: RV32IMAC with Zba/Zbb/Zbs, machine
//! mode with Zicsr, and the Xh3irq external-interrupt CSRs that dispatch the
//! same 52-input matrix the NVICs carry. [`bus`] is the datasheet's address
//! map, including the RISC-V CLINT in SIO space; [`machine`] runs whichever
//! pair [`machine::Architecture`] names against one clock, and [`chip`]
//! implements [`litz_board::Chip`] so a Pico 2 can sit on a diagram beside
//! any other part.
//!
//! The blocks the two RP parts share come from `litz-rp`, configured for this
//! chip's larger counts: twelve PWM slices, eight ADC channels, three PIO
//! blocks, sixteen DMA channels with four interrupt lines, two timers and two
//! NVICs with 52 inputs each. The clock tree and the new blocks live in
//! [`peripherals`].
#![forbid(unsafe_code)]

pub mod bus;
pub mod chip;
pub mod cpu;
pub mod hazard3;
pub mod machine;
pub mod peripherals;
pub mod thumb;

pub use chip::{CPU_HZ, Rp2350};
pub use cpu::{Bus, Core, Fault};
pub use machine::{Architecture, Machine, Stop};
