//! An STC89C52RC: the 8051 core, its memories, SFRs, timers, serial port and
//! interrupt controller.
//!
//! Program addresses are code addresses everywhere in this module. A fault
//! reports the code address of the opcode or the bit that could not be
//! accessed, never a silent NOP.

use std::collections::VecDeque;
use std::fmt;

use litz_core::{Drive, Level};

use crate::hex::{self, HexError};

/// The STC89C52RC's oscillator frequency on the classic 11.0592 MHz crystal.
pub const CPU_HZ: u64 = 11_059_200;
/// Oscillator clocks in one classic 12T machine cycle.
pub const OSCILLATOR_CYCLES_PER_MACHINE: u64 = 12;
/// Code flash size in bytes.
pub const CODE_SIZE: usize = 8192;
/// Internal RAM size in bytes, including the indirect-only upper half.
pub const IRAM_SIZE: usize = 256;
/// The STC89C52RC's on-chip auxiliary (expanded) RAM, reached by `MOVX`.
pub const AUX_RAM_SIZE: usize = 256;
/// External data memory size in bytes.
pub const XDATA_SIZE: usize = 65536;
/// Debug address where internal RAM starts, for [`crate::Stc89c52`]'s
/// `debug_read_memory`.
pub const DEBUG_IRAM_BASE: u32 = 0x2000;
/// Debug address where the auxiliary RAM starts. It sits just past the
/// 256-byte internal RAM window (`0x2000..=0x20FF`).
pub const DEBUG_XRAM_BASE: u32 = 0x2100;
/// Debug address where XDATA starts.
pub const DEBUG_XDATA_BASE: u32 = 0x1_0000;

/// The number of modelled port pins: P0–P3 (32) plus P4.0–P4.7 (8). P4 exists
/// only on the 44-pin packages; the PDIP-40 board does not break it out, but
/// the core still has the register and its alternate functions.
pub const NUM_GPIO: usize = 40;

/// `INT0` is `P3.2`.
pub const INT0_GPIO: u8 = 26;
/// `INT1` is `P3.3`.
pub const INT1_GPIO: u8 = 27;
/// `T0` is `P3.4`.
pub const T0_GPIO: u8 = 28;
/// `T1` is `P3.5`.
pub const T1_GPIO: u8 = 29;
/// `RXD` is `P3.0`.
pub const RXD_GPIO: u8 = 24;
/// `T2` is `P1.0`.
pub const T2_GPIO: u8 = 8;
/// `T2EX` is `P1.1`.
pub const T2EX_GPIO: u8 = 9;
/// `INT2` is `P4.3` (GPIO 35). Not on the PDIP-40 header; a host drives it
/// through [`Machine::set_input`].
pub const INT2_GPIO: u8 = 35;
/// `INT3` is `P4.2` (GPIO 34). Not on the PDIP-40 header; a host drives it
/// through [`Machine::set_input`].
pub const INT3_GPIO: u8 = 34;

/// The special function registers this part implements.
pub mod sfr {
    pub const P0: u8 = 0x80;
    pub const SP: u8 = 0x81;
    pub const DPL: u8 = 0x82;
    pub const DPH: u8 = 0x83;
    pub const DPL1: u8 = 0x84;
    pub const DPH1: u8 = 0x85;
    pub const PCON: u8 = 0x87;
    pub const TCON: u8 = 0x88;
    pub const TMOD: u8 = 0x89;
    pub const TL0: u8 = 0x8A;
    pub const TL1: u8 = 0x8B;
    pub const TH0: u8 = 0x8C;
    pub const TH1: u8 = 0x8D;
    pub const AUXR: u8 = 0x8E;
    pub const P1: u8 = 0x90;
    pub const SCON: u8 = 0x98;
    pub const SBUF: u8 = 0x99;
    pub const P2: u8 = 0xA0;
    pub const AUXR1: u8 = 0xA2;
    pub const IE: u8 = 0xA8;
    pub const P3: u8 = 0xB0;
    pub const IPH: u8 = 0xB7;
    pub const IP: u8 = 0xB8;
    pub const XICON: u8 = 0xC0;
    pub const T2CON: u8 = 0xC8;
    pub const T2MOD: u8 = 0xC9;
    pub const RCAP2L: u8 = 0xCA;
    pub const RCAP2H: u8 = 0xCB;
    pub const TL2: u8 = 0xCC;
    pub const TH2: u8 = 0xCD;
    pub const PSW: u8 = 0xD0;
    pub const ACC: u8 = 0xE0;
    /// The STC89C52RC places the watchdog control register at `E1H`.
    /// `0xC1` is the STC12 family's address and is accepted as an alias.
    pub const WDT_CONTR: u8 = 0xE1;
    pub const P4: u8 = 0xE8;
    pub const B: u8 = 0xF0;
    /// The brief for this backend named `0xC1`; the STC89C52RC datasheet uses
    /// `E1H`. Both addresses decode to the same register.
    pub const WDT_CONTR_STC12: u8 = 0xC1;
}

/// `PSW` bit masks.
pub mod psw {
    pub const CY: u8 = 0x80;
    pub const AC: u8 = 0x40;
    pub const F0: u8 = 0x20;
    pub const RS1: u8 = 0x10;
    pub const RS0: u8 = 0x08;
    pub const OV: u8 = 0x04;
    pub const F1: u8 = 0x02;
    pub const P: u8 = 0x01;
}

/// `TCON` bit masks.
pub mod tcon {
    pub const IT0: u8 = 0x01;
    pub const IE0: u8 = 0x02;
    pub const IT1: u8 = 0x04;
    pub const IE1: u8 = 0x08;
    pub const TR0: u8 = 0x10;
    pub const TF0: u8 = 0x20;
    pub const TR1: u8 = 0x40;
    pub const TF1: u8 = 0x80;
}

/// `T2CON` bit masks.
pub mod t2con {
    pub const TF2: u8 = 0x80;
    pub const EXF2: u8 = 0x40;
    pub const RCLK: u8 = 0x20;
    pub const TCLK: u8 = 0x10;
    pub const EXEN2: u8 = 0x08;
    pub const TR2: u8 = 0x04;
    pub const CT2: u8 = 0x02;
    pub const CPRL2: u8 = 0x01;
}

/// `SCON` bit masks.
pub mod scon {
    pub const SM0: u8 = 0x80;
    pub const SM1: u8 = 0x40;
    pub const SM2: u8 = 0x20;
    pub const REN: u8 = 0x10;
    pub const TB8: u8 = 0x08;
    pub const RB8: u8 = 0x04;
    pub const TI: u8 = 0x02;
    pub const RI: u8 = 0x01;
}

/// `IE` bit masks.
pub mod ie {
    pub const EX0: u8 = 0x01;
    pub const ET0: u8 = 0x02;
    pub const EX1: u8 = 0x04;
    pub const ET1: u8 = 0x08;
    pub const ES: u8 = 0x10;
    pub const ET2: u8 = 0x20;
    pub const EA: u8 = 0x80;
}

/// `IP` bit masks.
pub mod ip {
    pub const PX0: u8 = 0x01;
    pub const PT0: u8 = 0x02;
    pub const PX1: u8 = 0x04;
    pub const PT1: u8 = 0x08;
    pub const PS: u8 = 0x10;
    pub const PT2: u8 = 0x20;
}

/// `XICON` bit masks: the STC extended external interrupts INT2 and INT3.
pub mod xicon {
    pub const PX3: u8 = 0x80;
    pub const EX3: u8 = 0x40;
    pub const IE3: u8 = 0x20;
    pub const IT3: u8 = 0x10;
    pub const PX2: u8 = 0x08;
    pub const EX2: u8 = 0x04;
    pub const IE2: u8 = 0x02;
    pub const IT2: u8 = 0x01;
}

/// `T2MOD` bit masks.
pub mod t2mod {
    pub const T2OE: u8 = 0x02;
    pub const DCEN: u8 = 0x01;
}

/// `AUXR` bit masks.
pub mod auxr {
    pub const EXTRAM: u8 = 0x02;
    pub const ALEOFF: u8 = 0x01;
}

/// `WDT_CONTR` bit masks.
pub mod wdt {
    /// Set after a watchdog overflow reset; cleared only by software.
    pub const WDT_RESET: u8 = 0x80;
    pub const EN_WDT: u8 = 0x20;
    pub const CLR_WDT: u8 = 0x10;
    pub const IDLE_WDT: u8 = 0x08;
    pub const PS: u8 = 0x07;
}

/// Interrupt vectors, in polling order: INT0, T0, INT1, T1, UART, T2, INT2,
/// INT3.
pub const VECTORS: [u16; 8] = [
    0x0003, 0x000B, 0x0013, 0x001B, 0x0023, 0x002B, 0x0033, 0x003B,
];

/// Whether an SFR at `addr` is bit addressable on this part.
pub fn is_bit_addressable_sfr(addr: u8) -> bool {
    matches!(
        addr,
        0x80 | 0x88
            | 0x90
            | 0x98
            | 0xA0
            | 0xA8
            | 0xB0
            | 0xB8
            | 0xC0
            | 0xC8
            | 0xD0
            | 0xE0
            | 0xE8
            | 0xF0
    )
}

/// A trap raised by the core instead of a panic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// The program counter left the 8 KiB code array.
    CodeOutOfBounds { addr: u32 },
    /// An XDATA access left the 64 KiB space. `MOVX` cannot produce this, but
    /// a host poke can.
    XdataOutOfBounds { addr: u32 },
    /// A bit operand named an address that is not a bit of RAM or a
    /// bit-addressable SFR.
    InvalidBit { bit: u8 },
    /// An opcode the MCS-51 does not define (`0xA5` on this part).
    UnknownOpcode { addr: u32, opcode: u8 },
}

impl fmt::Display for Fault {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Fault::CodeOutOfBounds { addr } => {
                write!(f, "code fetch outside 8 KiB at {addr:#06x}")
            }
            Fault::XdataOutOfBounds { addr } => {
                write!(f, "XDATA access outside 64 KiB at {addr:#06x}")
            }
            Fault::InvalidBit { bit } => write!(f, "bit address {bit:#04x} is not addressable"),
            Fault::UnknownOpcode { addr, opcode } => {
                write!(f, "unknown opcode {opcode:#04x} at {addr:#06x}")
            }
        }
    }
}

impl std::error::Error for Fault {}

/// Why [`Machine::run`] came back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// The oscillator-cycle budget was spent.
    Budget,
    /// The core is in idle or power-down mode and no enabled interrupt can
    /// wake it.
    Idle,
    /// The core trapped; the detail is in [`Machine::fault`].
    Trap,
}

/// An image could not be loaded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// The Intel HEX text was malformed.
    Hex(HexError),
    /// A raw binary ran past the end of code flash.
    BinaryOutOfRange { offset: u64, length: usize },
    /// A HEX record addressed outside the 8 KiB code array.
    NotInFlash,
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            LoadError::Hex(error) => write!(f, "{error}"),
            LoadError::BinaryOutOfRange { offset, length } => write!(
                f,
                "binary of {length} bytes at {offset:#x} does not fit in {CODE_SIZE} bytes of code"
            ),
            LoadError::NotInFlash => write!(f, "the image does not fit in the 8 KiB code array"),
        }
    }
}

impl std::error::Error for LoadError {}

impl From<HexError> for LoadError {
    fn from(error: HexError) -> Self {
        LoadError::Hex(error)
    }
}

/// One port write edge, with the drive strength the port presents.
#[derive(Clone, Copy, Debug, PartialEq)]
struct PortEdge {
    gpio: u8,
    high: bool,
    drive: Drive,
}

/// A pending interrupt source selected by [`Machine::pending_interrupt`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pending {
    /// 0 INT0, 1 T0, 2 INT1, 3 T1, 4 serial, 5 T2.
    source: u8,
    vector: u16,
    /// Priority level from `IPH`:IP, 0 (lowest) to 3 (highest).
    level: u8,
}

/// One STC89C52RC.
pub struct Machine {
    code: [u8; CODE_SIZE],
    iram: [u8; IRAM_SIZE],
    /// On-chip auxiliary RAM, `MOVX`-addressed when `AUXR.EXTRAM` is clear.
    aux: [u8; AUX_RAM_SIZE],
    xdata: Vec<u8>,
    /// The SFR file, indexed by `addr - 0x80`.
    sfr: [u8; 128],
    pc: u16,
    /// Oscillator clocks retired since reset.
    oscillator: u64,
    fault: Option<Fault>,
    /// What an external driver holds on each port pin (P0–P3 then P4). `true`
    /// is high, the released/weak-pull-up state.
    external: [bool; NUM_GPIO],
    outputs: Vec<PortEdge>,
    console: Vec<u8>,
    /// Queued received bytes, each with its ninth (multiprocessor) bit.
    rx_queue: VecDeque<(u8, bool)>,
    rx_buffer: u8,
    /// The ninth bit of the frame currently being received.
    rx_ninth: bool,
    tx_busy: bool,
    tx_byte: u8,
    tx_accumulator: u64,
    tx_period: u64,
    tx_bits: u8,
    tx_bit_index: u8,
    tx_queue: VecDeque<u8>,
    rx_busy: bool,
    rx_byte: u8,
    rx_accumulator: u64,
    rx_period: u64,
    rx_bits: u8,
    rx_bit_index: u8,
    /// Oscillator clocks accumulated by the watchdog since its last clear.
    wdt_clocks: u64,
    /// Current level driven on P1.0 by Timer 2's clock-out.
    clock_out_level: bool,
    /// A dedicated wake pin changed while the core was stopped.
    wake_pending: bool,
    /// Priority level (0–3) of each active ISR, youngest last.
    isr_levels: [u8; 8],
    isr_depth: usize,
    breakpoints: Vec<u16>,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

impl Machine {
    /// A machine at reset with erased (0xFF) code and zeroed RAM.
    pub fn new() -> Self {
        let mut machine = Self {
            code: [0xFF; CODE_SIZE],
            iram: [0; IRAM_SIZE],
            aux: [0; AUX_RAM_SIZE],
            xdata: vec![0; XDATA_SIZE],
            sfr: [0; 128],
            pc: 0,
            oscillator: 0,
            fault: None,
            external: [true; NUM_GPIO],
            outputs: Vec::new(),
            console: Vec::new(),
            rx_queue: VecDeque::new(),
            rx_buffer: 0,
            rx_ninth: false,
            tx_busy: false,
            tx_byte: 0,
            tx_accumulator: 0,
            tx_period: 12,
            tx_bits: 8,
            tx_bit_index: 0,
            tx_queue: VecDeque::new(),
            rx_busy: false,
            rx_byte: 0,
            rx_accumulator: 0,
            rx_period: 12,
            rx_bits: 8,
            rx_bit_index: 0,
            wdt_clocks: 0,
            clock_out_level: false,
            wake_pending: false,
            isr_levels: [0; 8],
            isr_depth: 0,
            breakpoints: Vec::new(),
        };
        machine.reset_registers();
        machine
    }

    /// Reset registers and peripherals. Code flash survives.
    pub fn reset(&mut self) {
        self.iram = [0; IRAM_SIZE];
        self.aux = [0; AUX_RAM_SIZE];
        self.xdata.fill(0);
        self.sfr = [0; 128];
        self.pc = 0;
        self.oscillator = 0;
        self.fault = None;
        self.external = [true; NUM_GPIO];
        self.outputs.clear();
        self.console.clear();
        self.rx_queue.clear();
        self.rx_buffer = 0;
        self.rx_ninth = false;
        self.tx_busy = false;
        self.tx_accumulator = 0;
        self.tx_bit_index = 0;
        self.tx_queue.clear();
        self.rx_busy = false;
        self.rx_accumulator = 0;
        self.rx_bit_index = 0;
        self.wdt_clocks = 0;
        self.clock_out_level = false;
        self.wake_pending = false;
        self.isr_depth = 0;
        self.reset_registers();
    }

    /// Point the core at the reset vector and put the peripherals back to
    /// their reset state. Code and breakpoints survive.
    pub fn boot(&mut self) {
        self.reset();
    }

    fn reset_registers(&mut self) {
        // Quasi-bidirectional ports come out of reset with every latch high.
        for port in 0..4u8 {
            self.sfr[usize::from(port) * 0x10] = 0xFF;
        }
        self.sfr[usize::from(sfr::P4 - 0x80)] = 0xFF;
        self.sfr[usize::from(sfr::SP - 0x80)] = 0x07;
        self.sfr[usize::from(sfr::PCON - 0x80)] = 0;
    }

    // -- memory and loads --------------------------------------------------

    pub fn code(&self) -> &[u8; CODE_SIZE] {
        &self.code
    }

    pub fn code_mut(&mut self) -> &mut [u8; CODE_SIZE] {
        &mut self.code
    }

    pub fn iram(&self) -> &[u8; IRAM_SIZE] {
        &self.iram
    }

    pub fn xdata(&self) -> &[u8] {
        &self.xdata
    }

    /// Load Intel HEX text into code flash.
    pub fn load_hex(&mut self, text: &str) -> Result<(), LoadError> {
        let image = hex::parse_hex(text)?;
        if image.len() > CODE_SIZE {
            return Err(LoadError::NotInFlash);
        }
        self.code[..image.len()].copy_from_slice(&image);
        Ok(())
    }

    /// Load a raw binary at a byte offset into code flash.
    pub fn load_bin(&mut self, bytes: &[u8], offset: u64) -> Result<(), LoadError> {
        let start = usize::try_from(offset).unwrap_or(usize::MAX);
        let end = start.checked_add(bytes.len());
        match end {
            Some(end) if end <= CODE_SIZE => {
                self.code[start..end].copy_from_slice(bytes);
                Ok(())
            }
            _ => Err(LoadError::BinaryOutOfRange {
                offset,
                length: bytes.len(),
            }),
        }
    }

    /// Load either format: Intel HEX is detected from its first non-blank
    /// byte, a raw binary is placed at `offset`.
    pub fn load_image(&mut self, bytes: &[u8], offset: u64) -> Result<(), LoadError> {
        if hex::looks_like_hex(bytes) {
            let text = core::str::from_utf8(bytes)
                .map_err(|_| LoadError::Hex(HexError::NotHex { line: 1 }))?;
            self.load_hex(text)
        } else {
            self.load_bin(bytes, offset)
        }
    }

    // -- registers and clocks ---------------------------------------------

    pub fn pc(&self) -> u16 {
        self.pc
    }

    pub fn set_pc(&mut self, pc: u16) {
        self.pc = pc;
    }

    /// Oscillator clocks since reset.
    pub fn cycles(&self) -> u64 {
        self.oscillator
    }

    /// Machine cycles since reset.
    pub fn machine_cycles(&self) -> u64 {
        self.oscillator / OSCILLATOR_CYCLES_PER_MACHINE
    }

    pub fn fault(&self) -> Option<Fault> {
        self.fault
    }

    pub fn acc(&self) -> u8 {
        self.sfr[usize::from(sfr::ACC - 0x80)]
    }

    pub fn set_acc(&mut self, value: u8) {
        self.sfr[usize::from(sfr::ACC - 0x80)] = value;
    }

    pub fn b(&self) -> u8 {
        self.sfr[usize::from(sfr::B - 0x80)]
    }

    pub fn set_b(&mut self, value: u8) {
        self.sfr[usize::from(sfr::B - 0x80)] = value;
    }

    pub fn sp(&self) -> u8 {
        self.sfr[usize::from(sfr::SP - 0x80)]
    }

    pub fn set_sp(&mut self, value: u8) {
        self.sfr[usize::from(sfr::SP - 0x80)] = value;
    }

    /// `PSW` with the parity bit computed from `ACC`.
    pub fn psw(&self) -> u8 {
        (self.sfr[usize::from(sfr::PSW - 0x80)] & !psw::P) | parity(self.acc())
    }

    pub fn set_psw(&mut self, value: u8) {
        self.sfr[usize::from(sfr::PSW - 0x80)] = value & !psw::P;
    }

    pub fn carry(&self) -> bool {
        self.sfr[usize::from(sfr::PSW - 0x80)] & psw::CY != 0
    }

    pub fn auxiliary_carry(&self) -> bool {
        self.sfr[usize::from(sfr::PSW - 0x80)] & psw::AC != 0
    }

    pub fn overflow(&self) -> bool {
        self.sfr[usize::from(sfr::PSW - 0x80)] & psw::OV != 0
    }

    /// The selected register bank, 0–3.
    pub fn bank(&self) -> u8 {
        (self.sfr[usize::from(sfr::PSW - 0x80)] >> 3) & 0x03
    }

    /// `Rn` in the selected bank.
    pub fn register(&self, n: u8) -> u8 {
        self.iram[usize::from(self.bank() * 8 + (n & 7))]
    }

    pub fn set_register(&mut self, n: u8, value: u8) {
        self.iram[usize::from(self.bank() * 8 + (n & 7))] = value;
    }

    /// The active data pointer, selected by `DPS` in `AUXR1`.
    pub fn dptr(&self) -> u16 {
        if self.sfr[usize::from(sfr::AUXR1 - 0x80)] & 0x01 != 0 {
            (u16::from(self.sfr[usize::from(sfr::DPH1 - 0x80)]) << 8)
                | u16::from(self.sfr[usize::from(sfr::DPL1 - 0x80)])
        } else {
            (u16::from(self.sfr[usize::from(sfr::DPH - 0x80)]) << 8)
                | u16::from(self.sfr[usize::from(sfr::DPL - 0x80)])
        }
    }

    pub fn set_dptr(&mut self, value: u16) {
        if self.sfr[usize::from(sfr::AUXR1 - 0x80)] & 0x01 != 0 {
            self.sfr[usize::from(sfr::DPH1 - 0x80)] = (value >> 8) as u8;
            self.sfr[usize::from(sfr::DPL1 - 0x80)] = value as u8;
        } else {
            self.sfr[usize::from(sfr::DPH - 0x80)] = (value >> 8) as u8;
            self.sfr[usize::from(sfr::DPL - 0x80)] = value as u8;
        }
    }

    /// `DPS` (the dual-data-pointer selector, `AUXR1` bit 0).
    pub fn dps(&self) -> u8 {
        self.sfr[usize::from(sfr::AUXR1 - 0x80)] & 0x01
    }

    // -- direct and indirect memory ---------------------------------------

    /// Read a direct data address. `rmw` selects the port latch instead of the
    /// pin, which is what the 8051's read-modify-write instructions do.
    pub fn read_direct(&self, addr: u8, rmw: bool) -> u8 {
        if addr < 0x80 {
            return self.iram[usize::from(addr)];
        }
        match addr {
            sfr::P0 | sfr::P1 | sfr::P2 | sfr::P3 => {
                if rmw {
                    return self.sfr[usize::from(addr - 0x80)];
                }
                self.read_port_pins((addr - sfr::P0) / 0x10)
            }
            sfr::P4 => {
                if rmw {
                    return self.sfr[usize::from(sfr::P4 - 0x80)];
                }
                self.read_port_pins(4)
            }
            sfr::SBUF => self.rx_buffer,
            sfr::PSW => self.psw(),
            sfr::WDT_CONTR | sfr::WDT_CONTR_STC12 => self.sfr[usize::from(sfr::WDT_CONTR - 0x80)],
            _ => self.sfr[usize::from(addr - 0x80)],
        }
    }

    /// Write a direct data address, with the side effects of the ports,
    /// `SBUF`, `PSW` and `AUXR1`.
    pub fn write_direct(&mut self, addr: u8, value: u8) {
        if addr < 0x80 {
            self.iram[usize::from(addr)] = value;
            return;
        }
        match addr {
            sfr::P0 | sfr::P1 | sfr::P2 | sfr::P3 => {
                let port = (addr - sfr::P0) / 0x10;
                self.write_port(port, value);
            }
            sfr::P4 => self.write_port(4, value),
            sfr::SBUF => self.start_transmit(value),
            sfr::PSW => self.sfr[usize::from(addr - 0x80)] = value & !psw::P,
            // Bit 0 is DPS and bit 2 the user flag GF2; the rest are reserved.
            sfr::AUXR1 => self.sfr[usize::from(addr - 0x80)] = value & 0x05,
            sfr::TCON => {
                self.sfr[usize::from(addr - 0x80)] = value;
                self.refresh_level_interrupts();
            }
            sfr::XICON => {
                self.sfr[usize::from(sfr::XICON - 0x80)] = value;
                self.refresh_level_interrupts();
            }
            sfr::WDT_CONTR | sfr::WDT_CONTR_STC12 => self.write_watchdog(value),
            _ => self.sfr[usize::from(addr - 0x80)] = value,
        }
    }

    /// Read an SFR as a program would (`PSW` carries parity, ports read pins).
    pub fn read_sfr(&self, addr: u8) -> u8 {
        self.read_direct(addr, false)
    }

    /// Write an SFR as a program would.
    pub fn write_sfr(&mut self, addr: u8, value: u8) {
        self.write_direct(addr, value);
    }

    pub fn read_iram(&self, addr: u8) -> u8 {
        self.iram[usize::from(addr)]
    }

    pub fn write_iram(&mut self, addr: u8, value: u8) {
        self.iram[usize::from(addr)] = value;
    }

    pub fn read_xdata(&self, addr: u16) -> u8 {
        self.xdata[usize::from(addr)]
    }

    pub fn write_xdata(&mut self, addr: u16, value: u8) {
        self.xdata[usize::from(addr)] = value;
    }

    /// The on-chip auxiliary (extended) RAM, 256 bytes on the STC89C52RC.
    pub fn aux(&self) -> &[u8; AUX_RAM_SIZE] {
        &self.aux
    }

    /// Whether `MOVX` currently addresses the on-chip auxiliary RAM rather
    /// than external memory. `AUXR.EXTRAM` (bit 1) clear selects the internal
    /// 256-byte array; setting it hands the whole XDATA bus to the outside.
    fn aux_enabled(&self) -> bool {
        self.sfr[usize::from(sfr::AUXR - 0x80)] & auxr::EXTRAM == 0
    }

    /// The target of a `MOVX` access: on-chip auxiliary RAM for an address
    /// below `0x100` while `EXTRAM` is clear, otherwise external XDATA. The
    /// STC89C52RC's auxiliary RAM occupies XDATA `0x0000..=0x00FF`; both
    /// `@DPTR` and `@Ri` forms resolve the same way.
    fn movx_read(&self, addr: u16) -> u8 {
        if self.aux_enabled() && usize::from(addr) < AUX_RAM_SIZE {
            self.aux[usize::from(addr)]
        } else {
            self.xdata[usize::from(addr)]
        }
    }

    fn movx_write(&mut self, addr: u16, value: u8) {
        if self.aux_enabled() && usize::from(addr) < AUX_RAM_SIZE {
            self.aux[usize::from(addr)] = value;
        } else {
            self.xdata[usize::from(addr)] = value;
        }
    }

    // -- ports -------------------------------------------------------------

    /// The SFR-file index of a port latch. P0–P3 are contiguous at
    /// `0x80 + port*0x10`; P4 sits at `0xE8`.
    fn port_latch_index(port: u8) -> usize {
        if port == 4 {
            usize::from(sfr::P4 - 0x80)
        } else {
            usize::from(port) * 0x10
        }
    }

    /// The pins of `port` as the core reads them: each latched bit ANDed with
    /// the external level on that pin.
    fn read_port_pins(&self, port: u8) -> u8 {
        let latch = self.sfr[Self::port_latch_index(port)];
        let base = port * 8;
        let mut out = 0u8;
        for bit in 0..8 {
            let mask = 1u8 << bit;
            if latch & mask != 0 && self.external[usize::from(base + bit)] {
                out |= mask;
            }
        }
        out
    }

    fn write_port(&mut self, port: u8, value: u8) {
        let index = Self::port_latch_index(port);
        let old = self.sfr[index];
        if old == value {
            return;
        }
        self.sfr[index] = value;
        for bit in 0..8 {
            let mask = 1u8 << bit;
            if (old ^ value) & mask != 0 {
                let high = value & mask != 0;
                let drive = if high {
                    if port == 0 {
                        // P0 has no internal pull-up.
                        Drive::HIGH_Z
                    } else {
                        Drive::weak(Level::High)
                    }
                } else {
                    Drive::strong(Level::Low)
                };
                self.outputs.push(PortEdge {
                    gpio: port * 8 + bit,
                    high,
                    drive,
                });
            }
        }
        // P3 carries INT0/INT1 and P4 carries INT2/INT3; a write can change a
        // level-triggered request.
        if port == 3 || port == 4 {
            self.refresh_level_interrupts();
        }
    }

    /// Whether `gpio` is one of the pins that can wake the core from idle or
    /// power-down (INT0, INT1, T0, T1, RXD, and the P4 interrupts).
    fn is_wake_source(gpio: u8) -> bool {
        matches!(
            gpio,
            INT0_GPIO | INT1_GPIO | T0_GPIO | T1_GPIO | RXD_GPIO | INT2_GPIO | INT3_GPIO
        )
    }

    /// Set the level an external driver holds on `gpio`.
    pub fn set_input(&mut self, gpio: u8, high: bool) {
        if usize::from(gpio) >= NUM_GPIO {
            return;
        }
        let old_pin = self.gpio_high(gpio);
        self.external[usize::from(gpio)] = high;
        let new_pin = self.gpio_high(gpio);
        // On the STC89C52RC any activity on a dedicated pin wakes the core
        // from idle or power-down, whether or not its interrupt is enabled.
        // The pin only moves when the latch lets the external level through.
        if old_pin != new_pin
            && (self.idle_flag() || self.power_down_flag())
            && Self::is_wake_source(gpio)
        {
            self.wake_pending = true;
        }
        if old_pin && !new_pin {
            self.on_falling_edge(gpio);
        }
        self.refresh_level_interrupts();
    }

    /// The level the chip sees on `gpio`: the latch ANDed with the external
    /// level, which is what a quasi-bidirectional pin reads back.
    pub fn gpio_high(&self, gpio: u8) -> bool {
        if usize::from(gpio) >= NUM_GPIO {
            return false;
        }
        let port = gpio / 8;
        let bit = gpio % 8;
        let latch = self.sfr[Self::port_latch_index(port)];
        latch & (1u8 << bit) != 0 && self.external[usize::from(gpio)]
    }

    /// The external level on `gpio`, ignoring the latch.
    pub fn external_high(&self, gpio: u8) -> bool {
        usize::from(gpio) < NUM_GPIO && self.external[usize::from(gpio)]
    }

    /// Every port pin's current drive, for seeding a board.
    pub fn port_drives(&self) -> Vec<(u8, Drive)> {
        let mut drives = Vec::with_capacity(NUM_GPIO);
        for port in 0..5u8 {
            let latch = self.sfr[Self::port_latch_index(port)];
            for bit in 0..8 {
                let high = latch & (1u8 << bit) != 0;
                let drive = if high {
                    if port == 0 {
                        Drive::HIGH_Z
                    } else {
                        Drive::weak(Level::High)
                    }
                } else {
                    Drive::strong(Level::Low)
                };
                drives.push((port * 8 + bit, drive));
            }
        }
        drives
    }

    /// Output edges since the last call, as `(gpio, high)`.
    pub fn take_outputs(&mut self) -> Vec<(u8, bool)> {
        std::mem::take(&mut self.outputs)
            .into_iter()
            .map(|edge| (edge.gpio, edge.high))
            .collect()
    }

    /// Output edges since the last call, with their drive strength.
    pub fn take_output_drives(&mut self) -> Vec<(u8, Drive)> {
        std::mem::take(&mut self.outputs)
            .into_iter()
            .map(|edge| (edge.gpio, edge.drive))
            .collect()
    }

    /// Discard any queued port edges.
    pub fn clear_outputs(&mut self) {
        self.outputs.clear();
    }

    // -- console and serial ------------------------------------------------

    /// Queue bytes for the serial receiver with the ninth (multiprocessor)
    /// bit clear. They are only accepted while `REN` is set. This is the path
    /// the console and `litz_board::Chip::write_console` take; a caller that
    /// needs the ninth bit set uses [`Machine::push_rx`].
    pub fn write_console(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.push_rx(*byte, false);
        }
    }

    /// Queue one received byte together with its ninth bit. In modes 2 and 3
    /// the ninth bit becomes `RB8` and drives the `SM2` multiprocessor filter;
    /// in mode 1 it is ignored and the stop bit fills `RB8`.
    pub fn push_rx(&mut self, byte: u8, ninth: bool) {
        if self.rx_queue.len() < 4096 {
            self.rx_queue.push_back((byte, ninth));
        }
    }

    /// Bytes the firmware has transmitted, drained.
    pub fn take_console(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.console)
    }

    /// The last byte the serial receiver wrote to `SBUF`.
    pub fn sbuf(&self) -> u8 {
        self.rx_buffer
    }

    fn start_transmit(&mut self, byte: u8) {
        if self.tx_busy {
            if self.tx_queue.len() < 1024 {
                self.tx_queue.push_back(byte);
            }
            return;
        }
        self.tx_busy = true;
        self.tx_byte = byte;
        self.tx_accumulator = 0;
        self.tx_period = self.uart_period(true);
        self.tx_bits = self.uart_frame_bits();
        self.tx_bit_index = 0;
    }

    fn finish_transmit(&mut self) {
        self.tx_busy = false;
        self.console.push(self.tx_byte);
        let index = usize::from(sfr::SCON - 0x80);
        self.sfr[index] |= scon::TI;
        if let Some(next) = self.tx_queue.pop_front() {
            self.start_transmit(next);
        }
    }

    fn uart_mode(&self) -> u8 {
        (self.sfr[usize::from(sfr::SCON - 0x80)] >> 6) & 0x03
    }

    fn uart_frame_bits(&self) -> u8 {
        match self.uart_mode() {
            0 => 8,
            1 => 10,
            _ => 11,
        }
    }

    fn uart_period(&self, transmit: bool) -> u64 {
        let smod = self.sfr[usize::from(sfr::PCON - 0x80)] & 0x80 != 0;
        match self.uart_mode() {
            0 => 12,
            2 => {
                if smod {
                    32
                } else {
                    64
                }
            }
            _ => {
                let t2 = self.sfr[usize::from(sfr::T2CON - 0x80)];
                let use_timer2 = if transmit {
                    t2 & t2con::TCLK != 0
                } else {
                    t2 & t2con::RCLK != 0
                };
                if use_timer2 {
                    let reload = (u16::from(self.sfr[usize::from(sfr::RCAP2H - 0x80)]) << 8)
                        | u16::from(self.sfr[usize::from(sfr::RCAP2L - 0x80)]);
                    32 * (65536 - u64::from(reload))
                } else {
                    let th1 = u64::from(self.sfr[usize::from(sfr::TH1 - 0x80)]);
                    let base = 384 * (256 - th1.min(255));
                    if smod { base / 2 } else { base }
                }
            }
        }
        .max(1)
    }

    fn tick_serial(&mut self) {
        if self.tx_busy {
            self.tx_accumulator += OSCILLATOR_CYCLES_PER_MACHINE;
            while self.tx_busy && self.tx_accumulator >= self.tx_period {
                self.tx_accumulator -= self.tx_period;
                self.tx_bit_index += 1;
                if self.tx_bit_index >= self.tx_bits {
                    self.finish_transmit();
                }
            }
        }

        let scon = self.sfr[usize::from(sfr::SCON - 0x80)];
        if !self.rx_busy
            && scon & scon::REN != 0
            && scon & scon::RI == 0
            && !self.rx_queue.is_empty()
        {
            let (byte, ninth) = self.rx_queue.pop_front().unwrap_or((0, false));
            self.rx_busy = true;
            self.rx_byte = byte;
            self.rx_ninth = ninth;
            self.rx_accumulator = 0;
            self.rx_period = self.uart_period(false);
            self.rx_bits = self.uart_frame_bits();
            self.rx_bit_index = 0;
        }

        if self.rx_busy {
            self.rx_accumulator += OSCILLATOR_CYCLES_PER_MACHINE;
            while self.rx_busy && self.rx_accumulator >= self.rx_period {
                self.rx_accumulator -= self.rx_period;
                self.rx_bit_index += 1;
                if self.rx_bit_index >= self.rx_bits {
                    self.finish_receive();
                }
            }
        }
    }

    fn finish_receive(&mut self) {
        self.rx_busy = false;
        self.rx_buffer = self.rx_byte;
        let index = usize::from(sfr::SCON - 0x80);
        let mode = self.uart_mode();
        let sm2 = self.sfr[index] & scon::SM2 != 0;
        // Mode 0 shifts eight bits and does not use RB8 or SM2. Mode 1 puts
        // the stop bit (always a valid 1 here) in RB8. Modes 2 and 3 put the
        // received ninth data bit in RB8, which is what SM2 filters on: with
        // SM2 set, a frame whose ninth bit is zero is not an address and
        // raises no interrupt.
        let rb8 = match mode {
            0 => self.sfr[index] & scon::RB8 != 0,
            1 => true,
            _ => self.rx_ninth,
        };
        if rb8 {
            self.sfr[index] |= scon::RB8;
        } else {
            self.sfr[index] &= !scon::RB8;
        }
        let filtered = mode >= 2 && sm2 && !rb8;
        if !filtered {
            self.sfr[index] |= scon::RI;
        }
    }

    // -- interrupts --------------------------------------------------------

    fn tcon_byte(&self) -> u8 {
        self.sfr[usize::from(sfr::TCON - 0x80)]
    }

    fn t2con_byte(&self) -> u8 {
        self.sfr[usize::from(sfr::T2CON - 0x80)]
    }

    fn scn_byte(&self) -> u8 {
        self.sfr[usize::from(sfr::SCON - 0x80)]
    }

    fn idle_flag(&self) -> bool {
        self.sfr[usize::from(sfr::PCON - 0x80)] & 0x01 != 0
    }

    fn power_down_flag(&self) -> bool {
        self.sfr[usize::from(sfr::PCON - 0x80)] & 0x02 != 0
    }

    fn interrupts_enabled(&self) -> bool {
        self.sfr[usize::from(sfr::IE - 0x80)] & ie::EA != 0
    }

    /// Whether the core is stopped and cannot be woken.
    ///
    /// On the STC89C52RC a stopped core (idle or power-down) can always be
    /// woken by activity on INT0/INT1/T0/T1/RXD, or on INT2/INT3, regardless
    /// of whether those interrupts are enabled. Since a host may drive one of
    /// those pins at any time, a stopped core is never permanently idle, so
    /// this reports `false`. (An enabled interrupt still wakes it too.)
    pub fn is_idle(&self) -> bool {
        false
    }

    fn pending_interrupt(&self) -> Option<Pending> {
        let enabled = self.sfr[usize::from(sfr::IE - 0x80)];
        if enabled & ie::EA == 0 {
            return None;
        }
        let ip = self.sfr[usize::from(sfr::IP - 0x80)];
        let iph = self.sfr[usize::from(sfr::IPH - 0x80)];
        let xicon = self.sfr[usize::from(sfr::XICON - 0x80)];
        let tcon = self.tcon_byte();
        let t2 = self.t2con_byte();
        let t2mod = self.sfr[usize::from(sfr::T2MOD - 0x80)];
        let scon = self.scn_byte();
        // Timer 2's EXF2 does not request an interrupt in up/down mode.
        let t2_flag = t2 & t2con::TF2 != 0 || (t2mod & t2mod::DCEN == 0 && t2 & t2con::EXF2 != 0);
        let flags = [
            tcon & tcon::IE0 != 0,
            tcon & tcon::TF0 != 0,
            tcon & tcon::IE1 != 0,
            tcon & tcon::TF1 != 0,
            scon & (scon::RI | scon::TI) != 0,
            t2_flag,
            xicon & xicon::IE2 != 0,
            xicon & xicon::IE3 != 0,
        ];
        let enables = [
            enabled & ie::EX0 != 0,
            enabled & ie::ET0 != 0,
            enabled & ie::EX1 != 0,
            enabled & ie::ET1 != 0,
            enabled & ie::ES != 0,
            enabled & ie::ET2 != 0,
            xicon & xicon::EX2 != 0,
            xicon & xicon::EX3 != 0,
        ];

        // Each source has a four-level priority, `IPH` as the high bit and
        // `IP` (or, for INT2/INT3, `XICON.PX2/PX3`) as the low bit. The
        // highest level is offered first; within one level the polling order
        // above decides, so a later source only replaces an earlier one when
        // it is strictly higher.
        let mut best: Option<(u8, usize)> = None;
        for (index, (&flag, &enable)) in flags.iter().zip(enables.iter()).enumerate() {
            if !flag || !enable {
                continue;
            }
            let low = match index {
                6 => u8::from(xicon & xicon::PX2 != 0),
                7 => u8::from(xicon & xicon::PX3 != 0),
                _ => (ip >> index) & 1,
            };
            let level = ((iph >> index) & 1) << 1 | low;
            if best.is_none_or(|(best_level, _)| level > best_level) {
                best = Some((level, index));
            }
        }
        let (level, source) = best?;
        // An ISR is never preempted by a request of the same or a lower level.
        if self.isr_depth > 0 && level <= self.isr_levels[self.isr_depth - 1] {
            return None;
        }
        Some(Pending {
            source: source as u8,
            vector: VECTORS[source],
            level,
        })
    }

    fn service_interrupt(&mut self, pending: Pending) -> u8 {
        self.push_pc();
        self.pc = pending.vector;
        if self.isr_depth < self.isr_levels.len() {
            self.isr_levels[self.isr_depth] = pending.level;
            self.isr_depth += 1;
        }
        self.clear_interrupt_flag(pending.source);
        2
    }

    fn clear_interrupt_flag(&mut self, source: u8) {
        let index = usize::from(sfr::TCON - 0x80);
        let xindex = usize::from(sfr::XICON - 0x80);
        match source {
            0 => {
                if self.tcon_byte() & tcon::IT0 != 0 {
                    self.sfr[index] &= !tcon::IE0;
                }
            }
            1 => self.sfr[index] &= !tcon::TF0,
            2 => {
                if self.tcon_byte() & tcon::IT1 != 0 {
                    self.sfr[index] &= !tcon::IE1;
                }
            }
            3 => self.sfr[index] &= !tcon::TF1,
            // Serial and Timer 2 flags are cleared by software.
            6 => {
                if self.sfr[xindex] & xicon::IT2 != 0 {
                    self.sfr[xindex] &= !xicon::IE2;
                }
            }
            7 => {
                if self.sfr[xindex] & xicon::IT3 != 0 {
                    self.sfr[xindex] &= !xicon::IE3;
                }
            }
            _ => {}
        }
    }

    /// Make level-triggered external interrupt flags follow their pins.
    fn refresh_level_interrupts(&mut self) {
        let index = usize::from(sfr::TCON - 0x80);
        let mut tcon = self.sfr[index];
        if tcon & tcon::IT0 == 0 {
            if self.gpio_high(INT0_GPIO) {
                tcon &= !tcon::IE0;
            } else {
                tcon |= tcon::IE0;
            }
        }
        if tcon & tcon::IT1 == 0 {
            if self.gpio_high(INT1_GPIO) {
                tcon &= !tcon::IE1;
            } else {
                tcon |= tcon::IE1;
            }
        }
        self.sfr[index] = tcon;

        let xindex = usize::from(sfr::XICON - 0x80);
        let mut xicon = self.sfr[xindex];
        if xicon & xicon::IT2 == 0 {
            if self.gpio_high(INT2_GPIO) {
                xicon &= !xicon::IE2;
            } else {
                xicon |= xicon::IE2;
            }
        }
        if xicon & xicon::IT3 == 0 {
            if self.gpio_high(INT3_GPIO) {
                xicon &= !xicon::IE3;
            } else {
                xicon |= xicon::IE3;
            }
        }
        self.sfr[xindex] = xicon;
    }

    fn on_falling_edge(&mut self, gpio: u8) {
        match gpio {
            INT0_GPIO => {
                let index = usize::from(sfr::TCON - 0x80);
                if self.sfr[index] & tcon::IT0 != 0 {
                    self.sfr[index] |= tcon::IE0;
                }
            }
            INT1_GPIO => {
                let index = usize::from(sfr::TCON - 0x80);
                if self.sfr[index] & tcon::IT1 != 0 {
                    self.sfr[index] |= tcon::IE1;
                }
            }
            INT2_GPIO => {
                let index = usize::from(sfr::XICON - 0x80);
                if self.sfr[index] & xicon::IT2 != 0 {
                    self.sfr[index] |= xicon::IE2;
                }
            }
            INT3_GPIO => {
                let index = usize::from(sfr::XICON - 0x80);
                if self.sfr[index] & xicon::IT3 != 0 {
                    self.sfr[index] |= xicon::IE3;
                }
            }
            T0_GPIO => {
                let tmod = self.sfr[usize::from(sfr::TMOD - 0x80)];
                if tmod & 0x04 != 0 && self.timer0_clocked() {
                    self.bump_timer0(tmod & 0x03);
                }
            }
            T1_GPIO => {
                let tmod = self.sfr[usize::from(sfr::TMOD - 0x80)];
                let mode1 = (tmod >> 4) & 0x03;
                if tmod & 0x40 != 0 && mode1 != 3 && self.timer1_clocked() {
                    self.bump_timer1(mode1, tmod & 0x03 != 3);
                }
            }
            T2_GPIO => {
                let t2 = self.t2con_byte();
                if t2 & t2con::CT2 != 0 && t2 & t2con::TR2 != 0 {
                    self.bump_timer2();
                }
            }
            T2EX_GPIO => self.t2ex_event(),
            _ => {}
        }
    }

    // -- timers ------------------------------------------------------------

    fn timer0_clocked(&self) -> bool {
        let tmod = self.sfr[usize::from(sfr::TMOD - 0x80)];
        let tr0 = self.tcon_byte() & tcon::TR0 != 0;
        let gate = tmod & 0x08 != 0;
        tr0 && (!gate || self.gpio_high(INT0_GPIO))
    }

    fn timer1_clocked(&self) -> bool {
        let tmod = self.sfr[usize::from(sfr::TMOD - 0x80)];
        let tr1 = self.tcon_byte() & tcon::TR1 != 0;
        let gate = tmod & 0x80 != 0;
        tr1 && (!gate || self.gpio_high(INT1_GPIO))
    }

    fn set_tf0(&mut self) {
        self.sfr[usize::from(sfr::TCON - 0x80)] |= tcon::TF0;
    }

    fn set_tf1(&mut self) {
        self.sfr[usize::from(sfr::TCON - 0x80)] |= tcon::TF1;
    }

    fn set_tf2(&mut self) {
        self.sfr[usize::from(sfr::T2CON - 0x80)] |= t2con::TF2;
    }

    fn bump_timer0(&mut self, mode: u8) {
        match mode {
            0 => {
                let value = (u16::from(self.sfr[usize::from(sfr::TH0 - 0x80)]) << 5)
                    | u16::from(self.sfr[usize::from(sfr::TL0 - 0x80)] & 0x1F);
                let next = (value + 1) & 0x1FFF;
                if value == 0x1FFF {
                    self.set_tf0();
                }
                self.sfr[usize::from(sfr::TH0 - 0x80)] = (next >> 5) as u8;
                self.sfr[usize::from(sfr::TL0 - 0x80)] = (next & 0x1F) as u8;
            }
            1 => {
                let value = (u16::from(self.sfr[usize::from(sfr::TH0 - 0x80)]) << 8)
                    | u16::from(self.sfr[usize::from(sfr::TL0 - 0x80)]);
                let next = value.wrapping_add(1);
                if next == 0 {
                    self.set_tf0();
                }
                self.sfr[usize::from(sfr::TH0 - 0x80)] = (next >> 8) as u8;
                self.sfr[usize::from(sfr::TL0 - 0x80)] = next as u8;
            }
            2 => {
                let next = self.sfr[usize::from(sfr::TL0 - 0x80)].wrapping_add(1);
                self.sfr[usize::from(sfr::TL0 - 0x80)] = next;
                if next == 0 {
                    self.sfr[usize::from(sfr::TL0 - 0x80)] = self.sfr[usize::from(sfr::TH0 - 0x80)];
                    self.set_tf0();
                }
            }
            _ => {
                let next = self.sfr[usize::from(sfr::TL0 - 0x80)].wrapping_add(1);
                self.sfr[usize::from(sfr::TL0 - 0x80)] = next;
                if next == 0 {
                    self.set_tf0();
                }
            }
        }
    }

    fn bump_th0(&mut self) {
        let next = self.sfr[usize::from(sfr::TH0 - 0x80)].wrapping_add(1);
        self.sfr[usize::from(sfr::TH0 - 0x80)] = next;
        if next == 0 {
            self.set_tf1();
        }
    }

    fn bump_timer1(&mut self, mode: u8, set_flag: bool) {
        match mode {
            0 => {
                let value = (u16::from(self.sfr[usize::from(sfr::TH1 - 0x80)]) << 5)
                    | u16::from(self.sfr[usize::from(sfr::TL1 - 0x80)] & 0x1F);
                let next = (value + 1) & 0x1FFF;
                if value == 0x1FFF && set_flag {
                    self.set_tf1();
                }
                self.sfr[usize::from(sfr::TH1 - 0x80)] = (next >> 5) as u8;
                self.sfr[usize::from(sfr::TL1 - 0x80)] = (next & 0x1F) as u8;
            }
            1 => {
                let value = (u16::from(self.sfr[usize::from(sfr::TH1 - 0x80)]) << 8)
                    | u16::from(self.sfr[usize::from(sfr::TL1 - 0x80)]);
                let next = value.wrapping_add(1);
                if next == 0 && set_flag {
                    self.set_tf1();
                }
                self.sfr[usize::from(sfr::TH1 - 0x80)] = (next >> 8) as u8;
                self.sfr[usize::from(sfr::TL1 - 0x80)] = next as u8;
            }
            2 => {
                let next = self.sfr[usize::from(sfr::TL1 - 0x80)].wrapping_add(1);
                self.sfr[usize::from(sfr::TL1 - 0x80)] = next;
                if next == 0 {
                    self.sfr[usize::from(sfr::TL1 - 0x80)] = self.sfr[usize::from(sfr::TH1 - 0x80)];
                    if set_flag {
                        self.set_tf1();
                    }
                }
            }
            _ => {}
        }
    }

    fn timer2_value(&self) -> u16 {
        (u16::from(self.sfr[usize::from(sfr::TH2 - 0x80)]) << 8)
            | u16::from(self.sfr[usize::from(sfr::TL2 - 0x80)])
    }

    fn set_timer2(&mut self, value: u16) {
        self.sfr[usize::from(sfr::TH2 - 0x80)] = (value >> 8) as u8;
        self.sfr[usize::from(sfr::TL2 - 0x80)] = value as u8;
    }

    fn rcap2_value(&self) -> u16 {
        (u16::from(self.sfr[usize::from(sfr::RCAP2H - 0x80)]) << 8)
            | u16::from(self.sfr[usize::from(sfr::RCAP2L - 0x80)])
    }

    fn set_rcap2(&mut self, value: u16) {
        self.sfr[usize::from(sfr::RCAP2H - 0x80)] = (value >> 8) as u8;
        self.sfr[usize::from(sfr::RCAP2L - 0x80)] = value as u8;
    }

    /// Count Timer 2 by one step. `T2MOD.DCEN` selects the direction from the
    /// `T2EX` pin: high counts up, low counts down (the standard 8052 rule;
    /// the STC datasheet says the same).
    fn bump_timer2(&mut self) {
        let t2mod = self.sfr[usize::from(sfr::T2MOD - 0x80)];
        let up = t2mod & t2mod::DCEN == 0 || self.gpio_high(T2EX_GPIO);
        self.advance_timer2(up);
    }

    fn advance_timer2(&mut self, up: bool) {
        let t2 = self.t2con_byte();
        let t2mod = self.sfr[usize::from(sfr::T2MOD - 0x80)];
        let baud_generator = t2 & (t2con::RCLK | t2con::TCLK) != 0;
        let capture = t2 & t2con::CPRL2 != 0;
        let auto_reload = !baud_generator && !capture;
        let clock_out = t2mod & t2mod::T2OE != 0 && t2 & t2con::CT2 == 0;
        let dcen = t2mod & t2mod::DCEN != 0;
        let value = self.timer2_value();

        // Up/down auto-reload mode (DCEN = 1). T2EX picks the direction.
        if auto_reload && dcen {
            if up {
                let next = value.wrapping_add(1);
                if next == 0 {
                    self.set_tf2();
                    // In up/down mode EXF2 toggles on each overflow/underflow
                    // as a 17th bit; it does not request an interrupt.
                    self.sfr[usize::from(sfr::T2CON - 0x80)] ^= t2con::EXF2;
                    self.set_timer2(self.rcap2_value());
                } else {
                    self.set_timer2(next);
                }
            } else {
                // Count down. The underflow happens when the counter becomes
                // equal to RCAP2, at which point 0xFFFF is reloaded.
                let next = value.wrapping_sub(1);
                if next == self.rcap2_value() {
                    self.set_tf2();
                    self.sfr[usize::from(sfr::T2CON - 0x80)] ^= t2con::EXF2;
                    self.set_timer2(0xFFFF);
                } else {
                    self.set_timer2(next);
                }
            }
            return;
        }

        let next = value.wrapping_add(1);
        if next != 0 {
            self.set_timer2(next);
            return;
        }

        // Overflow at 0xFFFF.
        if clock_out {
            // Clock-out reloads and toggles P1.0 on every overflow. TF2 is
            // never set in this mode; the serial clock (if RCLK/TCLK are also
            // set) still sees the same overflow.
            self.set_timer2(self.rcap2_value());
            self.toggle_clock_out();
            return;
        }
        // In baud-generator mode the overflow clocks the serial port and does
        // not raise TF2.
        if !baud_generator {
            self.set_tf2();
        }
        if baud_generator || auto_reload {
            self.set_timer2(self.rcap2_value());
        } else {
            self.set_timer2(0);
        }
    }

    fn toggle_clock_out(&mut self) {
        self.clock_out_level = !self.clock_out_level;
        let high = self.clock_out_level;
        let drive = if high {
            Drive::weak(Level::High)
        } else {
            Drive::strong(Level::Low)
        };
        self.outputs.push(PortEdge {
            gpio: T2_GPIO,
            high,
            drive,
        });
    }

    fn t2ex_event(&mut self) {
        let t2 = self.t2con_byte();
        let t2mod = self.sfr[usize::from(sfr::T2MOD - 0x80)];
        let auto_reload = t2 & (t2con::RCLK | t2con::TCLK) == 0 && t2 & t2con::CPRL2 == 0;
        // In up/down mode T2EX is the direction input, so an edge is not a
        // capture or reload trigger.
        if t2mod & t2mod::DCEN != 0 && auto_reload {
            return;
        }
        if t2 & t2con::EXEN2 == 0 {
            return;
        }
        let baud_generator = t2 & (t2con::RCLK | t2con::TCLK) != 0;
        // In baud-generator mode a T2EX edge only raises EXF2; capture and
        // auto-reload are the other two modes. The edge is usable as an extra
        // external interrupt without disturbing the timer.
        if !baud_generator {
            if t2 & t2con::CPRL2 != 0 {
                let value = self.timer2_value();
                self.set_rcap2(value);
            } else {
                let value = self.rcap2_value();
                self.set_timer2(value);
            }
        }
        self.sfr[usize::from(sfr::T2CON - 0x80)] |= t2con::EXF2;
    }

    fn tick_timers(&mut self) {
        let tmod = self.sfr[usize::from(sfr::TMOD - 0x80)];
        let mode0 = tmod & 0x03;
        let mode1 = (tmod >> 4) & 0x03;

        if tmod & 0x04 == 0 && self.timer0_clocked() {
            self.bump_timer0(mode0);
        }
        if mode0 == 3 {
            // TH0 is an 8-bit timer under TR1 in Timer 0 mode 3.
            if self.tcon_byte() & tcon::TR1 != 0 {
                self.bump_th0();
            }
        }
        if mode1 != 3 && tmod & 0x40 == 0 && self.timer1_clocked() {
            self.bump_timer1(mode1, mode0 != 3);
        }

        let t2 = self.t2con_byte();
        if t2 & t2con::TR2 != 0 && t2 & t2con::CT2 == 0 {
            let t2mod = self.sfr[usize::from(sfr::T2MOD - 0x80)];
            if t2mod & t2mod::T2OE != 0 {
                // Clock-out mode clocks the counter from SYSclk/2, so it
                // advances six times per 12-clock machine cycle. Each
                // overflow toggles P1.0 and raises no flag.
                for _ in 0..(OSCILLATOR_CYCLES_PER_MACHINE / 2) {
                    self.advance_timer2(true);
                }
            } else {
                self.bump_timer2();
            }
        }
    }

    fn advance_machine_cycles(&mut self, cycles: u8) {
        for _ in 0..cycles {
            self.oscillator = self.oscillator.wrapping_add(OSCILLATOR_CYCLES_PER_MACHINE);
            self.tick_timers();
            self.tick_serial();
            self.tick_watchdog();
        }
    }

    // -- watchdog ----------------------------------------------------------

    fn tick_watchdog(&mut self) {
        let index = usize::from(sfr::WDT_CONTR - 0x80);
        let control = self.sfr[index];
        if control & wdt::EN_WDT == 0 {
            return;
        }
        // The watchdog runs from SYSclk/12. Power-down stops the clock
        // entirely; idle stops it unless IDLE_WDT is set.
        if self.power_down_flag() || (self.idle_flag() && control & wdt::IDLE_WDT == 0) {
            return;
        }
        self.wdt_clocks = self.wdt_clocks.wrapping_add(OSCILLATOR_CYCLES_PER_MACHINE);
        let prescale = 2u64 << (control & wdt::PS);
        let period = OSCILLATOR_CYCLES_PER_MACHINE * prescale * 32768;
        if self.wdt_clocks >= period {
            self.wdt_overflow_reset();
        }
    }

    fn write_watchdog(&mut self, value: u8) {
        let index = usize::from(sfr::WDT_CONTR - 0x80);
        // CLR_WDT is self-clearing. The overflow flag (bit 7) survives unless
        // software writes it as 0; writing 1 cannot invent an overflow.
        let flag = self.sfr[index] & value & wdt::WDT_RESET;
        self.sfr[index] = (value & !(wdt::CLR_WDT | wdt::WDT_RESET)) | flag;
        if value & wdt::CLR_WDT != 0 || value & wdt::EN_WDT == 0 {
            self.wdt_clocks = 0;
        }
    }

    /// A watchdog overflow is a hot reset: registers and the program counter
    /// return to their reset values and WDT_CONTR.7 is set, while the data
    /// RAMs keep their contents (the STC89C52RC's WDT reset is a warm start).
    fn wdt_overflow_reset(&mut self) {
        let oscillator = self.oscillator;
        let console = std::mem::take(&mut self.console);
        self.sfr = [0; 128];
        self.pc = 0;
        self.fault = None;
        self.rx_queue.clear();
        self.rx_buffer = 0;
        self.rx_ninth = false;
        self.rx_busy = false;
        self.rx_byte = 0;
        self.rx_accumulator = 0;
        self.rx_bit_index = 0;
        self.rx_bits = 8;
        self.tx_busy = false;
        self.tx_byte = 0;
        self.tx_accumulator = 0;
        self.tx_bit_index = 0;
        self.tx_bits = 8;
        self.tx_queue.clear();
        self.isr_levels = [0; 8];
        self.isr_depth = 0;
        self.reset_registers();
        // The port latches came back high; tell the board about the change
        // while leaving the external drive levels (the host's pins) alone.
        for port in 0..5u8 {
            for bit in 0..8 {
                let drive = if port == 0 {
                    Drive::HIGH_Z
                } else {
                    Drive::weak(Level::High)
                };
                self.outputs.push(PortEdge {
                    gpio: port * 8 + bit,
                    high: true,
                    drive,
                });
            }
        }
        self.oscillator = oscillator;
        self.console = console;
        self.wdt_clocks = 0;
        self.clock_out_level = false;
        self.wake_pending = false;
        self.sfr[usize::from(sfr::WDT_CONTR - 0x80)] = wdt::WDT_RESET;
    }

    // -- stepping ----------------------------------------------------------

    /// Execute one instruction, or service a pending interrupt first. Returns
    /// the machine cycles retired.
    pub fn step(&mut self) -> Result<u8, Fault> {
        if let Some(fault) = self.fault {
            return Err(fault);
        }

        let stopped = self.idle_flag() || self.power_down_flag();
        if stopped {
            let power_down = self.power_down_flag();
            // Pin activity wakes the core on its own, even with interrupts
            // disabled: STC89C52RC samples INT0/INT1/T0/T1/RXD (and
            // INT2/INT3) while stopped. Execution then resumes at the
            // instruction after the one that stopped it.
            if self.wake_pending {
                let index = usize::from(sfr::PCON - 0x80);
                self.sfr[index] &= !0x03;
                self.wake_pending = false;
                if power_down {
                    // The oscillator restarts; spend one machine cycle
                    // before the next instruction retires.
                    self.oscillator = self.oscillator.wrapping_add(OSCILLATOR_CYCLES_PER_MACHINE);
                } else {
                    self.advance_machine_cycles(1);
                }
                return Ok(1);
            }
            if let Some(pending) = self.pending_interrupt() {
                // Idle is left by any enabled interrupt. Power-down keeps
                // only INT0/INT1 able to wake the core (the external
                // interrupt pins whose sampling survives the stopped clock).
                let can_wake = !power_down || pending.source == 0 || pending.source == 2;
                if can_wake {
                    let index = usize::from(sfr::PCON - 0x80);
                    self.sfr[index] &= !0x03;
                    self.wake_pending = false;
                    let cycles = self.service_interrupt(pending);
                    self.advance_machine_cycles(cycles);
                    return Ok(cycles);
                }
            }
            if power_down {
                // The oscillator is off; timers, serial and watchdog are
                // frozen. Only host-visible time moves.
                self.oscillator = self.oscillator.wrapping_add(OSCILLATOR_CYCLES_PER_MACHINE);
            } else {
                self.advance_machine_cycles(1);
            }
            return Ok(1);
        }

        if self.interrupts_enabled()
            && let Some(pending) = self.pending_interrupt()
        {
            let cycles = self.service_interrupt(pending);
            self.advance_machine_cycles(cycles);
            return Ok(cycles);
        }

        match self.execute() {
            Ok(cycles) => {
                self.advance_machine_cycles(cycles);
                Ok(cycles)
            }
            Err(fault) => {
                self.fault = Some(fault);
                Err(fault)
            }
        }
    }

    /// Run for at most `budget` oscillator clocks.
    pub fn run(&mut self, budget: u64) -> Stop {
        let start = self.oscillator;
        loop {
            if self.fault.is_some() {
                return Stop::Trap;
            }
            if self.is_idle() {
                return Stop::Idle;
            }
            if self.oscillator.wrapping_sub(start) >= budget {
                return Stop::Budget;
            }
            if self.step().is_err() {
                return Stop::Trap;
            }
        }
    }

    // -- stack -------------------------------------------------------------

    fn push(&mut self, value: u8) {
        let sp = self.sp().wrapping_add(1);
        self.set_sp(sp);
        self.iram[usize::from(sp)] = value;
    }

    fn pop(&mut self) -> u8 {
        let sp = self.sp();
        let value = self.iram[usize::from(sp)];
        self.set_sp(sp.wrapping_sub(1));
        value
    }

    fn push_pc(&mut self) {
        self.push(self.pc as u8);
        self.push((self.pc >> 8) as u8);
    }

    fn pop_pc(&mut self) {
        let high = self.pop();
        let low = self.pop();
        self.pc = (u16::from(high) << 8) | u16::from(low);
    }

    // -- fetch -------------------------------------------------------------

    fn fetch8(&mut self) -> Result<u8, Fault> {
        let addr = usize::from(self.pc);
        if addr >= CODE_SIZE {
            return Err(Fault::CodeOutOfBounds {
                addr: u32::from(self.pc),
            });
        }
        let byte = self.code[addr];
        self.pc = self.pc.wrapping_add(1);
        Ok(byte)
    }

    fn fetch16(&mut self) -> Result<u16, Fault> {
        let high = self.fetch8()?;
        let low = self.fetch8()?;
        Ok((u16::from(high) << 8) | u16::from(low))
    }

    fn relative(&mut self) -> Result<i8, Fault> {
        Ok(self.fetch8()? as i8)
    }

    fn jump_relative(&mut self, offset: i8) {
        self.pc = self.pc.wrapping_add(offset as i16 as u16);
    }

    // -- operand helpers ---------------------------------------------------

    fn read_indirect(&self, n: u8) -> u8 {
        self.iram[usize::from(self.register(n))]
    }

    fn write_indirect(&mut self, n: u8, value: u8) {
        let addr = self.register(n);
        self.iram[usize::from(addr)] = value;
    }

    fn read_bit(&self, bit: u8, rmw: bool) -> Result<bool, Fault> {
        if bit < 0x80 {
            let addr = 0x20 + (bit >> 3);
            let mask = 1u8 << (bit & 7);
            Ok(self.iram[usize::from(addr)] & mask != 0)
        } else {
            let addr = bit & 0xF8;
            if !is_bit_addressable_sfr(addr) {
                return Err(Fault::InvalidBit { bit });
            }
            let mask = 1u8 << (bit & 7);
            Ok(self.read_direct(addr, rmw) & mask != 0)
        }
    }

    fn write_bit(&mut self, bit: u8, on: bool) -> Result<(), Fault> {
        if bit < 0x80 {
            let addr = 0x20 + (bit >> 3);
            let mask = 1u8 << (bit & 7);
            if on {
                self.iram[usize::from(addr)] |= mask;
            } else {
                self.iram[usize::from(addr)] &= !mask;
            }
            Ok(())
        } else {
            let addr = bit & 0xF8;
            if !is_bit_addressable_sfr(addr) {
                return Err(Fault::InvalidBit { bit });
            }
            let mask = 1u8 << (bit & 7);
            let old = self.read_direct(addr, true);
            let value = if on { old | mask } else { old & !mask };
            self.write_direct(addr, value);
            Ok(())
        }
    }

    fn set_flag(&mut self, mask: u8, on: bool) {
        let index = usize::from(sfr::PSW - 0x80);
        if on {
            self.sfr[index] |= mask;
        } else {
            self.sfr[index] &= !mask;
        }
    }

    fn set_carry(&mut self, on: bool) {
        self.set_flag(psw::CY, on);
    }

    // -- ALU ---------------------------------------------------------------

    fn add_a(&mut self, value: u8, with_carry: bool) {
        let a = self.acc();
        let carry_in = u8::from(with_carry && self.carry());
        let sum = u16::from(a) + u16::from(value) + u16::from(carry_in);
        let result = sum as u8;
        let carry = sum > 0xFF;
        let auxiliary =
            (u16::from(a & 0x0F) + u16::from(value & 0x0F) + u16::from(carry_in)) > 0x0F;
        let overflow = ((a ^ result) & (value ^ result) & 0x80) != 0;
        self.set_acc(result);
        self.set_carry(carry);
        self.set_flag(psw::AC, auxiliary);
        self.set_flag(psw::OV, overflow);
    }

    /// `SUBB` is the only subtract on the MCS-51: it always takes the borrow
    /// in from the carry flag.
    fn subb_a(&mut self, value: u8) {
        let a = self.acc();
        let borrow_in = i16::from(u8::from(self.carry()));
        let difference = i16::from(a) - i16::from(value) - borrow_in;
        let result = difference as u8;
        let carry = difference < 0;
        let auxiliary = i16::from(a & 0x0F) - i16::from(value & 0x0F) - borrow_in < 0;
        let overflow = ((a ^ value) & (a ^ result) & 0x80) != 0;
        self.set_acc(result);
        self.set_carry(carry);
        self.set_flag(psw::AC, auxiliary);
        self.set_flag(psw::OV, overflow);
    }

    fn da_a(&mut self) {
        let a = self.acc();
        let carry_in = self.carry();
        let ac_in = self.auxiliary_carry();
        let low = (a & 0x0F) > 9 || ac_in;
        let high = a > 0x99 || carry_in;
        let correction = (if low { 0x06 } else { 0 }) | (if high { 0x60 } else { 0 });
        self.set_acc(a.wrapping_add(correction));
        // This follows the STC89C52RC datasheet wording: after the adjust AC
        // records whether the original low nibble was greater than 9, not
        // merely whether the incoming AC forced a correction.
        self.set_flag(psw::AC, (a & 0x0F) > 9);
        self.set_carry(high);
    }

    fn multiply(&mut self) {
        let product = u16::from(self.acc()) * u16::from(self.b());
        self.set_acc(product as u8);
        self.set_b((product >> 8) as u8);
        self.set_carry(false);
        self.set_flag(psw::OV, product > 0xFF);
    }

    fn divide(&mut self) {
        let divisor = self.b();
        if divisor == 0 {
            self.set_carry(false);
            self.set_flag(psw::OV, true);
            return;
        }
        let dividend = u16::from(self.acc());
        self.set_acc((dividend / u16::from(divisor)) as u8);
        self.set_b((dividend % u16::from(divisor)) as u8);
        self.set_carry(false);
        self.set_flag(psw::OV, false);
    }

    fn ajmp(&mut self, opcode: u8) -> Result<(), Fault> {
        let low = u16::from(self.fetch8()?);
        self.pc = (self.pc & 0xF800) | (u16::from(opcode & 0xE0) << 3) | low;
        Ok(())
    }

    fn acall(&mut self, opcode: u8) -> Result<(), Fault> {
        let low = u16::from(self.fetch8()?);
        let target = (self.pc & 0xF800) | (u16::from(opcode & 0xE0) << 3) | low;
        self.push_pc();
        self.pc = target;
        Ok(())
    }

    fn movc_pc(&mut self) -> Result<(), Fault> {
        let addr = self.pc.wrapping_add(u16::from(self.acc()));
        let byte = *self
            .code
            .get(usize::from(addr))
            .ok_or(Fault::CodeOutOfBounds {
                addr: u32::from(addr),
            })?;
        self.set_acc(byte);
        Ok(())
    }

    fn movc_dptr(&mut self) -> Result<(), Fault> {
        let addr = self.dptr().wrapping_add(u16::from(self.acc()));
        let byte = *self
            .code
            .get(usize::from(addr))
            .ok_or(Fault::CodeOutOfBounds {
                addr: u32::from(addr),
            })?;
        self.set_acc(byte);
        Ok(())
    }

    // -- the interpreter ---------------------------------------------------

    fn execute(&mut self) -> Result<u8, Fault> {
        let opcode_at = self.pc;
        let opcode = self.fetch8()?;
        // `Rn` instructions use the low three opcode bits; `@Ri`
        // instructions use the low bit (R0 or R1).
        let n = opcode & 0x07;
        let ri = opcode & 0x01;

        match opcode {
            0x00 => Ok(1),
            0x02 => {
                let target = self.fetch16()?;
                self.pc = target;
                Ok(2)
            }
            0x12 => {
                let target = self.fetch16()?;
                self.push_pc();
                self.pc = target;
                Ok(2)
            }
            0x22 => {
                self.pop_pc();
                Ok(2)
            }
            0x32 => {
                self.pop_pc();
                if self.isr_depth > 0 {
                    self.isr_depth -= 1;
                }
                Ok(2)
            }
            0x03 => {
                let a = self.acc();
                self.set_acc(a.rotate_right(1));
                Ok(1)
            }
            0x13 => {
                let a = self.acc();
                let carry = u8::from(self.carry());
                self.set_acc((a >> 1) | (carry << 7));
                self.set_carry(a & 0x01 != 0);
                Ok(1)
            }
            0x23 => {
                let a = self.acc();
                self.set_acc(a.rotate_left(1));
                Ok(1)
            }
            0x33 => {
                let a = self.acc();
                let carry = u8::from(self.carry());
                self.set_acc((a << 1) | carry);
                self.set_carry(a & 0x80 != 0);
                Ok(1)
            }
            0x04 => {
                let a = self.acc().wrapping_add(1);
                self.set_acc(a);
                Ok(1)
            }
            0x05 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, true).wrapping_add(1);
                self.write_direct(addr, value);
                Ok(1)
            }
            0x06 | 0x07 => {
                let value = self.read_indirect(ri).wrapping_add(1);
                self.write_indirect(ri, value);
                Ok(1)
            }
            0x08..=0x0F => {
                let value = self.register(n).wrapping_add(1);
                self.set_register(n, value);
                Ok(1)
            }
            0x10 => {
                let bit = self.fetch8()?;
                let offset = self.relative()?;
                if self.read_bit(bit, true)? {
                    self.write_bit(bit, false)?;
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0x14 => {
                let a = self.acc().wrapping_sub(1);
                self.set_acc(a);
                Ok(1)
            }
            0x15 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, true).wrapping_sub(1);
                self.write_direct(addr, value);
                Ok(1)
            }
            0x16 | 0x17 => {
                let value = self.read_indirect(ri).wrapping_sub(1);
                self.write_indirect(ri, value);
                Ok(1)
            }
            0x18..=0x1F => {
                let value = self.register(n).wrapping_sub(1);
                self.set_register(n, value);
                Ok(1)
            }
            0x20 => {
                let bit = self.fetch8()?;
                let offset = self.relative()?;
                if self.read_bit(bit, false)? {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0x24 => {
                let value = self.fetch8()?;
                self.add_a(value, false);
                Ok(1)
            }
            0x25 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, false);
                self.add_a(value, false);
                Ok(1)
            }
            0x26 | 0x27 => {
                let value = self.read_indirect(ri);
                self.add_a(value, false);
                Ok(1)
            }
            0x28..=0x2F => {
                let value = self.register(n);
                self.add_a(value, false);
                Ok(1)
            }
            0x30 => {
                let bit = self.fetch8()?;
                let offset = self.relative()?;
                if !self.read_bit(bit, false)? {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0x34 => {
                let value = self.fetch8()?;
                self.add_a(value, true);
                Ok(1)
            }
            0x35 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, false);
                self.add_a(value, true);
                Ok(1)
            }
            0x36 | 0x37 => {
                let value = self.read_indirect(ri);
                self.add_a(value, true);
                Ok(1)
            }
            0x38..=0x3F => {
                let value = self.register(n);
                self.add_a(value, true);
                Ok(1)
            }
            0x40 => {
                let offset = self.relative()?;
                if self.carry() {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0x42 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, true) | self.acc();
                self.write_direct(addr, value);
                Ok(1)
            }
            0x43 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, true) | self.fetch8()?;
                self.write_direct(addr, value);
                Ok(2)
            }
            0x44 => {
                let value = self.fetch8()? | self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x45 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, false) | self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x46 | 0x47 => {
                let value = self.read_indirect(ri) | self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x48..=0x4F => {
                let value = self.register(n) | self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x50 => {
                let offset = self.relative()?;
                if !self.carry() {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0x52 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, true) & self.acc();
                self.write_direct(addr, value);
                Ok(1)
            }
            0x53 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, true) & self.fetch8()?;
                self.write_direct(addr, value);
                Ok(2)
            }
            0x54 => {
                let value = self.fetch8()? & self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x55 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, false) & self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x56 | 0x57 => {
                let value = self.read_indirect(ri) & self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x58..=0x5F => {
                let value = self.register(n) & self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x60 => {
                let offset = self.relative()?;
                if self.acc() == 0 {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0x62 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, true) ^ self.acc();
                self.write_direct(addr, value);
                Ok(1)
            }
            0x63 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, true) ^ self.fetch8()?;
                self.write_direct(addr, value);
                Ok(2)
            }
            0x64 => {
                let value = self.fetch8()? ^ self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x65 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, false) ^ self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x66 | 0x67 => {
                let value = self.read_indirect(ri) ^ self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x68..=0x6F => {
                let value = self.register(n) ^ self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0x70 => {
                let offset = self.relative()?;
                if self.acc() != 0 {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0x72 => {
                let bit = self.fetch8()?;
                let value = self.carry() || self.read_bit(bit, false)?;
                self.set_carry(value);
                Ok(2)
            }
            0x73 => {
                let target = self.dptr().wrapping_add(u16::from(self.acc()));
                self.pc = target;
                Ok(2)
            }
            0x74 => {
                let value = self.fetch8()?;
                self.set_acc(value);
                Ok(1)
            }
            0x75 => {
                let addr = self.fetch8()?;
                let value = self.fetch8()?;
                self.write_direct(addr, value);
                Ok(2)
            }
            0x76 | 0x77 => {
                let value = self.fetch8()?;
                self.write_indirect(ri, value);
                Ok(1)
            }
            0x78..=0x7F => {
                let value = self.fetch8()?;
                self.set_register(n, value);
                Ok(1)
            }
            0x80 => {
                let offset = self.relative()?;
                self.jump_relative(offset);
                Ok(2)
            }
            0x82 => {
                let bit = self.fetch8()?;
                let value = self.carry() && self.read_bit(bit, false)?;
                self.set_carry(value);
                Ok(2)
            }
            0x83 => {
                self.movc_pc()?;
                Ok(2)
            }
            0x84 => {
                self.divide();
                Ok(4)
            }
            0x85 => {
                let source = self.fetch8()?;
                let destination = self.fetch8()?;
                let value = self.read_direct(source, false);
                self.write_direct(destination, value);
                Ok(2)
            }
            0x86 | 0x87 => {
                let addr = self.fetch8()?;
                let value = self.read_indirect(ri);
                self.write_direct(addr, value);
                Ok(2)
            }
            0x88..=0x8F => {
                let addr = self.fetch8()?;
                let value = self.register(n);
                self.write_direct(addr, value);
                Ok(2)
            }
            0x90 => {
                let value = self.fetch16()?;
                self.set_dptr(value);
                Ok(2)
            }
            0x92 => {
                let bit = self.fetch8()?;
                let value = self.carry();
                self.write_bit(bit, value)?;
                Ok(2)
            }
            0x93 => {
                self.movc_dptr()?;
                Ok(2)
            }
            0x94 => {
                let value = self.fetch8()?;
                self.subb_a(value);
                Ok(1)
            }
            0x95 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, false);
                self.subb_a(value);
                Ok(1)
            }
            0x96 | 0x97 => {
                let value = self.read_indirect(ri);
                self.subb_a(value);
                Ok(1)
            }
            0x98..=0x9F => {
                let value = self.register(n);
                self.subb_a(value);
                Ok(1)
            }
            0xA0 => {
                let bit = self.fetch8()?;
                let value = self.carry() || !self.read_bit(bit, false)?;
                self.set_carry(value);
                Ok(2)
            }
            0xA2 => {
                let bit = self.fetch8()?;
                let value = self.read_bit(bit, false)?;
                self.set_carry(value);
                Ok(1)
            }
            0xA3 => {
                let value = self.dptr().wrapping_add(1);
                self.set_dptr(value);
                Ok(2)
            }
            0xA4 => {
                self.multiply();
                Ok(4)
            }
            0xA5 => Err(Fault::UnknownOpcode {
                addr: u32::from(opcode_at),
                opcode,
            }),
            0xA6 | 0xA7 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, false);
                self.write_indirect(ri, value);
                Ok(2)
            }
            0xA8..=0xAF => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, false);
                self.set_register(n, value);
                Ok(2)
            }
            0xB0 => {
                let bit = self.fetch8()?;
                let value = self.carry() && !self.read_bit(bit, false)?;
                self.set_carry(value);
                Ok(2)
            }
            0xB2 => {
                let bit = self.fetch8()?;
                let value = self.read_bit(bit, true)?;
                self.write_bit(bit, !value)?;
                Ok(1)
            }
            0xB3 => {
                let value = !self.carry();
                self.set_carry(value);
                Ok(1)
            }
            0xB4 => {
                let value = self.fetch8()?;
                let offset = self.relative()?;
                let a = self.acc();
                self.set_carry(a < value);
                if a != value {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0xB5 => {
                let addr = self.fetch8()?;
                let offset = self.relative()?;
                let a = self.acc();
                let value = self.read_direct(addr, false);
                self.set_carry(a < value);
                if a != value {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0xB6 | 0xB7 => {
                let value = self.fetch8()?;
                let offset = self.relative()?;
                let indirect = self.read_indirect(ri);
                self.set_carry(indirect < value);
                if indirect != value {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0xB8..=0xBF => {
                let value = self.fetch8()?;
                let offset = self.relative()?;
                let register = self.register(n);
                self.set_carry(register < value);
                if register != value {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0xC0 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, false);
                self.push(value);
                Ok(2)
            }
            0xC2 => {
                let bit = self.fetch8()?;
                self.write_bit(bit, false)?;
                Ok(1)
            }
            0xC3 => {
                self.set_carry(false);
                Ok(1)
            }
            0xC4 => {
                let a = self.acc();
                self.set_acc(a.rotate_left(4));
                Ok(1)
            }
            0xC5 => {
                let addr = self.fetch8()?;
                // XCH is not a read-modify-write instruction, so a port
                // operand reads the pin, not the latch.
                let value = self.read_direct(addr, false);
                let a = self.acc();
                self.write_direct(addr, a);
                self.set_acc(value);
                Ok(1)
            }
            0xC6 | 0xC7 => {
                let value = self.read_indirect(ri);
                let a = self.acc();
                self.write_indirect(ri, a);
                self.set_acc(value);
                Ok(1)
            }
            0xC8..=0xCF => {
                let value = self.register(n);
                let a = self.acc();
                self.set_register(n, a);
                self.set_acc(value);
                Ok(1)
            }
            0xD0 => {
                let addr = self.fetch8()?;
                let value = self.pop();
                self.write_direct(addr, value);
                Ok(2)
            }
            0xD2 => {
                let bit = self.fetch8()?;
                self.write_bit(bit, true)?;
                Ok(1)
            }
            0xD3 => {
                self.set_carry(true);
                Ok(1)
            }
            0xD4 => {
                self.da_a();
                Ok(1)
            }
            0xD5 => {
                let addr = self.fetch8()?;
                let offset = self.relative()?;
                let value = self.read_direct(addr, true).wrapping_sub(1);
                self.write_direct(addr, value);
                if value != 0 {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0xD6 | 0xD7 => {
                let value = self.read_indirect(ri);
                let a = self.acc();
                self.write_indirect(ri, (value & 0xF0) | (a & 0x0F));
                self.set_acc((a & 0xF0) | (value & 0x0F));
                Ok(1)
            }
            0xD8..=0xDF => {
                let offset = self.relative()?;
                let value = self.register(n).wrapping_sub(1);
                self.set_register(n, value);
                if value != 0 {
                    self.jump_relative(offset);
                }
                Ok(2)
            }
            0xE0 => {
                let addr = self.dptr();
                let value = self.movx_read(addr);
                self.set_acc(value);
                Ok(2)
            }
            0xE2 | 0xE3 => {
                let high = u16::from(self.sfr[usize::from(sfr::P2 - 0x80)]);
                let addr = (high << 8) | u16::from(self.register(ri));
                let value = self.movx_read(addr);
                self.set_acc(value);
                Ok(2)
            }
            0xE4 => {
                self.set_acc(0);
                Ok(1)
            }
            0xE5 => {
                let addr = self.fetch8()?;
                let value = self.read_direct(addr, false);
                self.set_acc(value);
                Ok(1)
            }
            0xE6 | 0xE7 => {
                let value = self.read_indirect(ri);
                self.set_acc(value);
                Ok(1)
            }
            0xE8..=0xEF => {
                let value = self.register(n);
                self.set_acc(value);
                Ok(1)
            }
            0xF0 => {
                let addr = self.dptr();
                let value = self.acc();
                self.movx_write(addr, value);
                Ok(2)
            }
            0xF2 | 0xF3 => {
                let high = u16::from(self.sfr[usize::from(sfr::P2 - 0x80)]);
                let addr = (high << 8) | u16::from(self.register(ri));
                let value = self.acc();
                self.movx_write(addr, value);
                Ok(2)
            }
            0xF4 => {
                let value = !self.acc();
                self.set_acc(value);
                Ok(1)
            }
            0xF5 => {
                let addr = self.fetch8()?;
                let value = self.acc();
                self.write_direct(addr, value);
                Ok(1)
            }
            0xF6 | 0xF7 => {
                let value = self.acc();
                self.write_indirect(ri, value);
                Ok(1)
            }
            0xF8..=0xFF => {
                let value = self.acc();
                self.set_register(n, value);
                Ok(1)
            }
            _ if opcode & 0x1F == 0x01 => {
                self.ajmp(opcode)?;
                Ok(2)
            }
            _ if opcode & 0x1F == 0x11 => {
                self.acall(opcode)?;
                Ok(2)
            }
            _ => Err(Fault::UnknownOpcode {
                addr: u32::from(opcode_at),
                opcode,
            }),
        }
    }

    // -- debug -------------------------------------------------------------

    /// Replace the breakpoint set.
    pub fn set_breakpoints(&mut self, pcs: impl IntoIterator<Item = u32>) {
        self.breakpoints = pcs.into_iter().map(|pc| pc as u16).collect();
        self.breakpoints.sort_unstable();
        self.breakpoints.dedup();
    }

    pub fn clear_breakpoints(&mut self) {
        self.breakpoints.clear();
    }

    pub fn has_breakpoint(&self, pc: u16) -> bool {
        self.breakpoints.binary_search(&pc).is_ok()
    }

    /// Read `len` bytes starting at a debug address.
    pub fn debug_read_memory(&self, addr: u32, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len.min(4096));
        let end = addr.saturating_add(len as u32);
        let mut at = addr;
        while at < end {
            let (base, data): (u32, &[u8]) = if at < CODE_SIZE as u32 {
                (0, &self.code)
            } else if (DEBUG_IRAM_BASE..DEBUG_IRAM_BASE + IRAM_SIZE as u32).contains(&at) {
                (DEBUG_IRAM_BASE, &self.iram)
            } else if (DEBUG_XRAM_BASE..DEBUG_XRAM_BASE + AUX_RAM_SIZE as u32).contains(&at) {
                (DEBUG_XRAM_BASE, &self.aux)
            } else if (DEBUG_XDATA_BASE..DEBUG_XDATA_BASE + XDATA_SIZE as u32).contains(&at) {
                (DEBUG_XDATA_BASE, &self.xdata)
            } else {
                break;
            };
            let offset = (at - base) as usize;
            let take = (data.len() - offset).min((end - at) as usize);
            if take == 0 {
                break;
            }
            out.extend_from_slice(&data[offset..offset + take]);
            at += take as u32;
        }
        out
    }
}

/// The parity of a byte: 1 when it has an odd number of set bits.
pub fn parity(value: u8) -> u8 {
    value.count_ones() as u8 & 1
}
