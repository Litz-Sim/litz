//! The RP2350 address space.
//!
//! The map is the RP2350 datasheet's (`addressmap.h`): a 32 KiB bootrom at
//! zero, 4 MiB of QSPI flash behind the XIP window, 520 KiB of SRAM in the
//! striped banks plus the two scratch banks, the APB and AHB peripheral
//! windows, SIO at `0xd0000000` with its non-secure alias, and the private
//! peripheral bus at `0xe0000000`.
//!
//! The external aliases matter: firmware reaches the same flash through
//! `0x14000000` uncached and through `0x1c000000` without translation, and
//! the two SIO and PPB windows differ only in bit 17.

use crate::cpu::{Bus, Fault};
use crate::peripherals::Peripherals;

/// 4 MiB of QSPI flash, the Pico 2's part.
pub const FLASH_SIZE: usize = 4 * 1024 * 1024;
/// 520 KiB: 512 KiB striped plus the two 4 KiB scratch banks.
pub const SRAM_SIZE: usize = 520 * 1024;
pub const FLASH_BASE: u32 = 0x1000_0000;
pub const FLASH_UNCACHED_BASE: u32 = 0x1400_0000;
/// The XIP cache maintenance window: a write invalidates the line the address
/// maps to, and the 16 KiB after the window's start holds one address per
/// 8-byte line. Firmware flushes the cache this way after reprogramming
/// flash, so the window has to swallow writes to the whole 64 MiB.
pub const XIP_MAINTENANCE_BASE: u32 = 0x1800_0000;
/// The window with no cache and no QMI address translation.
pub const XIP_UNTRANSLATED_BASE: u32 = 0x1c00_0000;
pub const SRAM_BASE: u32 = 0x2000_0000;
pub const ROM_BASE: u32 = 0x0000_0000;
pub const ROM_SIZE: usize = 32 * 1024;
pub const SIO_BASE: u32 = 0xd000_0000;
pub const SIO_NONSEC_BASE: u32 = 0xd002_0000;
pub const PPB_BASE: u32 = 0xe000_0000;
pub const PPB_NONSEC_BASE: u32 = 0xe002_0000;
/// The system control space inside the PPB.
pub const SCS_BASE: u32 = 0xe000_e000;
pub const SCS_NONSEC_BASE: u32 = 0xe002_e000;

/// The APB peripheral window.
pub const PERIPH_BASE: u32 = 0x4000_0000;
/// The AHB window: DMA, USB, the PIOs and HSTX.
pub const AHB_BASE: u32 = 0x5000_0000;

pub const SYSINFO: u32 = 0x4000_0000;
pub const SYSCFG: u32 = 0x4000_8000;
pub const CLOCKS: u32 = 0x4001_0000;
pub const PSM: u32 = 0x4001_8000;
pub const RESETS: u32 = 0x4002_0000;
pub const IO_BANK0: u32 = 0x4002_8000;
pub const IO_QSPI: u32 = 0x4003_0000;
pub const PADS_BANK0: u32 = 0x4003_8000;
pub const PADS_QSPI: u32 = 0x4004_0000;
pub const XOSC: u32 = 0x4004_8000;
pub const PLL_SYS: u32 = 0x4005_0000;
pub const PLL_USB: u32 = 0x4005_8000;
pub const ACCESSCTRL: u32 = 0x4006_0000;
pub const BUSCTRL: u32 = 0x4006_8000;
pub const UART0: u32 = 0x4007_0000;
pub const UART1: u32 = 0x4007_8000;
pub const SPI0: u32 = 0x4008_0000;
pub const SPI1: u32 = 0x4008_8000;
pub const I2C0: u32 = 0x4009_0000;
pub const I2C1: u32 = 0x4009_8000;
pub const ADC: u32 = 0x400a_0000;
pub const PWM: u32 = 0x400a_8000;
pub const TIMER0: u32 = 0x400b_0000;
pub const TIMER1: u32 = 0x400b_8000;
pub const HSTX_CTRL: u32 = 0x400c_0000;
pub const XIP_CTRL: u32 = 0x400c_8000;
pub const XIP_QMI: u32 = 0x400d_0000;
pub const WATCHDOG: u32 = 0x400d_8000;
pub const BOOTRAM: u32 = 0x400e_0000;
pub const ROSC: u32 = 0x400e_8000;
pub const TRNG: u32 = 0x400f_0000;
pub const SHA256: u32 = 0x400f_8000;
pub const POWMAN: u32 = 0x4010_0000;
pub const TICKS: u32 = 0x4010_8000;
/// A model-only block behind the bootrom flash helpers, in the free window
/// between TICKS and the OTP controller.
pub const FLASH_CTRL: u32 = 0x4011_0000;
pub const OTP: u32 = 0x4012_0000;
pub const OTP_DATA: u32 = 0x4013_0000;
pub const OTP_DATA_RAW: u32 = 0x4013_4000;
pub const OTP_DATA_GUARDED: u32 = 0x4013_8000;
pub const OTP_DATA_RAW_GUARDED: u32 = 0x4013_c000;
pub const CORESIGHT: u32 = 0x4014_0000;
pub const TBMAN: u32 = 0x4016_0000;
pub const DMA: u32 = 0x5000_0000;
pub const USB_DPRAM: u32 = 0x5010_0000;
pub const USBCTRL: u32 = 0x5011_0000;
pub const PIO0: u32 = 0x5020_0000;
pub const PIO1: u32 = 0x5030_0000;
pub const PIO2: u32 = 0x5040_0000;
pub const XIP_AUX: u32 = 0x5050_0000;
pub const HSTX_FIFO: u32 = 0x5060_0000;

/// Arguments the bootrom flash helpers leave in [`FLASH_CTRL`].
#[derive(Clone, Copy, Default)]
struct FlashControl {
    addr: u32,
    count: u32,
    block_size: u32,
    erase_cmd: u32,
    op: u32,
    data: u32,
    program_len: u32,
}

/// SRAM, flash and the peripheral blocks.
pub struct Memory {
    pub rom: Vec<u8>,
    pub flash: Vec<u8>,
    pub sram: Vec<u8>,
    pub periph: Peripherals,
    flash_control: FlashControl,
    /// Which core the bus is serving. SIO answers `CPUID` and the FIFOs per
    /// core, and `PPB_BASE` is each core's own NVIC and SysTick.
    pub active_core: u8,
}

impl Default for Memory {
    fn default() -> Self {
        Self::new()
    }
}

/// The bootrom stub.
///
/// The RP2350 bootrom's fixed area at zero begins with the initial stack
/// pointer, the `Mu` magic at `0x10` (`0x02` for this ROM generation), the
/// function table pointer at `0x14` and — unlike the RP2040 — the
/// `rom_table_lookup` pointer at `0x16`, with no third well-known pointer.
/// RP2350 firmware resolves functions by calling that lookup with a code and
/// a flavour (`RT_FLAG_FUNC_ARM_SEC`) rather than by walking the table itself,
/// so the table has the RP2350 entry shape: a code, a bitmask naming the
/// flavours present, and one 16-bit slot per set bit.
///
/// The model fills the handful of functions a runtime resolves — `memcpy`,
/// `memset`, `clz32`, `ctz32`, `popcount32`, `reverse32`, the four flash
/// helpers and `bootrom_state_reset` — with tiny Thumb loops. Every entry
/// advertises both Arm flavours with the same address because there is no
/// TrustZone split here, and the lookup ignores the requested flavour and
/// returns the first slot. The soft-float tables stay pointed at `bx lr`.
fn install_bootrom(rom: &mut [u8]) {
    fn put16(rom: &mut [u8], at: usize, value: u16) {
        rom[at..at + 2].copy_from_slice(&value.to_le_bytes());
    }

    const MEMCPY: u16 = 0x0301;
    const MEMSET: u16 = 0x0321;
    const CLZ32: u16 = 0x0341;
    const CTZ32: u16 = 0x0361;
    const POPCOUNT32: u16 = 0x0381;
    const REVERSE32: u16 = 0x03a1;
    /// `bx lr`, used by the mode-switching flash helpers and by the functions
    /// whose return value a caller ignores.
    const RET: u16 = 0x03c1;
    const FLASH_ERASE: u16 = 0x0601;
    const FLASH_PROGRAM: u16 = 0x0621;
    const LOOKUP: u16 = 0x0201;
    const TABLE: u16 = 0x0100;
    const SYS_INFO: u16 = 0x0681;
    /// The word the `'FD'` data entry points at; it holds the address of the
    /// 16-bit flash device info, which is the pair the QMI timing depends on.
    const FLASH_DEVINFO: u16 = 0x0470;
    const FLASH_DEVINFO16: u16 = 0x0474;
    /// Manufacturer `0xef` and memory type `0x40`: the W25Q32JV the Pico 2
    /// carries, as `(type << 8) | manufacturer`.
    const W25Q32JV: u16 = 0x40ef;
    /// `RT_FLAG_FUNC_ARM_SEC | RT_FLAG_FUNC_ARM_NONSEC`: two slots per entry.
    const ARM_FLAVOURS: u16 = 0x0014;
    // Codes are `ROM_TABLE_CODE(c1, c2)` from the bootrom header: the first
    // character in the low byte.
    let table: &[(u16, u16)] = &[
        (0x534d, MEMSET),        // 'MS'
        (0x434d, MEMCPY),        // 'MC'
        (0x3453, MEMSET),        // 'S4'
        (0x3443, MEMCPY),        // 'C4'
        (0x334c, CLZ32),         // 'L3'
        (0x3354, CTZ32),         // 'T3'
        (0x3350, POPCOUNT32),    // 'P3'
        (0x3352, REVERSE32),     // 'R3'
        (0x4649, RET),           // 'IF' connect_internal_flash
        (0x5845, RET),           // 'EX' flash_exit_xip
        (0x4346, RET),           // 'FC' flash_flush_cache
        (0x5843, RET),           // 'CX' flash_enter_cmd_xip
        (0x4552, FLASH_ERASE),   // 'RE' flash_range_erase
        (0x5052, FLASH_PROGRAM), // 'RP' flash_range_program
        (0x5253, RET),           // 'SR' bootrom_state_reset
        (0x5353, RET),           // 'SS' set_bootrom_stack
        (0x5347, SYS_INFO),      // 'GS' get_sys_info
        (0x4446, FLASH_DEVINFO), // 'FD' flash_devinfo16_ptr
    ];
    const SOFT_FLOAT_TABLE: u16 = 0x03e0;
    const SOFT_DOUBLE_TABLE: u16 = 0x04e0;
    // Initial stack pointer, magic and the bootrom version byte.
    rom[0x00..0x04].copy_from_slice(&0xf000_0000u32.to_le_bytes());
    rom[0x10..0x14].copy_from_slice(&[b'M', b'u', 0x02, 0x04]);
    put16(rom, 0x14, TABLE);
    put16(rom, 0x16, LOOKUP);
    let mut at = usize::from(TABLE);
    for (code, address) in table {
        put16(rom, at, *code);
        put16(rom, at + 2, ARM_FLAVOURS);
        put16(rom, at + 4, *address);
        put16(rom, at + 6, *address);
        at += 6;
    }
    put16(rom, at, 0);

    put16(rom, 0x3d0, 0x4653); // 'SF'
    put16(rom, 0x3d2, SOFT_FLOAT_TABLE);
    put16(rom, 0x3d4, 0x4453); // 'SD'
    put16(rom, 0x3d6, SOFT_DOUBLE_TABLE);
    for index in 0..32u16 {
        let at = usize::from(index) * 4;
        put16(rom, 0x3e0 + at, RET);
        put16(rom, 0x3e0 + at + 2, 0);
        put16(rom, 0x4e0 + at, RET);
        put16(rom, 0x4e0 + at + 2, 0);
    }
    rom[0x3c0..0x3c2].copy_from_slice(&[0x70, 0x47]);

    put16(rom, usize::from(FLASH_DEVINFO), FLASH_DEVINFO16);
    put16(rom, usize::from(FLASH_DEVINFO) + 2, 0);
    put16(rom, usize::from(FLASH_DEVINFO16), W25Q32JV);

    // void *rom_table_lookup(uint32_t code, uint32_t flavour): walk the
    // six-byte entries and return the first slot of the matching one.
    //
    // The real ROM chooses the slot whose flavour bit the caller names. Every
    // entry here carries both Arm flavours with the same address, so the
    // first slot is the answer to either, and the model ignores `r1`.
    #[rustfmt::skip]
    rom[0x200..0x224].copy_from_slice(&[
        0x10, 0xb4, // push {r4}
        0x07, 0x4c, // ldr  r4, [pc, #28] ; table at 0x220
        0x22, 0x88, // loop: ldrh r2, [r4]
        0x00, 0x2a, // cmp  r2, #0
        0x06, 0xd0, // beq  not_found
        0x82, 0x42, // cmp  r2, r0
        0x01, 0xd0, // beq  found
        0x06, 0x34, // adds r4, #6
        0xf8, 0xe7, // b    loop
        0xa0, 0x88, // found: ldrh r0, [r4, #4]
        0x10, 0xbc, // pop  {r4}
        0x70, 0x47, // bx   lr
        0x00, 0x20, // not_found: movs r0, #0
        0x10, 0xbc, // pop  {r4}
        0x70, 0x47, // bx   lr
        0x00, 0x00,
        0x00, 0x01, 0x00, 0x00, // the function table at 0x100
    ]);

    // void memcpy(dst, src, n)
    #[rustfmt::skip]
    rom[0x300..0x312].copy_from_slice(&[
        0x00, 0x2a, // cmp  r2, #0
        0x05, 0xd0, // beq  done
        0x0b, 0x78, // loop: ldrb r3, [r1]
        0x01, 0x31, // adds r1, #1
        0x03, 0x70, // strb r3, [r0]
        0x01, 0x30, // adds r0, #1
        0x01, 0x3a, // subs r2, #1
        0xf9, 0xd1, // bne  loop
        0x70, 0x47, // done: bx lr
    ]);

    // void memset(dst, value, n)
    #[rustfmt::skip]
    rom[0x320..0x330].copy_from_slice(&[
        0x00, 0x2a, // cmp  r2, #0
        0x03, 0xd0, // beq  done
        0x01, 0x70, // loop: strb r1, [r0]
        0x01, 0x30, // adds r0, #1
        0x01, 0x3a, // subs r2, #1
        0xfb, 0xd1, // bne  loop
        0x70, 0x47, // done: bx lr
        0x00, 0x00,
    ]);

    // uint32_t clz32(uint32_t x)
    #[rustfmt::skip]
    rom[0x340..0x358].copy_from_slice(&[
        0x20, 0x21, // movs r1, #32
        0x00, 0x28, // cmp  r0, #0
        0x06, 0xd0, // beq  done
        0x00, 0x21, // movs r1, #0
        0x00, 0x28, // loop: cmp r0, #0
        0x03, 0xdb, // blt  done
        0x40, 0x00, // lsls r0, r0, #1
        0x01, 0x31, // adds r1, #1
        0xfa, 0xe7, // b    loop
        0x00, 0x00,
        0x08, 0x46, // done: mov r0, r1
        0x70, 0x47, // bx   lr
    ]);

    // uint32_t ctz32(uint32_t x)
    #[rustfmt::skip]
    rom[0x360..0x378].copy_from_slice(&[
        0x20, 0x21, // movs r1, #32
        0x00, 0x28, // cmp  r0, #0
        0x06, 0xd0, // beq  done
        0x00, 0x21, // movs r1, #0
        0xc2, 0x07, // loop: lsls r2, r0, #31
        0x03, 0xd1, // bne  done
        0x40, 0x08, // lsrs r0, r0, #1
        0x01, 0x31, // adds r1, #1
        0xfa, 0xe7, // b    loop
        0x00, 0x00,
        0x08, 0x46, // done: mov r0, r1
        0x70, 0x47, // bx   lr
    ]);

    // uint32_t popcount32(uint32_t x)
    #[rustfmt::skip]
    rom[0x380..0x394].copy_from_slice(&[
        0x00, 0x21, // movs r1, #0
        0x00, 0x28, // loop: cmp r0, #0
        0x04, 0xd0, // beq  done
        0xc2, 0x07, // lsls r2, r0, #31
        0xd2, 0x0f, // lsrs r2, r2, #31
        0x89, 0x18, // adds r1, r1, r2
        0x40, 0x08, // lsrs r0, r0, #1
        0xf8, 0xe7, // b    loop
        0x08, 0x46, // done: mov r0, r1
        0x70, 0x47, // bx   lr
    ]);

    // uint32_t reverse32(uint32_t x)
    #[rustfmt::skip]
    rom[0x3a0..0x3b6].copy_from_slice(&[
        0x00, 0x21, // movs r1, #0
        0x20, 0x22, // movs r2, #32
        0x49, 0x00, // loop: lsls r1, r1, #1
        0xc3, 0x07, // lsls r3, r0, #31
        0xdb, 0x0f, // lsrs r3, r3, #31
        0x19, 0x43, // orrs r1, r1, r3
        0x40, 0x08, // lsrs r0, r0, #1
        0x01, 0x3a, // subs r2, #1
        0xf8, 0xd1, // bne  loop
        0x08, 0x46, // mov r0, r1
        0x70, 0x47, // bx   lr
    ]);

    // void flash_range_erase(addr, count, block_size, erase_cmd)
    #[rustfmt::skip]
    rom[0x600..0x614].copy_from_slice(&[
        0x10, 0xb4, // push {r4}
        0x04, 0x4c, // ldr  r4, [pc, #16]
        0x20, 0x60, // str  r0, [r4, #0]
        0x61, 0x60, // str  r1, [r4, #4]
        0xa2, 0x60, // str  r2, [r4, #8]
        0xe3, 0x60, // str  r3, [r4, #12]
        0x01, 0x23, // movs r3, #1
        0x23, 0x61, // str  r3, [r4, #16]
        0x10, 0xbc, // pop  {r4}
        0x70, 0x47, // bx   lr
    ]);
    rom[0x614..0x618].copy_from_slice(&FLASH_CTRL.to_le_bytes());

    // void flash_range_program(addr, data, count)
    #[rustfmt::skip]
    rom[0x620..0x634].copy_from_slice(&[
        0x10, 0xb4, // push {r4}
        0x04, 0x4c, // ldr  r4, [pc, #16]
        0x20, 0x60, // str  r0, [r4, #0]
        0x61, 0x61, // str  r1, [r4, #20]
        0xa2, 0x61, // str  r2, [r4, #24]
        0x02, 0x22, // movs r2, #2
        0x22, 0x61, // str  r2, [r4, #16]
        0x10, 0xbc, // pop  {r4}
        0x70, 0x47, // bx   lr
        0x00, 0x00,
    ]);
    rom[0x634..0x638].copy_from_slice(&FLASH_CTRL.to_le_bytes());

    // int get_sys_info(out, out_words, flags). Only `SYS_INFO_CHIP_INFO` is
    // answered: the flag word, then the package and the 64-bit device id.
    // The machine has one deterministic chip, so those are constants.
    #[rustfmt::skip]
    rom[0x680..0x6b0].copy_from_slice(&[
        0x04, 0x29, // cmp  r1, #4
        0x09, 0xdb, // blt  bad_size
        0x06, 0x4b, // ldr  r3, [pc, #24] ; 0x6a0
        0x03, 0x60, // str  r3, [r0]
        0x06, 0x4b, // ldr  r3, [pc, #24] ; 0x6a4
        0x43, 0x60, // str  r3, [r0, #4]
        0x06, 0x4b, // ldr  r3, [pc, #24] ; 0x6a8
        0x83, 0x60, // str  r3, [r0, #8]
        0x06, 0x4b, // ldr  r3, [pc, #24] ; 0x6ac
        0xc3, 0x60, // str  r3, [r0, #12]
        0x04, 0x20, // movs r0, #4
        0x70, 0x47, // bx   lr
        0x00, 0x20, // bad_size: movs r0, #0
        0x05, 0x38, // subs r0, #5  ; BOOTROM_ERROR_INVALID_ARG
        0x70, 0x47, // bx   lr
        0x00, 0x00,
        0x01, 0x00, 0x00, 0x00, // SYS_INFO_CHIP_INFO
        0x04, 0x00, 0x00, 0x00, // package id: RP2350A
        0x00, 0x00, 0x00, 0x00, // device id, low word
        0x00, 0x00, 0x00, 0x00, // device id, high word
    ]);
}

impl Memory {
    /// Normal memory — ROM, flash and SRAM — tolerates unaligned loads and
    /// stores on ARMv8-M. A peripheral register window does not.
    fn is_normal_memory(addr: u32) -> bool {
        (FLASH_BASE..0x2000_0000).contains(&addr)
            || (SRAM_BASE..SRAM_BASE + SRAM_SIZE as u32).contains(&addr)
            || (ROM_BASE..ROM_BASE + ROM_SIZE as u32).contains(&addr)
    }

    pub fn new() -> Self {
        let mut rom = vec![0; ROM_SIZE];
        install_bootrom(&mut rom);
        Memory {
            rom,
            flash: vec![0xff; FLASH_SIZE],
            sram: vec![0; SRAM_SIZE],
            periph: Peripherals::new(),
            flash_control: FlashControl::default(),
            active_core: 0,
        }
    }

    fn apply_flash_control(&mut self) {
        let control = self.flash_control;
        match control.op {
            1 => self.erase_flash_range(control.addr, control.count, control.block_size),
            2 => self.program_flash_range(control.addr, control.data, control.program_len),
            _ => {}
        }
    }

    fn flash_offset(addr: u32) -> usize {
        if (FLASH_BASE..FLASH_UNCACHED_BASE).contains(&addr) {
            (addr - FLASH_BASE) as usize
        } else if (FLASH_UNCACHED_BASE..XIP_MAINTENANCE_BASE).contains(&addr) {
            (addr - FLASH_UNCACHED_BASE) as usize
        } else if (XIP_UNTRANSLATED_BASE..0x2000_0000).contains(&addr) {
            (addr - XIP_UNTRANSLATED_BASE) as usize
        } else {
            addr as usize
        }
    }

    fn erase_flash_range(&mut self, addr: u32, count: u32, block_size: u32) {
        if count == 0 {
            return;
        }
        let block = if block_size == 0 {
            4096
        } else {
            block_size as usize
        };
        let start = Self::flash_offset(addr);
        if start >= self.flash.len() {
            return;
        }
        let first = start - start % block;
        let last = start.saturating_add(count as usize).min(self.flash.len());
        let end = last
            .div_ceil(block)
            .saturating_mul(block)
            .min(self.flash.len());
        if first >= end {
            return;
        }
        for sector in self.flash[first..end].chunks_mut(block) {
            sector.fill(0xff);
        }
    }

    fn program_flash_range(&mut self, addr: u32, data: u32, count: u32) {
        if count == 0 {
            return;
        }
        let start = Self::flash_offset(addr);
        if start >= self.flash.len() {
            return;
        }
        let end = start.saturating_add(count as usize).min(self.flash.len());
        if start >= end {
            return;
        }
        let bytes: Vec<u8> = (0..end - start)
            .map(|offset| self.flash_source_byte(data.wrapping_add(offset as u32)))
            .collect();
        for (slot, byte) in self.flash[start..end].iter_mut().zip(bytes) {
            *slot &= byte;
        }
    }

    fn flash_source_byte(&self, addr: u32) -> u8 {
        if (SRAM_BASE..SRAM_BASE + SRAM_SIZE as u32).contains(&addr) {
            self.sram[(addr - SRAM_BASE) as usize]
        } else if (FLASH_BASE..FLASH_BASE + FLASH_SIZE as u32).contains(&addr) {
            self.flash[(addr - FLASH_BASE) as usize]
        } else {
            0xff
        }
    }

    pub fn load_flash(&mut self, offset: usize, bytes: &[u8]) -> Result<(), String> {
        let end = offset
            .checked_add(bytes.len())
            .ok_or_else(|| "image offset overflows the flash".to_string())?;
        if end > self.flash.len() {
            return Err(format!(
                "image of {} bytes at {offset:#x} does not fit in {} bytes of flash",
                bytes.len(),
                self.flash.len()
            ));
        }
        self.flash[offset..end].copy_from_slice(bytes);
        Ok(())
    }

    /// Let the DMA engine move at most one element.
    pub fn service_dma(&mut self) {
        let mut dma = std::mem::take(&mut self.periph.dma);
        dma.service(self);
        self.periph.dma = dma;
    }

    /// The flash byte behind any XIP alias, or `0xff` past the end.
    fn flash_byte(&self, addr: u32) -> u8 {
        let offset = Self::flash_offset(addr);
        self.flash.get(offset).copied().unwrap_or(0xff)
    }

    /// The peripheral block an address belongs to, if any.
    pub fn block(addr: u32) -> Option<Block> {
        let table: &[(u32, Block)] = &[
            (SYSINFO, Block::Sysinfo),
            (SYSCFG, Block::Syscfg),
            (CLOCKS, Block::Clocks),
            (PSM, Block::Psm),
            (RESETS, Block::Resets),
            (IO_BANK0, Block::IoBank0),
            (IO_QSPI, Block::IoQspi),
            (PADS_BANK0, Block::PadsBank0),
            (PADS_QSPI, Block::PadsQspi),
            (XOSC, Block::Xosc),
            (PLL_SYS, Block::PllSys),
            (PLL_USB, Block::PllUsb),
            (ACCESSCTRL, Block::AccessCtrl),
            (BUSCTRL, Block::BusCtrl),
            (UART0, Block::Uart0),
            (UART1, Block::Uart1),
            (SPI0, Block::Spi0),
            (SPI1, Block::Spi1),
            (I2C0, Block::I2c0),
            (I2C1, Block::I2c1),
            (ADC, Block::Adc),
            (PWM, Block::Pwm),
            (TIMER0, Block::Timer0),
            (TIMER1, Block::Timer1),
            (HSTX_CTRL, Block::HstxCtrl),
            (XIP_CTRL, Block::XipCtrl),
            (XIP_QMI, Block::XipQmi),
            (WATCHDOG, Block::Watchdog),
            (BOOTRAM, Block::Bootram),
            (ROSC, Block::Rosc),
            (TRNG, Block::Trng),
            (SHA256, Block::Sha256),
            (POWMAN, Block::Powman),
            (TICKS, Block::Ticks),
            (OTP, Block::Otp),
            (CORESIGHT, Block::Coresight),
            (TBMAN, Block::Tbman),
            (DMA, Block::Dma),
            (USBCTRL, Block::UsbCtrl),
            (PIO0, Block::Pio0),
            (PIO1, Block::Pio1),
            (PIO2, Block::Pio2),
        ];
        // The XIP control and QMI windows are APB blocks at their own bases.
        table
            .iter()
            .find(|(base, _)| addr >= *base && addr < *base + 0x4000)
            .map(|(_, block)| *block)
    }

    /// The system control space holds the NVIC, SysTick and SCB, and appears
    /// at `0xe000_e000` (secure) and `0xe002_e000` (non-secure) within the
    /// private peripheral bus. The rest of the PPB window belongs to the
    /// external debug block, which the bus answers with zeroes.
    fn ppb_for(&mut self, addr: u32) -> Option<(&mut litz_rp::peripherals::Ppb, u32)> {
        let offset = if (SCS_BASE..SCS_BASE + 0x1000).contains(&addr) {
            addr - SCS_BASE
        } else if (SCS_NONSEC_BASE..SCS_NONSEC_BASE + 0x1000).contains(&addr) {
            addr - SCS_NONSEC_BASE
        } else {
            return None;
        };
        let ppb = if self.active_core == 1 {
            &mut self.periph.ppb1
        } else {
            &mut self.periph.ppb
        };
        Some((ppb, offset))
    }

    fn read_word(&mut self, addr: u32) -> Result<u32, Fault> {
        if (FLASH_BASE..0x2000_0000).contains(&addr) && addr >= FLASH_BASE {
            let offset = Self::flash_offset(addr) & !3;
            let byte = |index: usize| self.flash.get(offset + index).copied().unwrap_or(0xff);
            return Ok(u32::from_le_bytes([byte(0), byte(1), byte(2), byte(3)]));
        }
        if (SRAM_BASE..SRAM_BASE + SRAM_SIZE as u32).contains(&addr) {
            let offset = (addr - SRAM_BASE) as usize & !3;
            return Ok(u32::from_le_bytes([
                self.sram[offset],
                self.sram[offset + 1],
                self.sram[offset + 2],
                self.sram[offset + 3],
            ]));
        }
        if (ROM_BASE..ROM_BASE + ROM_SIZE as u32).contains(&addr) {
            let offset = (addr - ROM_BASE) as usize & !3;
            return Ok(u32::from_le_bytes([
                self.rom[offset],
                self.rom[offset + 1],
                self.rom[offset + 2],
                self.rom[offset + 3],
            ]));
        }
        if (SIO_BASE..SIO_BASE + 0x1000).contains(&addr)
            || (SIO_NONSEC_BASE..SIO_NONSEC_BASE + 0x1000).contains(&addr)
        {
            let offset = addr
                - if addr >= SIO_NONSEC_BASE {
                    SIO_NONSEC_BASE
                } else {
                    SIO_BASE
                };
            let core = usize::from(self.active_core);
            if crate::peripherals::clint::Clint::contains(offset) {
                return Ok(self.periph.clint.read(offset, core));
            }
            return Ok(self.periph.sio.read(offset, core));
        }
        if let Some((ppb, offset)) = self.ppb_for(addr) {
            return Ok(ppb.read(offset));
        }
        // The external private peripheral bus (ITM, DWT, the trace unit).
        if (0xe008_0000..0xe010_0000).contains(&addr) {
            return Ok(0);
        }
        if (USB_DPRAM..USB_DPRAM + 0x1000).contains(&addr) {
            return Ok(self.periph.usb.read_dpram_word(addr - USB_DPRAM));
        }
        if (OTP_DATA..OTP_DATA + 0x4000).contains(&addr) {
            return Ok(self.periph.otp.word(addr - OTP_DATA));
        }
        if (HSTX_FIFO..HSTX_FIFO + 0x1000).contains(&addr) {
            return Ok(0);
        }
        if (XIP_AUX..XIP_AUX + 0x1000).contains(&addr) || (0x5070_0000..0x5070_1000).contains(&addr)
        {
            return Ok(0);
        }
        if (FLASH_CTRL..FLASH_CTRL + 0x1000).contains(&addr) {
            let control = &self.flash_control;
            return Ok(match addr - FLASH_CTRL {
                0 => control.addr,
                4 => control.count,
                8 => control.block_size,
                12 => control.erase_cmd,
                16 => control.op,
                20 => control.data,
                24 => control.program_len,
                _ => 0,
            });
        }
        if let Some(block) = Memory::block(addr) {
            return Ok(self.periph.block_read(block, addr & 0x3fff));
        }
        Err(Fault::Bus { addr, write: false })
    }

    fn write_word(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
        // A write to the maintenance window invalidates a cache line; the
        // model has no cache, so the write is absorbed. Firmware walks the
        // 2048 lines of the 16 KiB cache this way after erasing flash.
        if (XIP_MAINTENANCE_BASE..XIP_UNTRANSLATED_BASE).contains(&addr) {
            return Ok(());
        }
        if (SRAM_BASE..SRAM_BASE + SRAM_SIZE as u32).contains(&addr) {
            let offset = (addr - SRAM_BASE) as usize & !3;
            self.sram[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
            return Ok(());
        }
        if (SIO_BASE..SIO_BASE + 0x1000).contains(&addr)
            || (SIO_NONSEC_BASE..SIO_NONSEC_BASE + 0x1000).contains(&addr)
        {
            let offset = addr
                - if addr >= SIO_NONSEC_BASE {
                    SIO_NONSEC_BASE
                } else {
                    SIO_BASE
                };
            let core = usize::from(self.active_core);
            if crate::peripherals::clint::Clint::contains(offset) {
                self.periph.clint.write(offset, value, core);
                return Ok(());
            }
            self.periph.sio.write(offset, value, core);
            return Ok(());
        }
        if let Some((ppb, offset)) = self.ppb_for(addr) {
            ppb.write(offset, value);
            return Ok(());
        }
        if (0xe008_0000..0xe010_0000).contains(&addr) {
            return Ok(());
        }
        if (USB_DPRAM..USB_DPRAM + 0x1000).contains(&addr) {
            self.periph.usb.write_dpram_word(addr - USB_DPRAM, value);
            return Ok(());
        }
        if (HSTX_FIFO..HSTX_FIFO + 0x1000).contains(&addr) {
            self.periph.hstx.push(value);
            return Ok(());
        }
        if (XIP_AUX..XIP_AUX + 0x1000).contains(&addr) || (0x5070_0000..0x5070_1000).contains(&addr)
        {
            return Ok(());
        }
        if (FLASH_CTRL..FLASH_CTRL + 0x1000).contains(&addr) {
            match addr - FLASH_CTRL {
                0 => self.flash_control.addr = value,
                4 => self.flash_control.count = value,
                8 => self.flash_control.block_size = value,
                12 => self.flash_control.erase_cmd = value,
                16 => {
                    self.flash_control.op = value;
                    self.apply_flash_control();
                }
                20 => self.flash_control.data = value,
                24 => self.flash_control.program_len = value,
                _ => {}
            }
            return Ok(());
        }
        if let Some(block) = Memory::block(addr) {
            self.periph.block_write(block, addr & 0x3fff, value);
            return Ok(());
        }
        Err(Fault::Bus { addr, write: true })
    }
}

/// Every block the address decoder knows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Block {
    Sysinfo,
    Syscfg,
    Clocks,
    Psm,
    Resets,
    IoBank0,
    IoQspi,
    PadsBank0,
    PadsQspi,
    Xosc,
    PllSys,
    PllUsb,
    AccessCtrl,
    BusCtrl,
    Uart0,
    Uart1,
    Spi0,
    Spi1,
    I2c0,
    I2c1,
    Adc,
    Pwm,
    Timer0,
    Timer1,
    HstxCtrl,
    XipCtrl,
    XipQmi,
    Watchdog,
    Bootram,
    Rosc,
    Trng,
    Sha256,
    Powman,
    Ticks,
    Otp,
    Coresight,
    Tbman,
    Dma,
    UsbCtrl,
    Pio0,
    Pio1,
    Pio2,
}

impl Bus for Memory {
    fn read8(&mut self, addr: u32) -> Result<u32, Fault> {
        if (FLASH_BASE..0x2000_0000).contains(&addr) && addr >= FLASH_BASE {
            return Ok(u32::from(self.flash_byte(addr)));
        }
        let word = self.read_word(addr & !3)?;
        Ok((word >> ((addr & 3) * 8)) & 0xff)
    }

    fn read16(&mut self, addr: u32) -> Result<u32, Fault> {
        if addr & 1 != 0 {
            // Normal memory tolerates unaligned halfword loads on ARMv8-M;
            // peripheral registers do not.
            if !Self::is_normal_memory(addr) {
                return Err(Fault::Bus { addr, write: false });
            }
            let low = self.read8(addr)?;
            let high = self.read8(addr.wrapping_add(1))?;
            return Ok(low | (high << 8));
        }
        if (FLASH_BASE..0x2000_0000).contains(&addr) && addr >= FLASH_BASE {
            let low = u32::from(self.flash_byte(addr));
            let high = u32::from(self.flash_byte(addr.wrapping_add(1)));
            return Ok(low | (high << 8));
        }
        let word = self.read_word(addr & !3)?;
        Ok((word >> ((addr & 2) * 8)) & 0xffff)
    }

    fn read32(&mut self, addr: u32) -> Result<u32, Fault> {
        if addr & 3 != 0 {
            if !Self::is_normal_memory(addr) {
                return Err(Fault::Bus { addr, write: false });
            }
            let mut value = 0u32;
            for index in 0..4 {
                value |= self.read8(addr.wrapping_add(index))? << (index * 8);
            }
            return Ok(value);
        }
        self.read_word(addr)
    }

    fn write8(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
        let shift = (addr & 3) * 8;
        if (SRAM_BASE..SRAM_BASE + SRAM_SIZE as u32).contains(&addr) {
            self.sram[(addr - SRAM_BASE) as usize] = value as u8;
            return Ok(());
        }
        let word = self.read_word(addr & !3)?;
        let word = (word & !(0xff << shift)) | ((value & 0xff) << shift);
        self.write_word(addr & !3, word)
    }

    fn write16(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
        if addr & 1 != 0 {
            if !Self::is_normal_memory(addr) {
                return Err(Fault::Bus { addr, write: true });
            }
            self.write8(addr, value & 0xff)?;
            self.write8(addr.wrapping_add(1), value >> 8)?;
            return Ok(());
        }
        let shift = (addr & 2) * 8;
        let word = self.read_word(addr & !3)?;
        let word = (word & !(0xffff << shift)) | ((value & 0xffff) << shift);
        self.write_word(addr & !3, word)
    }

    fn write32(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
        if addr & 3 != 0 {
            if !Self::is_normal_memory(addr) {
                return Err(Fault::Bus { addr, write: true });
            }
            for index in 0..4 {
                self.write8(addr.wrapping_add(index), (value >> (index * 8)) & 0xff)?;
            }
            return Ok(());
        }
        self.write_word(addr, value)
    }
}

impl litz_rp::peripherals::dma::DmaBus for Memory {
    fn dma_read(&mut self, addr: u32, size: litz_rp::peripherals::dma::Size) -> Option<u32> {
        use litz_rp::peripherals::dma::Size;
        let word = self.read_word(addr & !3).ok()?;
        Some(match size {
            Size::Byte => (word >> ((addr & 3) * 8)) & 0xff,
            Size::Half => (word >> ((addr & 2) * 8)) & 0xffff,
            Size::Word => word,
        })
    }

    fn dma_write(&mut self, addr: u32, value: u32, size: litz_rp::peripherals::dma::Size) -> bool {
        use litz_rp::peripherals::dma::Size;
        let result = match size {
            Size::Byte => <Self as Bus>::write8(self, addr, value),
            Size::Half => <Self as Bus>::write16(self, addr, value),
            Size::Word => <Self as Bus>::write32(self, addr, value),
        };
        result.is_ok()
    }

    fn dreq_ready(&mut self, sel: u32) -> bool {
        self.periph.dreq_ready(sel)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use litz_rp::peripherals::dma::ctrl as dma_ctrl;

    #[test]
    fn dma_copies_between_sram_buffers() {
        let mut mem = Memory::new();
        let source = SRAM_BASE;
        let destination = SRAM_BASE + 0x100;
        for index in 0..4 {
            mem.write_word(source + index * 4, 0x1000 + index).unwrap();
        }
        mem.periph.dma.write(0x00, source);
        mem.periph.dma.write(0x04, destination);
        mem.periph.dma.write(
            0x0c,
            dma_ctrl::EN
                | dma_ctrl::INCR_READ
                | dma_ctrl::INCR_WRITE
                | (2 << dma_ctrl::DATA_SIZE_SHIFT),
        );
        mem.periph.dma.write(0x08, 4);
        for _ in 0..4 {
            mem.service_dma();
        }
        for index in 0..4 {
            assert_eq!(
                mem.read_word(destination + index * 4).unwrap(),
                0x1000 + index
            );
        }
    }

    #[test]
    fn the_flash_is_visible_through_every_xip_alias() {
        let mut mem = Memory::new();
        mem.load_flash(0x100, &[0x12, 0x34, 0x56, 0x78]).unwrap();
        assert_eq!(mem.read32(FLASH_BASE + 0x100).unwrap(), 0x7856_3412);
        assert_eq!(
            mem.read32(FLASH_UNCACHED_BASE + 0x100).unwrap(),
            0x7856_3412
        );
        assert_eq!(mem.read32(0x1c00_0100).unwrap(), 0x7856_3412);
        assert_eq!(mem.read8(FLASH_BASE + 0x102).unwrap(), 0x56);
        // Past the array the bus returns erased flash, not a fault.
        assert_eq!(mem.read8(FLASH_BASE + FLASH_SIZE as u32).unwrap(), 0xff);
    }

    #[test]
    fn the_maintenance_window_absorbs_cache_flushes() {
        let mut mem = Memory::new();
        mem.load_flash(0x100, &[0x12, 0x34, 0x56, 0x78]).unwrap();
        // The flush walks one address per 8-byte line, over a 16 KiB span at
        // the top of the window, and must not land on the flash array.
        for line in 0..2048u32 {
            mem.write8(XIP_MAINTENANCE_BASE + 0x3ffc000 + line * 8, 0)
                .unwrap();
        }
        assert_eq!(mem.read32(FLASH_BASE + 0x100).unwrap(), 0x7856_3412);
    }

    #[test]
    fn the_flash_helpers_erase_and_program() {
        let mut mem = Memory::new();
        mem.load_flash(0x1000, &[0x12; 0x1200]).unwrap();
        mem.write_word(FLASH_CTRL, FLASH_BASE + 0x1000).unwrap();
        mem.write_word(FLASH_CTRL + 4, 4096).unwrap();
        mem.write_word(FLASH_CTRL + 8, 4096).unwrap();
        mem.write_word(FLASH_CTRL + 16, 1).unwrap();
        assert!(mem.flash[0x1000..0x2000].iter().all(|byte| *byte == 0xff));
        assert_eq!(mem.flash[0x2000], 0x12);

        mem.sram[0x400..0x500].fill(0xf0);
        mem.write_word(FLASH_CTRL, FLASH_BASE + 0x3000).unwrap();
        mem.write_word(FLASH_CTRL + 20, SRAM_BASE + 0x400).unwrap();
        mem.write_word(FLASH_CTRL + 24, 256).unwrap();
        mem.write_word(FLASH_CTRL + 16, 2).unwrap();
        assert_eq!(mem.flash[0x3000], 0xf0);
        assert_eq!(mem.flash[0x30ff], 0xf0);
    }

    #[test]
    fn the_entire_sram_is_addressable() {
        let mut mem = Memory::new();
        let last = SRAM_BASE + SRAM_SIZE as u32 - 4;
        mem.write_word(last, 0xdead_beef).unwrap();
        assert_eq!(mem.read_word(last).unwrap(), 0xdead_beef);
        assert!(mem.read_word(SRAM_BASE + SRAM_SIZE as u32).is_err());
    }

    #[test]
    fn both_sio_windows_reach_the_same_block() {
        let mut mem = Memory::new();
        for addr in [SIO_BASE, SIO_NONSEC_BASE] {
            mem.write32(addr + 0x18, 1 << 3).unwrap();
            assert_eq!(mem.periph.sio.out & (1 << 3), 1 << 3);
        }
    }

    #[test]
    fn the_scs_is_reachable_through_both_security_aliases() {
        let mut mem = Memory::new();
        mem.write32(SCS_BASE + 0xd08, 0x2000_0000).unwrap();
        assert_eq!(mem.read32(SCS_NONSEC_BASE + 0xd08).unwrap(), 0x2000_0000);
        mem.write32(SCS_NONSEC_BASE + 0xd08, 0x1000_0000).unwrap();
        assert_eq!(mem.read32(SCS_BASE + 0xd08).unwrap(), 0x1000_0000);
        // The external debug block answers with zeroes instead of faulting, so
        // a firmware probe of it does not stop the boot.
        assert_eq!(mem.read32(0xe008_0000).unwrap(), 0);
    }

    #[test]
    fn the_qspi_pads_report_chip_select_idle_high() {
        // Firmware waits for `GPIO_QSPI_SS_STATUS[9]` (the output level on the
        // chip-select pad) before it reprograms the QMI timing.
        let mut mem = Memory::new();
        assert_eq!(mem.read32(IO_QSPI + 0x18).unwrap(), 1 << 9);
        assert_eq!(mem.read32(IO_QSPI).unwrap(), 0);
    }

    #[test]
    fn the_rom_answers_the_get_sys_info_lookup() {
        let mut mem = Memory::new();
        let table = mem.read16(ROM_BASE + 0x14).unwrap() as usize;
        let mut at = table;
        let entry = loop {
            let code = mem.read16(ROM_BASE + at as u32).unwrap();
            assert_ne!(code, 0, "the table has no get_sys_info entry");
            if code == 0x5347 {
                break mem.read16(ROM_BASE + at as u32 + 4).unwrap() as usize;
            }
            at += 6;
        };

        // Call it the way firmware does: a four-word buffer and the
        // `SYS_INFO_CHIP_INFO` flag.
        let mut core = crate::cpu::Core::new();
        core.r[0] = SRAM_BASE;
        core.r[1] = 4;
        core.r[2] = 1;
        core.r[14] = 0x2000_0500;
        core.r[15] = entry as u32 & !1;
        for _ in 0..32 {
            if core.r[15] == 0x2000_0500 {
                break;
            }
            core.step(&mut mem).unwrap();
        }
        assert_eq!(core.r[0], 4);
        assert_eq!(mem.read_word(SRAM_BASE).unwrap(), 1);
        assert_eq!(mem.read_word(SRAM_BASE + 4).unwrap(), 4);
    }
}
