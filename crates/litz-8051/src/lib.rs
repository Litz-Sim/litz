//! A pure-Rust MCS-51 (8051) interpreter for Litz: an STC89C52RC backend.
//!
//! The crate contains a complete 8051 core, the STC89C52RC's special function
//! registers, its four quasi-bidirectional ports, Timer 0/1/2, the full-duplex
//! serial port, the six interrupt sources with the STC's four priority levels,
//! and an adapter that implements [`litz_board::Chip`](https://docs.rs/litz-board) so
//! the board runtime can drive it beside every other chip backend.
//!
//! # The part
//!
//! * **Core**: every opcode the MCS-51 defines, all five addressing modes,
//!   bit-addressable RAM at `0x20..=0x2F` and bit-addressable SFRs, the
//!   carry/auxiliary-carry/overflow flags, and the full `PSW` bank select.
//! * **Memory**: 8 KiB of code, 256 B of internal RAM (the upper 128 bytes are
//!   indirect-only, as on the part), 256 B of on-chip auxiliary RAM reachable
//!   through `MOVX` at `0x0000..=0x00FF` while `AUXR.EXTRAM` is clear, and
//!   64 KiB of zero-initialised XDATA.
//! * **SFRs**: `ACC`, `B`, `PSW`, `SP`, `DPL`/`DPH`, the STC dual data pointer
//!   (`DPL1`/`DPH1` and `DPS` in `AUXR1`), `P0`–`P4`, `TCON`, `TMOD`,
//!   `T2CON`/`T2MOD`/`TH2`/`TL2`/`RCAP2L`/`RCAP2H`, `SCON`/`SBUF`, `PCON`,
//!   `IE`, `IP`, `IPH`, `XICON`, `AUXR`, `WDT_CONTR`, and plain storage for
//!   the auxiliary registers.
//! * **Timers**: Timer 0/1 in modes 0/1/2 (and Timer 0 mode 3), with the
//!   classic 12-oscillator-clock machine cycle, overflow flags, external
//!   counter mode on `T0`/`T1`, and gate mode. Timer 2 supports auto-reload,
//!   capture, baud-generator, up/down (`T2MOD.DCEN`, direction from `T2EX`)
//!   and P1.0 clock-out (`T2MOD.T2OE`) modes with `TF2`/`EXF2`/`EXEN2`.
//! * **Watchdog**: `WDT_CONTR` at `0xE1` (with the STC12 `0xC1` accepted as
//!   an alias), SYSclk/12 clock, 8-bit prescaler feeding the 15-bit counter,
//!   idle-mode gating through `IDLE_WDT`, software clear, and a warm reset
//!   on overflow.
//! * **UART**: modes 0–3, `TI`/`RI`, mode 1/3 baud from Timer 1 (`SMOD`) or
//!   Timer 2, mode 2's fixed baud, `SM2` ninth-bit multiprocessor filtering
//!   with `RB8`/`TB8`, frame timing measured in simulated cycles, and a
//!   receive queue fed by [`Machine::write_console`] or [`Machine::push_rx`].
//! * **Interrupts**: eight vectors (`0x0003`…`0x003B`, including INT2/INT3);
//!   `IE`/`XICON` gating; four priority levels from `IPH`:IP (and
//!   `XICON.PX2/PX3`); the documented same-level polling order; hardware flag
//!   clearing where the part does it; and the priority latch restored by
//!   `RETI`.
//! * **INT0/INT1/INT2/INT3** in falling-edge and low-level modes, with
//!   INT2/INT3 on `P4.3`/`P4.2`.
//! * **Power management**: idle and power-down stopped by `PCON`, woken by an
//!   enabled interrupt or by activity on `INT0`/`INT1`/`T0`/`T1`/`RXD`
//!   (`INT2`/`INT3` included), as on the STC part.
//!
//! # Clock and cycles
//!
//! The STC89C52RC here runs at 11.0592 MHz with the classic 12T machine cycle:
//! one machine cycle is twelve oscillator clocks. [`Machine::cycles`] counts
//! oscillator clocks, which is also the unit [`litz_board::Chip::run`] budgets
//! in. [`Machine::step`] returns the machine cycles an instruction retired.
//!
//! # GPIO numbering
//!
//! Board GPIO numbers are `port * 8 + bit`, so `P0.0` is GPIO 0, `P1.0` is
//! GPIO 8, `P3.2` (`INT0`) is GPIO 26 and `P3.7` is GPIO 31. P4 continues the
//! scheme (`P4.0` is GPIO 32). [`Machine::set_input`] and
//! [`Machine::gpio_high`] use the same numbering, as does the board adapter.
//! P4 is only bonded on the 44-pin packages, so the PDIP-40 board does not
//! break out INT2/INT3; a host drives them through [`Machine::set_input`]. The
//! special pins are:
//!
//! | Pin | GPIO | Port bit |
//! |-----|------|----------|
//! | `RXD` | 24 | `P3.0` |
//! | `TXD` | 25 | `P3.1` |
//! | `INT0` | 26 | `P3.2` |
//! | `INT1` | 27 | `P3.3` |
//! | `T0` | 28 | `P3.4` |
//! | `T1` | 29 | `P3.5` |
//! | `WR` | 30 | `P3.6` |
//! | `RD` | 31 | `P3.7` |
//! | `T2` | 8 | `P1.0` |
//! | `T2EX` | 9 | `P1.1` |
//! | `INT3` | 34 | `P4.2` |
//! | `INT2` | 35 | `P4.3` |
//!
//! # Debug address map
//!
//! [`litz_board::Chip::debug_read_memory`] is addressed as:
//!
//! * `0x0000..0x1FFF` — code flash, the same addresses the program counter uses.
//! * `0x2000..0x20FF` — internal RAM.
//! * `0x2100..0x21FF` — on-chip auxiliary RAM.
//! * `0x1_0000..0x1_FFFF` — XDATA.
//!
//! [`litz_board::Chip::debug_register_file`] is a fixed 33-word mapping:
//! `ACC`, `B`, `DPL`, `DPH`, `SP`, `PSW`, `DPL1`, `DPH1`, `DPS` in slots 0–8;
//! the currently selected register bank's `R0..R7` in slots 9–16; zeros in
//! slots 17–31; and the program counter in slot 32.
#![forbid(unsafe_code)]

pub mod chip;
pub mod disasm;
pub mod hex;
pub mod machine;

pub use chip::{CPU_HZ, Stc89c52};
pub use disasm::disassemble;
pub use hex::{HexError, load_hex, looks_like_hex, parse_hex};
pub use machine::{
    AUX_RAM_SIZE, CODE_SIZE, DEBUG_IRAM_BASE, DEBUG_XDATA_BASE, DEBUG_XRAM_BASE, Fault, INT0_GPIO,
    INT1_GPIO, INT2_GPIO, INT3_GPIO, IRAM_SIZE, LoadError, Machine, NUM_GPIO,
    OSCILLATOR_CYCLES_PER_MACHINE, RXD_GPIO, Stop, T0_GPIO, T1_GPIO, T2_GPIO, T2EX_GPIO, VECTORS,
    XDATA_SIZE, auxr, ie, ip, parity, psw, scon, sfr, t2con, t2mod, tcon, wdt, xicon,
};
