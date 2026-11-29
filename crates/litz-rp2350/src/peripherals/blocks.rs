//! The RP2350 blocks that have no RP2040 counterpart.
//!
//! Most of them are register storage with the status bits firmware polls
//! synthesised: a PLL locks, an oscillator is stable, the OTP controller is
//! ready. Three carry real behaviour: the TRNG returns deterministic
//! pseudo-random words, the SHA-256 block digests the words written to it,
//! and BOOTRAM and the OTP array hold the bytes written to them.

use litz_rp::peripherals::{RegisterFile, WriteMode};

/// SYSINFO: the chip identifies itself as an RP2350A in a QFN-60 package.
#[derive(Debug, Default)]
pub struct Sysinfo;

impl Sysinfo {
    pub fn read(&self, off: u32) -> u32 {
        match off {
            0x00 => 0x3000_4927,
            // QFN-60, which is what the Pico 2 carries.
            0x04 => 1,
            0x08 => 0,
            0x14 => 0x5a09_d5a2,
            _ => 0,
        }
    }
}

/// SYSCFG, ACCESSCTRL and BUSCTRL: configuration registers with no modelled
/// effect.
#[derive(Debug)]
pub struct Storage(RegisterFile);

impl Default for Storage {
    fn default() -> Self {
        Self::new(0x1000 / 4)
    }
}

impl Storage {
    pub fn new(words: usize) -> Self {
        Storage(RegisterFile::new(words))
    }

    pub fn read(&mut self, off: u32) -> u32 {
        self.0.read(off)
    }

    pub fn write(&mut self, off: u32, value: u32) {
        self.0.write(off, value);
    }
}

/// PSM: `DONE` (0x0c) reports every power domain up.
#[derive(Debug)]
pub struct Psm(RegisterFile);

impl Default for Psm {
    fn default() -> Self {
        Self::new()
    }
}

impl Psm {
    pub fn new() -> Self {
        Psm(RegisterFile::new(0x100 / 4))
    }

    pub fn read(&mut self, off: u32) -> u32 {
        if off == 0x0c {
            0xffff_ffff
        } else {
            self.0.read(off)
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        if off != 0x0c {
            self.0.write(off, value);
        }
    }
}

/// XOSC: stable as soon as its enable bit is set.
#[derive(Debug)]
pub struct Xosc(RegisterFile);

impl Default for Xosc {
    fn default() -> Self {
        Self::new()
    }
}

impl Xosc {
    pub fn new() -> Self {
        Xosc(RegisterFile::new(0x100 / 4))
    }

    pub fn read(&mut self, off: u32) -> u32 {
        let ctrl = self.0.read(0x00);
        let value = self.0.read(off);
        // STATUS (0x04): STABLE and ENABLED follow the enable bit.
        if off == 0x04 {
            if ctrl & (1 << 12) != 0 {
                value | (1 << 31) | (1 << 12)
            } else {
                value
            }
        } else {
            value
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        self.0.write(off, value);
    }
}

/// One PLL: `CS.LOCK` is set and `CS.BYPASS` follows the power-down bit.
#[derive(Debug)]
pub struct Pll(RegisterFile);

impl Default for Pll {
    fn default() -> Self {
        Self::new()
    }
}

impl Pll {
    pub fn new() -> Self {
        Pll(RegisterFile::new(0x100 / 4))
    }

    pub fn read(&mut self, off: u32) -> u32 {
        let value = self.0.read(off);
        if off == 0x00 {
            let powered_down = self.0.read(0x04) & 1 != 0;
            let bypass = if powered_down { 1 << 8 } else { 0 };
            value | (1 << 31) | bypass
        } else {
            value
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        self.0.write(off, value);
    }
}

/// ROSC: `STATUS` reports the oscillator running and stable.
#[derive(Debug)]
pub struct Rosc(RegisterFile);

impl Default for Rosc {
    fn default() -> Self {
        Self::new()
    }
}

impl Rosc {
    pub fn new() -> Self {
        Rosc(RegisterFile::new(0x100 / 4))
    }

    pub fn read(&mut self, off: u32) -> u32 {
        let value = self.0.read(off);
        if off == 0x1c {
            value | (1 << 31) | (1 << 12)
        } else if off == 0x20 {
            // RANDOMBIT: the low bit of a deterministic generator.
            1
        } else {
            value
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        self.0.write(off, value);
    }
}

/// TBMAN: the platform register says silicon (0), not FPGA.
#[derive(Debug)]
pub struct Tbman(RegisterFile);

impl Default for Tbman {
    fn default() -> Self {
        Self::new()
    }
}

impl Tbman {
    pub fn new() -> Self {
        Tbman(RegisterFile::new(0x100 / 4))
    }

    pub fn read(&mut self, off: u32) -> u32 {
        self.0.read(off)
    }

    pub fn write(&mut self, off: u32, value: u32) {
        self.0.write(off, value);
    }
}

/// XIP_QMI: the QSPI memory interface. The model reads flash directly, so the
/// interface is storage with a ready status.
#[derive(Debug)]
pub struct XipQmi(RegisterFile);

impl Default for XipQmi {
    fn default() -> Self {
        Self::new()
    }
}

impl XipQmi {
    pub fn new() -> Self {
        XipQmi(RegisterFile::new(0x1000 / 4))
    }

    pub fn read(&mut self, off: u32) -> u32 {
        // M0_STATUS: TX/RX FIFOs empty and the interface idle.
        match off {
            0x18 => 0x0000_0005,
            0x1c => 0x0000_0005,
            _ => self.0.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        self.0.write(off, value);
    }
}

/// BOOTRAM: 4 KiB of SRAM the boot path can use before the main SRAM is up.
///
/// The block carries three kinds of register past the RAM: two write-once
/// words and eight hardware boot locks. Reading a lock register is the
/// acquire operation — it answers 1 and takes the lock, or 0 when another
/// owner already has it — which is why the counters live here rather than in
/// the byte array.
#[derive(Debug)]
pub struct Bootram {
    bytes: Vec<u8>,
    write_once: [u32; 2],
    locks: [bool; 8],
}

const WRITE_ONCE0: u32 = 0x800;
const WRITE_ONCE1: u32 = 0x804;
const BOOTLOCK_STAT: u32 = 0x808;
const BOOTLOCK0: u32 = 0x80c;
const BOOT_LOCKS: u32 = 8;

impl Default for Bootram {
    fn default() -> Self {
        Self::new()
    }
}

impl Bootram {
    pub fn new() -> Self {
        Bootram {
            bytes: vec![0; 0x1000],
            write_once: [0; 2],
            locks: [false; 8],
        }
    }

    fn lock_index(at: u32) -> Option<usize> {
        (BOOTLOCK0..BOOTLOCK0 + 4 * BOOT_LOCKS)
            .contains(&at)
            .then(|| ((at - BOOTLOCK0) / 4) as usize)
    }

    pub fn read_word(&mut self, off: u32) -> u32 {
        let at = off & !3;
        match at {
            WRITE_ONCE0 => return self.write_once[0],
            WRITE_ONCE1 => return self.write_once[1],
            BOOTLOCK_STAT => {
                let mut held = 0;
                for (index, taken) in self.locks.iter().enumerate() {
                    if *taken {
                        held |= 1 << index;
                    }
                }
                return held;
            }
            _ => {}
        }
        if let Some(index) = Self::lock_index(at) {
            if self.locks[index] {
                return 0;
            }
            self.locks[index] = true;
            return 1;
        }
        let at = at as usize;
        let mut word = [0u8; 4];
        for (index, slot) in word.iter_mut().enumerate() {
            *slot = self.bytes.get(at + index).copied().unwrap_or(0);
        }
        u32::from_le_bytes(word)
    }

    pub fn write_word(&mut self, off: u32, value: u32) {
        let at = off & !3;
        match at {
            // A write-once register keeps the first value written to it.
            WRITE_ONCE0 | WRITE_ONCE1 => {
                let index = ((at - WRITE_ONCE0) / 4) as usize;
                if self.write_once[index] == 0 {
                    self.write_once[index] = value;
                }
                return;
            }
            BOOTLOCK_STAT => return,
            _ => {}
        }
        if let Some(index) = Self::lock_index(at) {
            if value == 0 {
                self.locks[index] = false;
            }
            return;
        }
        let at = at as usize;
        for (index, byte) in value.to_le_bytes().iter().enumerate() {
            if let Some(slot) = self.bytes.get_mut(at + index) {
                *slot = *byte;
            }
        }
    }
}

/// The OTP array and its controller.
///
/// The array starts erased; the controller answers every read with the word
/// at `ADDR` and reports `DONE`/`VREADY` so a polling firmware moves on.
#[derive(Debug)]
pub struct Otp {
    bytes: Vec<u8>,
    addr: u32,
    wdata: u32,
    rdata: u32,
    /// `ARCHSEL`: bit 0 selects core 0's architecture (0 Arm, 1 RISC-V) and
    /// bit 1 selects core 1's. Reset selects Arm for both.
    archsel: u32,
    ctrl: RegisterFile,
}

impl Default for Otp {
    fn default() -> Self {
        Self::new()
    }
}

impl Otp {
    pub fn new() -> Self {
        Otp {
            bytes: vec![0; 0x4000],
            addr: 0,
            wdata: 0,
            rdata: 0,
            archsel: 0,
            ctrl: RegisterFile::new(0x100 / 4),
        }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            0x08 => self.addr,
            0x0c => self.wdata,
            0x10 => self.rdata,
            // STATUS: DONE (bit 12) and VREADY (bit 13), with the error flags
            // clear.
            0x14 => (1 << 12) | (1 << 13),
            0x18..=0x24 => 0,
            // ARCHSEL and the status word the cores sample: both sockets see
            // the same two bits in this model.
            0x158 => self.archsel & 0x3,
            0x15c => self.archsel & 0x3,
            _ => self.ctrl.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        match off {
            0x08 => self.addr = value & 0x1fff,
            0x0c => {
                self.wdata = value;
                let at = (self.addr as usize) * 2;
                if let Some(slot) = self.bytes.get_mut(at) {
                    *slot = value as u8;
                }
                if let Some(slot) = self.bytes.get_mut(at + 1) {
                    *slot = (value >> 8) as u8;
                }
            }
            0x10 => {
                self.rdata = value;
                let at = (self.addr as usize) * 2;
                self.rdata = u32::from(self.bytes.get(at).copied().unwrap_or(0))
                    | (u32::from(self.bytes.get(at + 1).copied().unwrap_or(0)) << 8);
            }
            0x14 => {}
            0x158 => self.archsel = value & 0x3,
            0x15c => {}
            _ => self.ctrl.write(off, value),
        }
    }

    /// The architecture the two sockets sample at the next warm reset.
    pub fn archsel(&self) -> u32 {
        self.archsel & 0x3
    }

    pub fn set_archsel(&mut self, riscv: bool) {
        self.archsel = if riscv { 0x3 } else { 0 };
    }

    /// The word at `addr`, for the data windows.
    pub fn word(&self, addr: u32) -> u32 {
        let at = (addr as usize) & !3;
        let mut word = [0u8; 4];
        for (index, slot) in word.iter_mut().enumerate() {
            *slot = self.bytes.get(at + index).copied().unwrap_or(0);
        }
        u32::from_le_bytes(word)
    }
}

/// POWMAN: the power manager and its always-on timer.
#[derive(Debug)]
pub struct Powman(RegisterFile);

impl Default for Powman {
    fn default() -> Self {
        Self::new()
    }
}

impl Powman {
    pub fn new() -> Self {
        Powman(RegisterFile::new(0x1000 / 4))
    }

    pub fn read(&mut self, off: u32) -> u32 {
        self.0.read(off)
    }

    pub fn write(&mut self, off: u32, value: u32) {
        self.0.write(off, value);
    }
}

/// HSTX_CTRL: the high-speed serialiser's control registers and FIFO.
#[derive(Debug)]
pub struct Hstx {
    regs: RegisterFile,
    fifo: Vec<u32>,
}

impl Default for Hstx {
    fn default() -> Self {
        Self::new()
    }
}

impl Hstx {
    pub fn new() -> Self {
        Hstx {
            regs: RegisterFile::new(0x1000 / 4),
            fifo: Vec::new(),
        }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        // FIFO_STATUS (0x80): the number of words waiting.
        if off == 0x80 {
            return self.fifo.len() as u32;
        }
        self.regs.read(off)
    }

    pub fn write(&mut self, off: u32, value: u32) {
        self.regs.write(off, value);
    }

    /// One word written to the FIFO window.
    pub fn push(&mut self, value: u32) {
        if self.fifo.len() < 16 {
            self.fifo.push(value);
        }
    }
}

/// The true random number generator.
///
/// It is deterministic on purpose: the same firmware run twice produces the
/// same bytes, which is what makes a Litz run reproducible. The generator is
/// a 64-bit xorshift whose state advances on every word a firmware reads, so
/// consecutive reads differ the way a real source's words would.
#[derive(Debug)]
pub struct Trng {
    state: u64,
    enabled: bool,
    regs: RegisterFile,
}

impl Default for Trng {
    fn default() -> Self {
        Self::new()
    }
}

impl Trng {
    pub fn new() -> Self {
        Trng {
            state: 0x853c_49e6_748f_ea9b,
            enabled: true,
            regs: RegisterFile::new(0x200 / 4),
        }
    }

    fn next_word(&mut self) -> u32 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        (x >> 32) as u32
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            // RNG_ISR and RNG_VALID: EHR_VALID and VALID while the source runs.
            0x104 | 0x110 => {
                if self.enabled {
                    (1 << 0) | (1 << 1) | (1 << 2) | (1 << 3)
                } else {
                    0
                }
            }
            // The eight EHR data words.
            0x114..=0x130 => self.next_word(),
            _ => self.regs.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        if off == 0x134 {
            self.enabled = value & 1 != 0;
        }
        self.regs.write(off, value);
    }

    /// The stored control word, without the side effect a data read has.
    pub fn raw(&self, off: u32) -> u32 {
        self.regs.read(off)
    }

    /// Apply an alias window against the stored registers. Folding a write
    /// through a data read would advance the generator.
    pub fn write_mode(&mut self, off: u32, value: u32, mode: WriteMode) {
        let current = self.raw(off);
        let value = match mode {
            WriteMode::Normal => value,
            WriteMode::Set => current | value,
            WriteMode::Clear => current & !value,
            WriteMode::Xor => current ^ value,
        };
        self.write(off, value);
    }
}

/// SHA-256, the accelerator: words written to `WDATA` form a message and
/// `SUM0` through `SUM7` read the digest.
#[derive(Debug)]
pub struct Sha256 {
    message: Vec<u8>,
    csr: u32,
    size: u32,
    regs: RegisterFile,
    cached: Option<[u32; 8]>,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub fn new() -> Self {
        Sha256 {
            message: Vec::new(),
            csr: 0,
            size: 0,
            regs: RegisterFile::new(0x100 / 4),
            cached: None,
        }
    }

    pub fn read(&mut self, off: u32) -> u32 {
        match off {
            0x00 => self.csr,
            0x04 => 0,
            0x08 => self.size,
            0x0c..=0x28 => {
                let index = ((off - 0x0c) / 4) as usize;
                let digest = *self
                    .cached
                    .get_or_insert_with(|| sha256_digest(&self.message));
                digest.get(index).copied().unwrap_or(0)
            }
            _ => self.regs.read(off),
        }
    }

    pub fn write(&mut self, off: u32, value: u32) {
        match off {
            0x00 => {
                self.csr = value;
                // START (bit 0) resets the block for the next message.
                if value & 1 != 0 {
                    self.message.clear();
                    self.size = 0;
                    self.cached = None;
                }
            }
            0x04 => {
                self.message.extend_from_slice(&value.to_le_bytes());
                self.size = self.message.len() as u32;
                self.cached = None;
            }
            0x08 => self.size = value,
            _ => self.regs.write(off, value),
        }
    }
}

/// The FIPS 180-4 SHA-256 digest of `message`.
pub fn sha256_digest(message: &[u8]) -> [u32; 8] {
    const K: [u32; 64] = [
        0x428a_2f98,
        0x7137_4491,
        0xb5c0_fbcf,
        0xe9b5_dba5,
        0x3956_c25b,
        0x59f1_11f1,
        0x923f_82a4,
        0xab1c_5ed5,
        0xd807_aa98,
        0x1283_5b01,
        0x2431_85be,
        0x550c_7dc3,
        0x72be_5d74,
        0x80de_b1fe,
        0x9bdc_06a7,
        0xc19b_f174,
        0xe49b_69c1,
        0xefbe_4786,
        0x0fc1_9dc6,
        0x240c_a1cc,
        0x2de9_2c6f,
        0x4a74_84aa,
        0x5cb0_a9dc,
        0x76f9_88da,
        0x983e_5152,
        0xa831_c66d,
        0xb003_27c8,
        0xbf59_7fc7,
        0xc6e0_0bf3,
        0xd5a7_9147,
        0x06ca_6351,
        0x1429_2967,
        0x27b7_0a85,
        0x2e1b_2138,
        0x4d2c_6dfc,
        0x5338_0d13,
        0x650a_7354,
        0x766a_0abb,
        0x81c2_c92e,
        0x9272_2c85,
        0xa2bf_e8a1,
        0xa81a_664b,
        0xc24b_8b70,
        0xc76c_51a3,
        0xd192_e819,
        0xd699_0624,
        0xf40e_3585,
        0x106a_a070,
        0x19a4_c116,
        0x1e37_6c08,
        0x2748_774c,
        0x34b0_bcb5,
        0x391c_0cb3,
        0x4ed8_aa4a,
        0x5b9c_ca4f,
        0x682e_6ff3,
        0x748f_82ee,
        0x78a5_636f,
        0x84c8_7814,
        0x8cc7_0208,
        0x90be_fffa,
        0xa450_6ceb,
        0xbef9_a3f7,
        0xc671_78f2,
    ];
    let mut h: [u32; 8] = [
        0x6a09_e667,
        0xbb67_ae85,
        0x3c6e_f372,
        0xa54f_f53a,
        0x510e_527f,
        0x9b05_688c,
        0x1f83_d9ab,
        0x5be0_cd19,
    ];
    let mut padded = message.to_vec();
    let bit_len = (message.len() as u64) * 8;
    padded.push(0x80);
    while padded.len() % 64 != 56 {
        padded.push(0);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());
    for block in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (index, word) in block.chunks_exact(4).enumerate() {
            w[index] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
        }
        for index in 16..64 {
            let s0 = w[index - 15].rotate_right(7)
                ^ w[index - 15].rotate_right(18)
                ^ (w[index - 15] >> 3);
            let s1 = w[index - 2].rotate_right(17)
                ^ w[index - 2].rotate_right(19)
                ^ (w[index - 2] >> 10);
            w[index] = w[index - 16]
                .wrapping_add(s0)
                .wrapping_add(w[index - 7])
                .wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for index in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[index])
                .wrapping_add(w[index]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let t2 = s0.wrapping_add(maj);
            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(t1);
            d = c;
            c = b;
            b = a;
            a = t1.wrapping_add(t2);
        }
        for (slot, value) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *slot = slot.wrapping_add(value);
        }
    }
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_sha256_block_digests_the_words_written_to_it() {
        let mut sha = Sha256::new();
        sha.write(0x00, 1);
        sha.write(0x04, u32::from_le_bytes(*b"abc\0"));
        let digest = sha256_digest(b"abc\0");
        assert_eq!(sha.read(0x0c), digest[0]);
        assert_eq!(sha.read(0x28), digest[7]);
        // The published digest of "abc".
        assert_eq!(
            sha256_digest(b"abc"),
            [
                0xba78_16bf,
                0x8f01_cfea,
                0x4141_40de,
                0x5dae_2223,
                0xb003_61a3,
                0x9617_7a9c,
                0xb410_ff61,
                0xf200_15ad
            ]
        );
    }

    #[test]
    fn the_trng_words_advance() {
        let mut trng = Trng::new();
        assert_ne!(trng.read(0x114), 0);
        assert_ne!(trng.read(0x114), trng.read(0x114));
        trng.write(0x134, 0);
        assert_eq!(trng.read(0x110), 0);
    }

    #[test]
    fn the_otp_controller_reports_ready() {
        let mut otp = Otp::new();
        otp.write(0x08, 3);
        otp.write(0x0c, 0xbeef);
        otp.write(0x10, 0);
        assert_eq!(otp.read(0x10), 0xbeef);
        assert_eq!(otp.read(0x14) & (1 << 12), 1 << 12);
    }

    #[test]
    fn system_info_names_an_rp2350a() {
        let info = Sysinfo;
        assert_eq!(info.read(0x00) >> 12 & 0xffff, 4);
        assert_eq!(info.read(0x04), 1);
    }
}
