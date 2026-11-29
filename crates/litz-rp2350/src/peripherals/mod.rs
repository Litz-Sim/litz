//! The RP2350 peripheral set.
//!
//! The blocks the RP2350 shares with the RP2040 — the PL011 UARTs, the
//! DW_apb SPI and I²C controllers, PIO, SIO, TIMER, TICKS, WATCHDOG, USB,
//! PWM, ADC and the DMA engine — come from `litz-rp`, configured for this
//! chip's larger counts. The clock tree and the new blocks (TRNG, SHA-256,
//! OTP, POWMAN, HSTX, BOOTRAM) live in this crate.
//!
//! Every block takes offsets from its own base; [`crate::bus`] owns the map.

pub mod blocks;
pub mod clint;
pub mod clocks;

use litz_rp::peripherals::{
    Adc, Dma, I2c, IoBank, PadsBank, Pio, Ppb, Pwm, Resets, Sio, Spi, Ticks, Timer, Uart, Usb,
    Watchdog, WriteMode, XipCtrl, decode_alias,
};

pub use blocks::{
    Bootram, Hstx, Otp, Pll, Powman, Psm, Rosc, Sha256, Storage, Sysinfo, Tbman, Trng, XipQmi, Xosc,
};
pub use clint::Clint;
pub use clocks::Clocks;

use crate::bus::Block;

/// The whole peripheral space.
#[derive(Debug)]
pub struct Peripherals {
    pub sio: Sio,
    /// The RISC-V platform timer and doorbell in SIO space.
    pub clint: Clint,
    pub io: IoBank,
    pub pads: PadsBank,
    pub resets: Resets,
    pub clocks: Clocks,
    /// TIMER0 and TIMER1, four alarms each.
    pub timer: [Timer; 2],
    pub ticks: Ticks,
    pub watchdog: Watchdog,
    pub uart: [Uart; 2],
    pub spi: [Spi; 2],
    pub i2c: [I2c; 2],
    pub pwm: Pwm,
    pub pio: [Pio; 3],
    pub adc: Adc,
    pub dma: Dma,
    pub xip_ctrl: XipCtrl,
    pub xip_qmi: XipQmi,
    pub usb: Usb,
    pub ppb: Ppb,
    pub ppb1: Ppb,
    pub sysinfo: Sysinfo,
    pub syscfg: Storage,
    pub psm: Psm,
    pub xosc: Xosc,
    pub pll_sys: Pll,
    pub pll_usb: Pll,
    pub accessctrl: Storage,
    pub busctrl: Storage,
    pub rosc: Rosc,
    pub tbman: Tbman,
    pub trng: Trng,
    pub sha256: Sha256,
    pub otp: Otp,
    pub powman: Powman,
    pub hstx: Hstx,
    pub bootram: Bootram,
    /// CORESIGHT: the trace and debug block. Nothing here writes it.
    pub coresight: Storage,
}

impl Default for Peripherals {
    fn default() -> Self {
        Self::new()
    }
}

impl Peripherals {
    pub fn new() -> Self {
        Peripherals {
            sio: Sio::rp2350(),
            clint: Clint::new(),
            io: IoBank::new(),
            pads: PadsBank::new(),
            resets: Resets::new(),
            clocks: Clocks::new(),
            // Both timers count system clocks; 150 MHz is 150 per microsecond.
            timer: [
                Timer::with_cycles_per_us(150),
                Timer::with_cycles_per_us(150),
            ],
            ticks: Ticks::new(),
            watchdog: Watchdog::new(),
            uart: [Uart::new(), Uart::new()],
            spi: [Spi::new(), Spi::new()],
            i2c: [I2c::new(), I2c::new()],
            pwm: Pwm::rp2350(),
            pio: [Pio::new(), Pio::new(), Pio::new()],
            adc: Adc::with_channels(8),
            dma: Dma::rp2350(),
            xip_ctrl: XipCtrl::new(),
            xip_qmi: XipQmi::new(),
            usb: Usb::new(),
            ppb: Ppb::cortex_m33(),
            ppb1: Ppb::cortex_m33(),
            sysinfo: Sysinfo,
            syscfg: Storage::new(0x1000 / 4),
            psm: Psm::new(),
            xosc: Xosc::new(),
            pll_sys: Pll::new(),
            pll_usb: Pll::new(),
            accessctrl: Storage::new(0x1000 / 4),
            busctrl: Storage::new(0x100 / 4),
            rosc: Rosc::new(),
            tbman: Tbman::new(),
            trng: Trng::new(),
            sha256: Sha256::new(),
            otp: Otp::new(),
            powman: Powman::new(),
            hstx: Hstx::new(),
            bootram: Bootram::new(),
            coresight: Storage::new(0x1000 / 4),
        }
    }

    /// Whether DMA trigger `sel` has an event waiting.
    ///
    /// Each PIO block presents eight: transmit then receive for its four state
    /// machines. The UARTs present transmit-ready and receive-has-data.
    pub fn dreq_ready(&self, sel: u32) -> bool {
        match sel {
            0..=23 => {
                let block = (sel / 8) as usize;
                let rest = sel % 8;
                let sm = (rest / 2) as usize;
                if rest.is_multiple_of(2) {
                    self.pio[block].tx_ready(sm)
                } else {
                    self.pio[block].rx_ready(sm)
                }
            }
            28 | 30 => true,
            29 => !self.uart[0].rx.is_empty(),
            31 => !self.uart[1].rx.is_empty(),
            _ => true,
        }
    }

    pub fn block_read(&mut self, block: Block, offset: u32) -> u32 {
        let (offset, _) = decode_alias(offset);
        match block {
            Block::Sysinfo => self.sysinfo.read(offset),
            Block::Syscfg => self.syscfg.read(offset),
            Block::Clocks => self.clocks.read(offset),
            Block::Psm => self.psm.read(offset),
            Block::Resets => self.resets.read(offset),
            Block::IoBank0 => self.io.read(offset),
            // The QSPI pads idle with chip select deasserted, and firmware
            // waits for that level on `GPIO_QSPI_SS_STATUS[9]` (output to
            // pad) before it reprograms the QMI timing.
            Block::IoQspi => {
                if offset == 0x18 {
                    1 << 9
                } else {
                    0
                }
            }
            Block::PadsBank0 => self.pads.read(offset),
            Block::PadsQspi => 0,
            Block::Xosc => self.xosc.read(offset),
            Block::PllSys => self.pll_sys.read(offset),
            Block::PllUsb => self.pll_usb.read(offset),
            Block::AccessCtrl => self.accessctrl.read(offset),
            Block::BusCtrl => self.busctrl.read(offset),
            Block::Uart0 => self.uart[0].read(offset),
            Block::Uart1 => self.uart[1].read(offset),
            Block::Spi0 => self.spi[0].read(offset),
            Block::Spi1 => self.spi[1].read(offset),
            Block::I2c0 => self.i2c[0].read(offset),
            Block::I2c1 => self.i2c[1].read(offset),
            Block::Adc => self.adc.read(offset),
            Block::Pwm => self.pwm.read(offset),
            Block::Timer0 => self.timer[0].read(offset),
            Block::Timer1 => self.timer[1].read(offset),
            Block::HstxCtrl => self.hstx.read(offset),
            Block::XipCtrl => self.xip_ctrl.read(offset),
            Block::XipQmi => self.xip_qmi.read(offset),
            Block::Watchdog => self.watchdog.read(offset),
            Block::Bootram => self.bootram.read_word(offset),
            Block::Rosc => self.rosc.read(offset),
            Block::Trng => self.trng.read(offset),
            Block::Sha256 => self.sha256.read(offset),
            Block::Powman => self.powman.read(offset),
            Block::Ticks => self.ticks.read(offset),
            Block::Otp => self.otp.read(offset),
            Block::Coresight => self.coresight.read(offset),
            Block::Tbman => self.tbman.read(offset),
            Block::Dma => self.dma.read(offset),
            Block::UsbCtrl => self.usb.read(offset),
            Block::Pio0 => self.pio[0].read(offset),
            Block::Pio1 => self.pio[1].read(offset),
            Block::Pio2 => self.pio[2].read(offset),
        }
    }

    pub fn block_write(&mut self, block: Block, offset: u32, value: u32) {
        let (offset, mode) = decode_alias(offset);
        // These blocks own their bit semantics: the USB status registers are
        // write-one-to-clear, and a TRNG read advances its generator, so an
        // alias must not be folded through `block_read`.
        if matches!(block, Block::UsbCtrl) {
            self.usb.write_with(offset, mode, value);
            return;
        }
        if matches!(block, Block::Trng) {
            self.trng.write_mode(offset, value, mode);
            return;
        }
        let value = match mode {
            WriteMode::Normal => value,
            WriteMode::Set => self.block_read(block, offset) | value,
            WriteMode::Clear => self.block_read(block, offset) & !value,
            WriteMode::Xor => self.block_read(block, offset) ^ value,
        };
        match block {
            Block::Syscfg => self.syscfg.write(offset, value),
            Block::Clocks => self.clocks.write(offset, value),
            Block::Psm => self.psm.write(offset, value),
            Block::Resets => self.resets.write(offset, value),
            Block::IoBank0 => self.io.write(offset, value),
            Block::PadsBank0 => self.pads.write(offset, value),
            Block::Xosc => self.xosc.write(offset, value),
            Block::PllSys => self.pll_sys.write(offset, value),
            Block::PllUsb => self.pll_usb.write(offset, value),
            Block::AccessCtrl => self.accessctrl.write(offset, value),
            Block::BusCtrl => self.busctrl.write(offset, value),
            Block::Uart0 => self.uart[0].write(offset, value),
            Block::Uart1 => self.uart[1].write(offset, value),
            Block::Spi0 => self.spi[0].write(offset, value),
            Block::Spi1 => self.spi[1].write(offset, value),
            Block::I2c0 => self.i2c[0].write(offset, value),
            Block::I2c1 => self.i2c[1].write(offset, value),
            Block::Adc => self.adc.write(offset, value),
            Block::Pwm => self.pwm.write(offset, value),
            Block::Timer0 => self.timer[0].write(offset, value),
            Block::Timer1 => self.timer[1].write(offset, value),
            Block::HstxCtrl => self.hstx.write(offset, value),
            Block::XipCtrl => self.xip_ctrl.write(offset, value),
            Block::XipQmi => self.xip_qmi.write(offset, value),
            Block::Watchdog => self.watchdog.write(offset, value),
            Block::Bootram => self.bootram.write_word(offset, value),
            Block::Rosc => self.rosc.write(offset, value),
            Block::Sha256 => self.sha256.write(offset, value),
            Block::Powman => self.powman.write(offset, value),
            Block::Ticks => self.ticks.write(offset, value),
            Block::Otp => self.otp.write(offset, value),
            Block::Tbman => self.tbman.write(offset, value),
            Block::Dma => self.dma.write(offset, value),
            Block::Pio0 => self.pio[0].write(offset, value),
            Block::Pio1 => self.pio[1].write(offset, value),
            Block::Pio2 => self.pio[2].write(offset, value),
            // Read-only or write-only windows.
            Block::Sysinfo
            | Block::IoQspi
            | Block::PadsQspi
            | Block::Trng
            | Block::Coresight
            | Block::UsbCtrl => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bus::Block;

    #[test]
    fn the_peripheral_set_has_the_rp2350_counts() {
        let mut periph = Peripherals::new();
        // Twelve PWM slices, so channel 23 exists and 24 does not, once the
        // slice is enabled.
        periph.pwm.write(0x00, 1);
        periph.pwm.write(0xf0, 0xfff);
        assert!(periph.pwm.duty(23).is_some());
        assert!(periph.pwm.duty(24).is_none());
        // Eight ADC channels.
        periph.adc.set_input(7, 1_000_000);
        assert_eq!(periph.adc.input(7), 1_000_000);
        // Three PIO blocks and two timers.
        assert_eq!(periph.pio.len(), 3);
        assert!(!periph.timer[1].irq(3));
    }

    #[test]
    fn the_otp_and_bootram_hold_what_is_written() {
        let mut periph = Peripherals::new();
        periph.block_write(Block::Bootram, 0x20, 0x1234_5678);
        assert_eq!(periph.block_read(Block::Bootram, 0x20), 0x1234_5678);
        periph.block_write(Block::Otp, 0x08, 5);
        periph.block_write(Block::Otp, 0x0c, 0x0abc);
        periph.block_write(Block::Otp, 0x10, 0);
        assert_eq!(periph.block_read(Block::Otp, 0x10), 0x0abc);
    }

    #[test]
    fn a_set_alias_reaches_the_real_register() {
        let mut periph = Peripherals::new();
        periph.block_write(Block::Syscfg, 0x10, 0x1);
        // The +0x2000 window sets bits instead of replacing the word.
        periph.block_write(Block::Syscfg, 0x2010, 0x4);
        assert_eq!(periph.block_read(Block::Syscfg, 0x10), 0x5);
    }
}
