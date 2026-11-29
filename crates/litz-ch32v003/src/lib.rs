//! A CH32V003 for Litz.
//!
//! The crate is the WCH part end to end: the QingKe V2A RV32EC core, the PFIC,
//! the GPIO/EXTI/AFIO block, TIM1, TIM2, SysTick, USART1, I2C1, SPI1, ADC1,
//! RCC, PWR, the independent and window watchdogs, the flash controller and a
//! [`litz_board::Chip`] adapter that drives a board beside every other
//! backend.
//!
//! # Shape
//!
//! * [`cpu`] decodes and executes RV32E plus the compressed encodings.
//! * [`bus`] maps flash, SRAM, the peripheral blocks and the PFIC.
//! * [`machine`] owns the clock: instruction, peripheral tick, interrupt.
//! * [`chip`] attaches a board and implements [`litz_board::Chip`].
//! * [`disasm`] is the RV32EC disassembler behind the debug surface.
//!
//! # Pin numbering
//!
//! Board GPIO numbers are the 18 pads, `0..=7` = PC0..PC7, `8..=15` =
//! PD0..PD7, 16 = PA1, 17 = PA2. See [`chip::SIO_PINS`] and
//! [`chip::analog_channel`].
//!
//! # The model
//!
//! The core, traps and PFIC delivery, GPIO with pulls and alternate-function
//! release, EXTI on both edges, the timers with PWM, USART 8N1 with board and
//! console bytes, I²C and SPI masters bridged to the board, the 10-bit ADC,
//! SysTick, the clock tree's arithmetic, and both watchdogs' resets are
//! modelled.
//!
//! The vector table is WCH's: entry 0 is `j handle_reset`, the core exceptions
//! sit at 2, 3 and 12, and the peripheral sources run from 16 (WWDG) to 38
//! (TIM2). SysTick is core exception 12, not a PFIC line. Peripheral
//! transactions settle on the register access that ends them and the clock
//! gates in RCC are the enable bits firmware writes, so a driver polls the
//! same status it would on the part.
#![forbid(unsafe_code)]

pub mod bus;
pub mod chip;
pub mod cpu;
pub mod disasm;
pub mod machine;
pub mod peripherals;

pub use chip::{Ch32v003, SIO_PINS, analog_channel};
pub use cpu::{Core, Fault};
pub use machine::{CPU_HZ, Machine, Stop};
