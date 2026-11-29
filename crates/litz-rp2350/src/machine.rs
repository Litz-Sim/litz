//! One RP2350: two processor sockets, the memory and the peripherals,
//! advanced together.
//!
//! Each socket holds either a Cortex-M33 or a Hazard3 (RV32IMAC), chosen by
//! `OTP.ARCHSEL` before a warm reset. Both architectures see the same
//! peripheral set and the same 52-input interrupt matrix; the machine picks
//! the pair [`Architecture`] names and keeps that choice across [`reset`].
//!
//! The machine owns the clock. Every instruction returns the cycles it
//! consumed, the peripherals are ticked by that amount, and a pending
//! interrupt is delivered at an instruction boundary — never in the middle of
//! one — so a run divides into whole cycles and the same budget lands on the
//! same instruction every time.
//!
//! The RP2350 adds a second TIMER, a second PWM interrupt line, four DMA
//! interrupt lines, a third PIO block and twenty more interrupt inputs. Those
//! all fold into the same `collect_irqs` loop the RP2040 uses.

use std::collections::{BTreeMap, BTreeSet};

use litz_rp::peripherals::io::gpio_ctrl;
use litz_rp::peripherals::ppb::{self, Ppb};

use crate::bus::{FLASH_BASE, Memory, SRAM_BASE, SRAM_SIZE};
use crate::cpu::{Bus, Core, Fault};
use crate::hazard3;
use crate::peripherals::Peripherals;

/// Which pair of processors the sockets hold. `OTP.ARCHSEL` selects it at a
/// warm reset; the machine keeps the choice so a `reset()` re-applies it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Architecture {
    Arm,
    Riscv,
}

impl Architecture {
    pub fn is_riscv(self) -> bool {
        self == Architecture::Riscv
    }
}

/// Why a run came back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    Budget,
    Idle,
    Halted,
    Trap,
    Reset,
    Breakpoint(u32),
}

/// Interrupt numbers, in the RP2350's order.
pub mod irq {
    pub const TIMER0_IRQ_0: u16 = 0;
    pub const TIMER0_IRQ_1: u16 = 1;
    pub const TIMER0_IRQ_2: u16 = 2;
    pub const TIMER0_IRQ_3: u16 = 3;
    pub const TIMER1_IRQ_0: u16 = 4;
    pub const TIMER1_IRQ_1: u16 = 5;
    pub const TIMER1_IRQ_2: u16 = 6;
    pub const TIMER1_IRQ_3: u16 = 7;
    pub const PWM_IRQ_WRAP_0: u16 = 8;
    pub const PWM_IRQ_WRAP_1: u16 = 9;
    pub const DMA_IRQ_0: u16 = 10;
    pub const DMA_IRQ_1: u16 = 11;
    pub const DMA_IRQ_2: u16 = 12;
    pub const DMA_IRQ_3: u16 = 13;
    pub const USBCTRL_IRQ: u16 = 14;
    pub const PIO0_IRQ_0: u16 = 15;
    pub const PIO0_IRQ_1: u16 = 16;
    pub const PIO1_IRQ_0: u16 = 17;
    pub const PIO1_IRQ_1: u16 = 18;
    pub const PIO2_IRQ_0: u16 = 19;
    pub const PIO2_IRQ_1: u16 = 20;
    pub const IO_IRQ_BANK0: u16 = 21;
    pub const IO_IRQ_BANK0_NS: u16 = 22;
    pub const IO_IRQ_QSPI: u16 = 23;
    pub const IO_IRQ_QSPI_NS: u16 = 24;
    pub const SIO_IRQ_FIFO: u16 = 25;
    pub const SIO_IRQ_BELL: u16 = 26;
    pub const SIO_IRQ_FIFO_NS: u16 = 27;
    pub const SIO_IRQ_BELL_NS: u16 = 28;
    pub const SIO_IRQ_MTIMECMP: u16 = 29;
    pub const CLOCKS_IRQ: u16 = 30;
    pub const SPI0_IRQ: u16 = 31;
    pub const SPI1_IRQ: u16 = 32;
    pub const UART0_IRQ: u16 = 33;
    pub const UART1_IRQ: u16 = 34;
    pub const ADC_IRQ_FIFO: u16 = 35;
    pub const I2C0_IRQ: u16 = 36;
    pub const I2C1_IRQ: u16 = 37;
    pub const OTP_IRQ: u16 = 38;
    pub const TRNG_IRQ: u16 = 39;
    pub const PROC0_IRQ_CTI: u16 = 40;
    pub const PROC1_IRQ_CTI: u16 = 41;
    pub const PLL_SYS_IRQ: u16 = 42;
    pub const PLL_USB_IRQ: u16 = 43;
    pub const POWMAN_IRQ_POW: u16 = 44;
    pub const POWMAN_IRQ_TIMER: u16 = 45;
}

/// The number of interrupt inputs the NVIC sees.
pub const IRQ_COUNT: u16 = 52;

/// The 256-byte stage 2 the ROM copies into SRAM.
pub const STAGE2_LEN: usize = 256;

/// Where stage 2 returns to. The model watches for this address instead of
/// executing ROM code.
pub const ROM_HANDOFF: u32 = 0x0000_0008;

/// The stack the ROM leaves for stage 2: the top of SRAM.
pub const BOOT_STACK: u32 = 0x2008_2000;

/// IO_BANK0's function select for the UART.
pub const FUNCSEL_UART: u8 = 2;
/// IO_BANK0's function select for the PWM block.
pub const FUNCSEL_PWM: u8 = 4;
/// IO_BANK0's function select for SIO.
pub const FUNCSEL_SIO: u8 = 5;
/// IO_BANK0's function selects for the three PIO blocks.
pub const FUNCSEL_PIO0: u8 = 6;
pub const FUNCSEL_PIO1: u8 = 7;
pub const FUNCSEL_PIO2: u8 = 8;

const UART_TX_PINS: [&[u8]; 2] = [&[0, 12, 16, 28], &[4, 8, 20, 24]];
const UART_RX_PINS: [&[u8]; 2] = [&[1, 13, 17, 29], &[5, 9, 21, 25]];

/// The PWM channel a GPIO drives. With twelve slices, GPIO `n` is slice
/// `(n >> 1) % 12`, channel A for an even pin and B for an odd one.
fn pwm_channel(gpio: u8) -> usize {
    (usize::from(gpio >> 1) % 12) * 2 + usize::from(gpio & 1)
}

pub struct Machine {
    pub cpu: Core,
    pub cpu1: Core,
    /// The Hazard3 harts, kept alongside the Arm cores so switching
    /// architecture is a reset rather than a rebuild.
    pub rv: hazard3::Core,
    pub rv1: hazard3::Core,
    arch: Architecture,
    /// The 52 interrupt inputs as the selected core pair sees them.
    riscv_irq: [u64; 2],
    core1_started: bool,
    pub mem: Memory,
    pub cycles: u64,
    fault: Option<String>,
    console: Vec<u8>,
    inputs: BTreeMap<u8, bool>,
    published: [Option<bool>; 32],
    outputs: Vec<(u8, bool)>,
    released: Vec<u8>,
    /// ADC voltages in microvolts, by channel.
    analog: [u32; 8],
    uart_tx: [Vec<u8>; 2],
    rom_stage: bool,
    breakpoints: BTreeSet<u32>,
}

impl Default for Machine {
    fn default() -> Self {
        Self::new()
    }
}

impl Machine {
    pub fn new() -> Self {
        Machine {
            cpu: Core::new(),
            cpu1: Core::new(),
            rv: hazard3::Core::with_hart(0),
            rv1: hazard3::Core::with_hart(1),
            arch: Architecture::Arm,
            riscv_irq: [0; 2],
            core1_started: false,
            mem: Memory::new(),
            cycles: 0,
            fault: None,
            console: Vec::new(),
            inputs: BTreeMap::new(),
            published: [None; 32],
            outputs: Vec::new(),
            released: Vec::new(),
            analog: [0; 8],
            uart_tx: [Vec::new(), Vec::new()],
            rom_stage: false,
            breakpoints: BTreeSet::new(),
        }
    }

    /// Which architecture the next reset starts.
    pub fn architecture(&self) -> Architecture {
        self.arch
    }

    /// Select the processor pair by writing `OTP.ARCHSEL`, the same bits a
    /// firmware would program. [`Machine::reset`] samples them, so the change
    /// takes effect at the next [`Machine::boot`] and survives power cycles.
    pub fn set_architecture(&mut self, arch: Architecture) {
        self.arch = arch;
        self.mem.periph.otp.set_archsel(arch.is_riscv());
    }

    pub fn set_breakpoints(&mut self, pcs: impl IntoIterator<Item = u32>) {
        self.breakpoints = pcs.into_iter().collect();
    }

    pub fn add_breakpoint(&mut self, pc: u32) {
        self.breakpoints.insert(pc);
    }

    pub fn periph(&self) -> &Peripherals {
        &self.mem.periph
    }

    pub fn periph_mut(&mut self) -> &mut Peripherals {
        &mut self.mem.periph
    }

    pub fn ppb(&self) -> &Ppb {
        &self.mem.periph.ppb
    }

    pub fn ppb_mut(&mut self) -> &mut Ppb {
        &mut self.mem.periph.ppb
    }

    pub fn cycles(&self) -> u64 {
        self.cycles
    }

    pub fn pc(&self) -> u32 {
        match self.arch {
            Architecture::Arm => self.cpu.pc(),
            Architecture::Riscv => self.rv.pc,
        }
    }

    /// The second socket's pc, whichever architecture it holds.
    pub fn pc1(&self) -> u32 {
        match self.arch {
            Architecture::Arm => self.cpu1.pc(),
            Architecture::Riscv => self.rv1.pc,
        }
    }

    pub fn fault(&self) -> Option<&str> {
        self.fault.as_deref()
    }

    pub fn load_flash(&mut self, offset: usize, bytes: &[u8]) -> Result<(), String> {
        self.mem.load_flash(offset, bytes)
    }

    /// Copy stage 2 out of flash and start it, the way the ROM does.
    pub fn boot(&mut self) {
        self.reset();
        // A stock RP2350 image is a vector table at the base of flash plus an
        // IMAGE_DEF block somewhere in the first 4 KiB: the ROM reads the
        // stack and the entry out of the table, so there is nothing to copy
        // first. The fixtures keep the RP2040 shape, where the base holds code.
        let word = |offset: usize| {
            u32::from_le_bytes([
                self.mem.flash[offset],
                self.mem.flash[offset + 1],
                self.mem.flash[offset + 2],
                self.mem.flash[offset + 3],
            ])
        };
        let (sp, entry) = (word(0), word(4));
        if (SRAM_BASE..=BOOT_STACK).contains(&sp) && sp % 8 == 0 && entry & !1 >= FLASH_BASE {
            self.enter_vector_table(FLASH_BASE);
            return;
        }
        let stage2 = self.mem.flash[..STAGE2_LEN].to_vec();
        self.mem.sram[..STAGE2_LEN].copy_from_slice(&stage2);
        match self.arch {
            Architecture::Arm => {
                self.cpu.msp = BOOT_STACK;
                self.cpu.psp = 0;
                self.cpu.r[13] = BOOT_STACK;
                self.cpu.r[14] = ROM_HANDOFF | 1;
                self.cpu.r[15] = SRAM_BASE;
                self.cpu.xpsr = crate::cpu::psr::T;
                self.cpu.exception = 0;
                self.cpu.waiting = false;
            }
            Architecture::Riscv => {
                // The ROM calls stage 2 in machine mode with the return
                // address in `ra` and the boot stack in `sp`.
                self.rv.pc = SRAM_BASE;
                self.rv.x[2] = BOOT_STACK;
                self.rv.x[1] = ROM_HANDOFF;
                self.rv.mstatus = hazard3::mstatus::MPP;
                self.rv.mtvec = 0;
                self.rv.waiting = false;
            }
        }
        self.rom_stage = true;
    }

    /// The ROM's side of the handoff: take the application's stack and entry
    /// point from the vector table right after stage 2.
    fn enter_application(&mut self) -> Result<(), Fault> {
        let vector = FLASH_BASE + STAGE2_LEN as u32;
        self.enter_vector_table(vector);
        Ok(())
    }

    /// Take the stack and entry out of the vector table at `vector` and run.
    fn enter_vector_table(&mut self, vector: u32) {
        let sp = self.mem.read32(vector).unwrap_or(BOOT_STACK);
        let entry = self.mem.read32(vector + 4).unwrap_or(0);
        match self.arch {
            Architecture::Arm => {
                self.cpu.msp = sp;
                self.cpu.psp = 0;
                self.cpu.r[13] = sp;
                self.cpu.r[15] = entry & !1;
                self.cpu.xpsr = crate::cpu::psr::T;
                self.mem.periph.ppb.vtor = vector;
                self.mem.periph.ppb1.vtor = vector;
            }
            Architecture::Riscv => {
                self.rv.x[2] = sp;
                self.rv.x[10] = 0;
                self.rv.pc = entry & !1;
                self.rv.x[1] = 0;
                self.rv.mstatus = hazard3::mstatus::MPP;
            }
        }
        self.rom_stage = false;
    }

    pub fn reset(&mut self) {
        // `ARCHSEL` lives in OTP, so it survives the reset and is what the
        // sockets sample as they come out of it. A firmware that wrote the
        // register and then reset the chip starts the other architecture.
        let archsel = self.mem.periph.otp.archsel();
        self.arch = if archsel & 0x3 != 0 {
            Architecture::Riscv
        } else {
            Architecture::Arm
        };
        self.cpu = Core::new();
        self.cpu1 = Core::new();
        self.rv = hazard3::Core::with_hart(0);
        self.rv1 = hazard3::Core::with_hart(1);
        self.riscv_irq = [0; 2];
        self.core1_started = false;
        self.mem.active_core = 0;
        self.cycles = 0;
        self.fault = None;
        self.console.clear();
        self.outputs.clear();
        self.released.clear();
        self.published = [None; 32];
        self.rom_stage = false;

        let i2c: Vec<_> = self
            .mem
            .periph
            .i2c
            .iter_mut()
            .map(|block| block.take_callbacks())
            .collect();
        let spi: Vec<_> = self
            .mem
            .periph
            .spi
            .iter_mut()
            .map(|block| block.take_transfer())
            .collect();

        self.mem.periph = Peripherals::new();
        self.mem.periph.otp.set_archsel(self.arch.is_riscv());

        for (block, (write, read)) in self.mem.periph.i2c.iter_mut().zip(i2c) {
            if let (Some(write), Some(read)) = (write, read) {
                block.set_callbacks(write, read);
            }
        }
        for (block, transfer) in self.mem.periph.spi.iter_mut().zip(spi) {
            if let Some(transfer) = transfer {
                block.set_transfer(transfer);
            }
        }
    }

    pub fn set_input(&mut self, gpio: u8, high: bool) {
        self.inputs.insert(gpio, high);
    }

    pub fn set_analog_input(&mut self, channel: u8, microvolts: u32) {
        if let Some(slot) = self.analog.get_mut(channel as usize) {
            *slot = microvolts;
        }
    }

    pub fn take_outputs(&mut self) -> Vec<(u8, bool)> {
        std::mem::take(&mut self.outputs)
    }

    pub fn take_releases(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.released)
    }

    pub fn core1_started(&self) -> bool {
        self.core1_started
    }

    pub fn take_console(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.console)
    }

    pub fn write_console(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.mem.periph.uart[0].rx.push_back(*byte);
        }
        self.mem.periph.uart[0].update_rx_irq();
    }

    /// The line rate the firmware programmed for a UART port.
    pub fn uart_baud(&self, port: usize) -> u32 {
        let peri_hz = u64::from(self.mem.periph.clocks.clk_peri_hz());
        self.mem.periph.uart[port].baud_hz(peri_hz)
    }

    /// The pads the firmware assigned to a UART port.
    pub fn uart_pins(&self, port: usize) -> (u64, Option<u8>) {
        let (tx_pins, rx_pins) = if port == 0 {
            (UART_TX_PINS[0], UART_RX_PINS[0])
        } else {
            (UART_TX_PINS[1], UART_RX_PINS[1])
        };
        let mut tx = 0u64;
        let mut rx = None;
        for &pin in tx_pins {
            if self.mem.periph.io.funcsel(pin) == FUNCSEL_UART {
                tx |= 1 << pin;
            }
        }
        for &pin in rx_pins {
            if rx.is_none() && self.mem.periph.io.funcsel(pin) == FUNCSEL_UART {
                rx = Some(pin);
            }
        }
        (tx, rx)
    }

    pub fn take_uart_tx(&mut self, port: usize) -> Vec<u8> {
        std::mem::take(&mut self.uart_tx[port])
    }

    pub fn uart_rx_room(&self, port: usize) -> usize {
        let uart = &self.mem.periph.uart[port];
        if !uart.receiver_enabled() {
            return 0;
        }
        uart.receive_room()
    }

    pub fn push_uart(&mut self, port: usize, bytes: &[u8]) {
        self.mem.periph.uart[port].push_wire(bytes);
    }

    pub fn is_idle(&self) -> bool {
        match self.arch {
            Architecture::Arm => self.cpu.waiting && (!self.core1_started || self.cpu1.waiting),
            Architecture::Riscv => self.rv.waiting && (!self.core1_started || self.rv1.waiting),
        }
    }

    pub fn step(&mut self) -> Result<u64, Fault> {
        if self.rom_stage {
            let handoff = match self.arch {
                Architecture::Arm => self.cpu.pc() == ROM_HANDOFF,
                Architecture::Riscv => self.rv.pc == ROM_HANDOFF,
            };
            if handoff {
                self.enter_application()?;
            }
        }
        self.present_inputs();
        self.publish_riscv_irqs();
        self.mem.active_core = 0;
        let mut cycles = self.step_core(0)?;
        if self.core1_started {
            self.mem.active_core = 1;
            let second = self.step_core(1);
            self.mem.active_core = 0;
            cycles = cycles.max(second?);
        }
        self.advance(cycles);
        Ok(cycles)
    }

    fn step_core(&mut self, core: usize) -> Result<u64, Fault> {
        if self.arch.is_riscv() {
            let waiting = if core == 0 {
                self.rv.waiting
            } else {
                self.rv1.waiting
            };
            if waiting {
                return Ok(1);
            }
            let cycles = if core == 0 {
                self.rv.step(&mut self.mem)?
            } else {
                self.rv1.step(&mut self.mem)?
            };
            return Ok(u64::from(cycles).max(1));
        }
        self.deliver_interrupt(core)?;
        let waiting = if core == 0 {
            self.cpu.waiting
        } else {
            self.cpu1.waiting
        };
        if waiting {
            return Ok(1);
        }
        let cycles = if core == 0 {
            self.cpu.step(&mut self.mem)?
        } else {
            self.cpu1.step(&mut self.mem)?
        };
        Ok(u64::from(cycles).max(1))
    }

    /// Copy the matrix's 52 input levels into the Hazard3 cores. Xh3irq is
    /// level-sensitive, so this is a straight overwrite.
    fn publish_riscv_irqs(&mut self) {
        let levels = self.riscv_irq;
        self.rv.set_irq_mask(levels[0]);
        if self.core1_started {
            self.rv1.set_irq_mask(levels[1]);
        }
    }

    pub fn run(&mut self, budget: u64) -> Stop {
        let start = self.cycles;
        while self.cycles - start < budget {
            if self.cycles > start {
                if let Some(&pc) = self.breakpoints.get(&self.pc()) {
                    return Stop::Breakpoint(pc);
                }
                if self.core1_started
                    && let Some(&pc) = self.breakpoints.get(&self.pc1())
                {
                    return Stop::Breakpoint(pc);
                }
            }
            if self.is_idle() && !self.any_pending() {
                let remaining = budget - (self.cycles - start);
                let due =
                    self.mem
                        .periph
                        .timer
                        .iter()
                        .filter_map(|timer| timer.cycles_to_next_alarm())
                        .chain(self.mem.periph.usb.cycles_to_next_step())
                        .chain(
                            self.mem.periph.clint.cycles_to_next_match(u64::from(
                                self.mem.periph.clocks.clk_sys_hz(),
                            )),
                        )
                        .min();
                match due {
                    Some(due) => {
                        self.advance(due.min(remaining).max(1));
                        if self.arch.is_riscv() {
                            self.rv.waiting = false;
                            if self.core1_started {
                                self.rv1.waiting = false;
                            }
                        } else {
                            self.cpu.waiting = false;
                            if self.core1_started {
                                self.cpu1.waiting = false;
                            }
                        }
                        continue;
                    }
                    None => return Stop::Idle,
                }
            }
            match self.step() {
                Ok(_) => {}
                Err(Fault::Halted) => {
                    self.fault.get_or_insert_with(|| "core halted".into());
                    return Stop::Halted;
                }
                Err(fault) => {
                    self.fault = Some(format!("{fault} (pc {:#010x})", self.pc()));
                    return Stop::Trap;
                }
            }
            if self.mem.periph.ppb.sysreset || self.mem.periph.ppb1.sysreset {
                self.mem.periph.ppb.sysreset = false;
                self.mem.periph.ppb1.sysreset = false;
                return Stop::Reset;
            }
        }
        if self.is_idle() && !self.any_pending() {
            return Stop::Idle;
        }
        Stop::Budget
    }

    fn any_pending(&mut self) -> bool {
        if self.arch.is_riscv() {
            let second = self.core1_started && self.rv1.mip() & self.rv1.mie != 0;
            return second || self.rv.mip() & self.rv.mie != 0;
        }
        let second = self.core1_started
            && (self.mem.periph.ppb1.pending_irq().is_some()
                || self.mem.periph.ppb1.systick_raised()
                || self.mem.periph.ppb1.systick_armed());
        second
            || self.mem.periph.ppb.pending_irq().is_some()
            || self.mem.periph.ppb.systick_raised()
            || self.mem.periph.ppb.systick_armed()
    }

    fn advance(&mut self, cycles: u64) {
        self.cycles += cycles;
        let pads = self.pad_levels();
        let core1 = self.core1_started;
        self.mem.periph.clocks.tick(cycles);
        let sys_hz = self.mem.periph.clocks.clk_sys_hz();
        let peri_hz = self.mem.periph.clocks.clk_peri_hz();
        let periph = &mut self.mem.periph;
        // The timers count system clocks, so a firmware that changes clk_sys
        // changes how many cycles a microsecond is worth.
        let cycles_per_us = u64::from(sys_hz.max(1_000_000) / 1_000_000);
        periph.timer[0].set_cycles_per_us(cycles_per_us);
        periph.timer[1].set_cycles_per_us(cycles_per_us);
        periph.timer[0].tick(cycles);
        periph.timer[1].tick(cycles);
        periph.ticks.tick(cycles);
        periph.clint.tick(cycles, u64::from(sys_hz));
        periph.watchdog.tick(cycles);
        periph.uart[0].tick(cycles, sys_hz, peri_hz);
        periph.uart[1].tick(cycles, sys_hz, peri_hz);
        periph.spi[0].tick(cycles, sys_hz, peri_hz);
        periph.spi[1].tick(cycles, sys_hz, peri_hz);
        periph.i2c[0].tick(cycles, sys_hz, peri_hz);
        periph.i2c[1].tick(cycles, sys_hz, peri_hz);
        periph.pwm.tick(cycles);
        periph.adc.tick(cycles, sys_hz, peri_hz);
        periph.sio.tick(cycles);
        periph.dma.tick(cycles);
        periph.usb.tick(cycles);
        periph.ppb.tick(cycles);
        if core1 {
            periph.ppb1.tick(cycles);
        }
        for pio in &mut periph.pio {
            pio.tick(cycles, pads);
        }
        periph.io.set_pads(pads);
        self.mem.service_dma();
        self.sync_riscv_clint();
        self.collect_irqs();
        self.check_core1_launch();
        self.drain_uart();
        self.publish_pins();
    }

    fn sync_riscv_clint(&mut self) {
        let (timer0, timer1, soft0, soft1) = {
            let clint = &self.mem.periph.clint;
            (
                clint.match_pending(0),
                clint.match_pending(1),
                clint.soft_pending(0),
                clint.soft_pending(1),
            )
        };
        self.rv.set_timer_pending(timer0);
        self.rv.set_soft_pending(soft0);
        if self.core1_started {
            self.rv1.set_timer_pending(timer1);
            self.rv1.set_soft_pending(soft1);
        }
    }

    fn collect_irqs(&mut self) {
        let core1 = self.core1_started;
        let periph = &mut self.mem.periph;
        let mut irqs: Vec<(u16, bool)> = Vec::new();
        let mut levels = [0u64; 2];
        for block in 0..2usize {
            for alarm in 0..4usize {
                irqs.push((
                    block as u16 * 4 + alarm as u16,
                    periph.timer[block].irq(alarm),
                ));
            }
        }
        irqs.push((irq::PWM_IRQ_WRAP_0, periph.pwm.irq_line(0)));
        irqs.push((irq::PWM_IRQ_WRAP_1, periph.pwm.irq_line(1)));
        for line in 0..4usize {
            irqs.push((irq::DMA_IRQ_0 + line as u16, periph.dma.irq_line(line)));
        }
        irqs.push((irq::USBCTRL_IRQ, periph.usb.irq()));
        for block in 0..3usize {
            irqs.push((
                irq::PIO0_IRQ_0 + (block as u16) * 2,
                periph.pio[block].irq_line(0),
            ));
            irqs.push((
                irq::PIO0_IRQ_0 + (block as u16) * 2 + 1,
                periph.pio[block].irq_line(1),
            ));
        }
        irqs.push((irq::SPI0_IRQ, periph.spi[0].irq()));
        irqs.push((irq::SPI1_IRQ, periph.spi[1].irq()));
        irqs.push((irq::UART0_IRQ, periph.uart[0].irq()));
        irqs.push((irq::UART1_IRQ, periph.uart[1].irq()));
        irqs.push((irq::ADC_IRQ_FIFO, periph.adc.irq()));
        irqs.push((irq::I2C0_IRQ, periph.i2c[0].irq()));
        irqs.push((irq::I2C1_IRQ, periph.i2c[1].irq()));
        irqs.push((irq::POWMAN_IRQ_TIMER, periph.watchdog.irq()));
        irqs.push((irq::SIO_IRQ_MTIMECMP, periph.clint.match_pending(0)));
        for &(irq, level) in &irqs {
            periph.ppb.set_line(irq, level);
            if level {
                levels[0] |= 1 << irq;
            }
            if core1 {
                periph.ppb1.set_line(irq, level);
                if level {
                    levels[1] |= 1 << irq;
                }
            }
        }
        // The platform timer compares against each hart's own MTIMECMP.
        periph
            .ppb1
            .set_line(irq::SIO_IRQ_MTIMECMP, periph.clint.match_pending(1));
        if periph.clint.match_pending(1) {
            levels[1] |= 1 << irq::SIO_IRQ_MTIMECMP;
        } else {
            levels[1] &= !(1 << irq::SIO_IRQ_MTIMECMP);
        }
        // SIO's interrupt lines describe the reading core's own FIFO and
        // doorbells, so each NVIC gets its own answer.
        let fifo0 = periph.sio.fifo_has_data(0);
        let bell0 = periph.sio.doorbell_irq(0);
        periph.ppb.set_line(irq::SIO_IRQ_FIFO, fifo0);
        periph.ppb.set_line(irq::SIO_IRQ_FIFO_NS, fifo0);
        periph.ppb.set_line(irq::SIO_IRQ_BELL, bell0);
        periph.ppb.set_line(irq::SIO_IRQ_BELL_NS, bell0);
        for (line, level) in [
            (irq::SIO_IRQ_FIFO, fifo0),
            (irq::SIO_IRQ_FIFO_NS, fifo0),
            (irq::SIO_IRQ_BELL, bell0),
            (irq::SIO_IRQ_BELL_NS, bell0),
        ] {
            if level {
                levels[0] |= 1 << line;
            } else {
                levels[0] &= !(1 << line);
            }
        }
        if core1 {
            let fifo1 = periph.sio.fifo_has_data(1);
            let bell1 = periph.sio.doorbell_irq(1);
            periph.ppb1.set_line(irq::SIO_IRQ_FIFO, fifo1);
            periph.ppb1.set_line(irq::SIO_IRQ_FIFO_NS, fifo1);
            periph.ppb1.set_line(irq::SIO_IRQ_BELL, bell1);
            periph.ppb1.set_line(irq::SIO_IRQ_BELL_NS, bell1);
            for (line, level) in [
                (irq::SIO_IRQ_FIFO, fifo1),
                (irq::SIO_IRQ_FIFO_NS, fifo1),
                (irq::SIO_IRQ_BELL, bell1),
                (irq::SIO_IRQ_BELL_NS, bell1),
            ] {
                if level {
                    levels[1] |= 1 << line;
                } else {
                    levels[1] &= !(1 << line);
                }
            }
        }
        // The GPIO bank keeps a separate enable mask per core, and the
        // non-secure line sees the same events.
        let bank = periph.io.irq(0);
        periph.ppb.set_line(irq::IO_IRQ_BANK0, bank);
        periph.ppb.set_line(irq::IO_IRQ_BANK0_NS, bank);
        for (line, level) in [(irq::IO_IRQ_BANK0, bank), (irq::IO_IRQ_BANK0_NS, bank)] {
            if level {
                levels[0] |= 1 << line;
            } else {
                levels[0] &= !(1 << line);
            }
        }
        if core1 {
            let bank1 = periph.io.irq(1);
            periph.ppb1.set_line(irq::IO_IRQ_BANK0, bank1);
            periph.ppb1.set_line(irq::IO_IRQ_BANK0_NS, bank1);
            for (line, level) in [(irq::IO_IRQ_BANK0, bank1), (irq::IO_IRQ_BANK0_NS, bank1)] {
                if level {
                    levels[1] |= 1 << line;
                } else {
                    levels[1] &= !(1 << line);
                }
            }
        }
        self.riscv_irq = levels;
    }

    /// The duty each GPIO routed to the PWM block is programmed to.
    pub fn pwm_duties(&self) -> Vec<(u8, f64)> {
        let mut duties = Vec::new();
        for gpio in 0..32u8 {
            if self.mem.periph.io.funcsel(gpio) != FUNCSEL_PWM {
                continue;
            }
            if let Some(duty) = self.mem.periph.pwm.duty(pwm_channel(gpio)) {
                duties.push((gpio, duty));
            }
        }
        duties
    }

    fn drain_uart(&mut self) {
        for port in 0..self.mem.periph.uart.len() {
            let bytes = std::mem::take(&mut self.mem.periph.uart[port].tx);
            if bytes.is_empty() {
                continue;
            }
            self.mem.periph.uart[port].tx_shifted();
            if port == 0 {
                self.console.extend_from_slice(&bytes);
            }
            self.uart_tx[port].extend_from_slice(&bytes);
        }
    }

    fn check_core1_launch(&mut self) {
        if self.core1_started {
            return;
        }
        let Some((writer, word)) = self.mem.periph.sio.take_pending_write() else {
            return;
        };
        let _ = self.mem.periph.sio.fifo_read(usize::from(writer) ^ 1);
        let readable = (SRAM_BASE..SRAM_BASE + SRAM_SIZE as u32).contains(&word)
            || (FLASH_BASE..FLASH_BASE + 0x0100_0000).contains(&word);
        let (entry, sp, vtor) = if readable && word & 3 == 0 {
            let entry = self.mem.read32(word).unwrap_or(0);
            let sp = self.mem.read32(word + 4).unwrap_or(BOOT_STACK);
            let vtor = self.mem.read32(word + 8).unwrap_or(0);
            (entry, sp, vtor)
        } else {
            (word, BOOT_STACK, 0)
        };
        if entry == 0 {
            return;
        }
        let stack = if (SRAM_BASE..SRAM_BASE + SRAM_SIZE as u32).contains(&sp) {
            sp
        } else {
            BOOT_STACK
        };
        if self.arch.is_riscv() {
            // The RISC-V handoff carries the entry point and stack pointer in
            // the same two words; there is no reset vector to relocate.
            self.rv1.pc = entry & !1;
            self.rv1.x[2] = stack;
            self.rv1.waiting = false;
        } else {
            self.cpu1.r[13] = stack;
            self.cpu1.msp = stack;
            self.cpu1.r[15] = entry & !1;
            self.cpu1.xpsr = crate::cpu::psr::T;
            self.mem.periph.ppb1.vtor = if vtor != 0 { vtor } else { 0x1000_0100 };
        }
        self.core1_started = true;
    }

    fn publish_pins(&mut self) {
        let uart_tx = self.uart_tx_mask();
        for gpio in 0..30u8 {
            let slot = usize::from(gpio);
            match self.pin_digital(gpio, uart_tx) {
                Some(high) => {
                    if self.published[slot] != Some(high) {
                        self.published[slot] = Some(high);
                        self.outputs.push((gpio, high));
                    }
                }
                None => {
                    if self.published[slot].is_some() {
                        self.published[slot] = None;
                        self.released.push(gpio);
                    }
                }
            }
        }
    }

    fn pin_drive(&self, gpio: u8, uart_tx: u64) -> Option<bool> {
        let periph = &self.mem.periph;
        let bit = 1u32 << gpio;
        let (level, enabled) = match periph.io.funcsel(gpio) {
            FUNCSEL_SIO => (periph.sio.out & bit != 0, periph.sio.oe & bit != 0),
            FUNCSEL_PWM => (periph.pwm.level(pwm_channel(gpio))?, true),
            FUNCSEL_PIO0 => (
                periph.pio[0].pad_out & bit != 0,
                periph.pio[0].pad_oe & bit != 0,
            ),
            FUNCSEL_PIO1 => (
                periph.pio[1].pad_out & bit != 0,
                periph.pio[1].pad_oe & bit != 0,
            ),
            FUNCSEL_PIO2 => (
                periph.pio[2].pad_out & bit != 0,
                periph.pio[2].pad_oe & bit != 0,
            ),
            FUNCSEL_UART => {
                let port = usize::from(!UART_TX_PINS[0].contains(&gpio));
                (periph.uart[port].line_level(), uart_tx & (1 << gpio) != 0)
            }
            _ => return None,
        };
        let ctrl = periph.io.control(gpio);
        let level = Self::override_signal(ctrl >> gpio_ctrl::OUTOVER_SHIFT, level);
        let enabled = Self::override_signal(ctrl >> gpio_ctrl::OEOVER_SHIFT, enabled);
        (enabled && !periph.pads.output_disabled(gpio)).then_some(level)
    }

    fn override_signal(field: u32, value: bool) -> bool {
        match field & 3 {
            0 => value,
            1 => !value,
            2 => true,
            _ => false,
        }
    }

    fn pin_digital(&self, gpio: u8, uart_tx: u64) -> Option<bool> {
        match self.mem.periph.io.funcsel(gpio) {
            FUNCSEL_SIO | FUNCSEL_UART | FUNCSEL_PIO0 | FUNCSEL_PIO1 | FUNCSEL_PIO2 => {
                self.pin_drive(gpio, uart_tx)
            }
            _ => None,
        }
    }

    fn uart_tx_mask(&self) -> u64 {
        self.uart_pins(0).0 | self.uart_pins(1).0
    }

    fn present_inputs(&mut self) {
        self.mem.periph.sio.inp = self.pad_levels();
        let analog = self.analog;
        for (channel, microvolts) in analog.iter().enumerate() {
            self.mem.periph.adc.set_input(channel as u8, *microvolts);
        }
    }

    fn pad_levels(&self) -> u32 {
        let uart_tx = self.uart_tx_mask();
        let mut levels = 0u32;
        for gpio in 0..30u8 {
            let level = if let Some(driven) = self.pin_drive(gpio, uart_tx) {
                driven
            } else if !self.mem.periph.pads.input_enabled(gpio) {
                false
            } else {
                let input = match self.inputs.get(&gpio) {
                    Some(held) => *held,
                    None => {
                        let (up, down) = self.mem.periph.pads.pulls(gpio);
                        up && !down
                    }
                };
                match (self.mem.periph.io.control(gpio) >> gpio_ctrl::INOVER_SHIFT) & 3 {
                    0 => input,
                    1 => !input,
                    2 => false,
                    _ => true,
                }
            };
            if level {
                levels |= 1 << gpio;
            }
        }
        levels
    }

    fn deliver_interrupt(&mut self, core: usize) -> Result<(), Fault> {
        let own = if core == 0 { &self.cpu } else { &self.cpu1 };
        if !own.accepts_interrupt() {
            return Ok(());
        }
        if own.exception >= 16 {
            return Ok(());
        }
        let vector = {
            let ppb = if core == 0 {
                &mut self.mem.periph.ppb
            } else {
                &mut self.mem.periph.ppb1
            };
            if let Some(irq) = ppb.pending_irq() {
                ppb.ack(irq);
                16 + irq
            } else if ppb.systick_pending() {
                ppb::SYSTICK_EXCEPTION
            } else {
                return Ok(());
            }
        };
        let cpu = if core == 0 {
            &mut self.cpu
        } else {
            &mut self.cpu1
        };
        cpu.enter_exception(&mut self.mem, vector)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Stage 2 is `push {lr}; pop {pc}`; the application's vector table points
    /// at a `b .` loop.
    fn machine() -> Machine {
        let mut flash = vec![0u8; 0x200];
        flash[0..2].copy_from_slice(&0xb500u16.to_le_bytes());
        flash[2..4].copy_from_slice(&0xbd00u16.to_le_bytes());
        flash[0x100..0x104].copy_from_slice(&0x2008_1000u32.to_le_bytes());
        flash[0x104..0x108].copy_from_slice(&0x1000_0109u32.to_le_bytes());
        flash[0x108..0x10a].copy_from_slice(&0xe7feu16.to_le_bytes());
        let mut machine = Machine::new();
        machine.load_flash(0, &flash).unwrap();
        machine
    }

    #[test]
    fn the_rom_hands_off_at_the_application_vector_table() {
        let mut machine = machine();
        machine.boot();
        assert_eq!(machine.pc(), SRAM_BASE);
        assert_eq!(machine.cpu.sp(), BOOT_STACK);
        machine.step().unwrap();
        machine.step().unwrap();
        assert_eq!(machine.pc(), ROM_HANDOFF);
        machine.step().unwrap();
        assert_eq!(machine.pc(), 0x1000_0108);
        assert_eq!(machine.cpu.sp(), 0x2008_1000);
        assert_eq!(machine.mem.periph.ppb.vtor, 0x1000_0100);
    }

    /// A RISC-V image with the same layout: a `ret` stage 2, a vector table and
    /// a `jal x0, 0` loop at the entry point.
    fn riscv_machine() -> Machine {
        let mut flash = vec![0u8; 0x200];
        flash[0..4].copy_from_slice(&0x0000_8067u32.to_le_bytes());
        flash[0x100..0x104].copy_from_slice(&0x2008_1000u32.to_le_bytes());
        flash[0x104..0x108].copy_from_slice(&0x1000_0108u32.to_le_bytes());
        flash[0x108..0x10c].copy_from_slice(&0x0000_006fu32.to_le_bytes());
        let mut machine = Machine::new();
        machine.set_architecture(Architecture::Riscv);
        machine.load_flash(0, &flash).unwrap();
        machine
    }

    #[test]
    fn a_firmware_archsel_write_selects_riscv_at_the_next_reset() {
        let mut machine = machine();
        machine.boot();
        // The firmware writes OTP ARCHSEL through the register window, then
        // resets. The reset samples the OTP, not the Rust-side field.
        machine.mem.write32(0x4012_0158, 0x3).unwrap();
        machine.reset();
        assert_eq!(machine.architecture(), Architecture::Riscv);
        assert_eq!(machine.periph_mut().otp.read(0x158), 0x3);
        machine.boot();
        assert_eq!(machine.pc(), SRAM_BASE);
        assert_eq!(machine.rv.x[1], ROM_HANDOFF);

        // And the other direction: ARCHSEL back to Arm starts the Cortex-M33.
        machine.mem.write32(0x4012_0158, 0).unwrap();
        machine.reset();
        assert_eq!(machine.architecture(), Architecture::Arm);
        machine.boot();
        assert_eq!(machine.pc(), SRAM_BASE);
        assert_eq!(machine.cpu.r[15], SRAM_BASE);
    }

    #[test]
    fn the_clint_compare_becomes_a_machine_timer_interrupt() {
        let mut machine = riscv_machine();
        machine.boot();
        for _ in 0..3 {
            machine.step().unwrap();
        }
        // A compare one microsecond out, at full counter speed, and the timer
        // enabled at the hart.
        machine
            .mem
            .periph
            .clint
            .write(crate::peripherals::clint::MTIMECMP_HI, 0, 0);
        machine
            .mem
            .periph
            .clint
            .write(crate::peripherals::clint::MTIMECMP_LO, 2, 0);
        machine
            .mem
            .periph
            .clint
            .write(crate::peripherals::clint::MTIME_CTRL, 0x3, 0);
        machine.rv.mie = hazard3::mie::MTIE;
        machine.rv.mstatus |= hazard3::mstatus::MIE;
        machine.rv.mtvec = 0x1000_0300;
        machine.step().unwrap();
        machine.step().unwrap();
        assert_eq!(
            machine.rv.mcause,
            hazard3::cause::INTERRUPT | hazard3::cause::MACHINE_TIMER
        );
        assert_eq!(machine.rv.pc, 0x1000_0300);
    }

    #[test]
    fn a_riscv_second_hart_starts_from_the_fifo_handoff() {
        let mut machine = riscv_machine();
        machine.boot();
        let table = 0x2000_1000;
        machine.mem.write32(table, 0x2000_0500).unwrap();
        machine.mem.write32(table + 4, 0x2000_3000).unwrap();
        machine.periph_mut().sio.fifo_write(0, table);
        machine.step().unwrap();
        assert!(machine.core1_started());
        assert_eq!(machine.rv1.pc, 0x2000_0500);
        assert_eq!(machine.rv1.x[2], 0x2000_3000);
        assert_eq!(machine.rv1.hart, 1);
    }

    #[test]
    fn twelve_pwm_slices_wrap_every_twenty_four_pins() {
        assert_eq!(pwm_channel(0), 0);
        assert_eq!(pwm_channel(23), 23);
        assert_eq!(pwm_channel(24), 0);
        assert_eq!(pwm_channel(25), 1);
        assert_eq!(pwm_channel(29), 5);
    }

    #[test]
    fn both_timers_raise_their_own_alarms() {
        let mut machine = machine();
        machine.boot();
        // ALARM0 at one microsecond, interrupt enabled.
        machine.mem.periph.timer[1].write(0x10, 1);
        machine.mem.periph.timer[1].write(0x38, 1);
        machine.advance(300);
        assert!(machine.mem.periph.timer[1].irq(0));
        assert!(!machine.mem.periph.timer[0].irq(0));
    }

    #[test]
    fn all_three_pio_blocks_drive_their_pins() {
        use litz_rp::peripherals::pio::{pinctrl, reg as pio_reg};
        let mut machine = machine();
        machine.boot();
        machine
            .mem
            .periph
            .io
            .write(0x004 + 8 * 5, u32::from(FUNCSEL_PIO2));
        let pio = &mut machine.mem.periph.pio[2];
        pio.write(pio_reg::INSTR_MEM0, 0xe001);
        pio.write(pio_reg::INSTR_MEM0 + 4, 0xe081);
        pio.write(
            pio_reg::SM0_CLKDIV + 0x14,
            5 << pinctrl::SET_BASE_SHIFT | 1 << pinctrl::SET_COUNT_SHIFT,
        );
        pio.write(pio_reg::CTRL, 1);
        machine.step().unwrap();
        machine.step().unwrap();
        assert!(machine.take_outputs().contains(&(5, true)));
    }

    #[test]
    fn a_pin_on_its_reset_function_drives_nothing() {
        let mut machine = machine();
        machine.boot();
        // The RP2350's SIO interleaves its high bank, so the low bank's set
        // registers are at 0x018 (output) and 0x038 (output enable).
        machine.mem.periph.sio.write(0x038, 1 << 5, 0);
        machine.mem.periph.sio.write(0x018, 1 << 5, 0);
        machine.step().unwrap();
        assert!(!machine.take_outputs().iter().any(|&(pin, _)| pin == 5));
        machine
            .mem
            .periph
            .io
            .write(0x004 + 8 * 5, u32::from(FUNCSEL_SIO));
        machine.step().unwrap();
        assert!(machine.take_outputs().contains(&(5, true)));
    }

    #[test]
    fn analog_inputs_reach_all_eight_adc_channels() {
        let mut machine = machine();
        machine.set_analog_input(7, 3_000_000);
        machine.step().unwrap();
        assert_eq!(machine.mem.periph.adc.input(7), 3_000_000);
    }
}
