//! The RP2350's RISC-V platform timer and software doorbell.
//!
//! The CLINT sits in SIO space at 0xD000_01A0: `RISCV_SOFTIRQ`, `MTIME_CTRL`,
//! the 64-bit `MTIME` counter and the per-hart `MTIMECMP` comparators. `MTIME`
//! advances from the `TICKS.RISCV` rate by default, or every system clock when
//! `MTIME_CTRL.FULLSPEED` is set. A match asserts the hart's timer interrupt,
//! which the Hazard3 core sees as `mip.mtip` and the shared interrupt matrix
//! also exposes as IRQ 29.

pub const SOFTIRQ: u32 = 0x1a0;
pub const MTIME_CTRL: u32 = 0x1a4;
pub const MTIME_LO: u32 = 0x1b0;
pub const MTIME_HI: u32 = 0x1b4;
pub const MTIMECMP_LO: u32 = 0x1b8;
pub const MTIMECMP_HI: u32 = 0x1bc;

const EN: u32 = 1 << 0;
const FULLSPEED: u32 = 1 << 1;
const RESET_CTRL: u32 = 0x0d;

#[derive(Clone, Debug)]
pub struct Clint {
    /// `RISCV_SOFTIRQ`: bit 0 is hart 0's doorbell, bit 1 is hart 1's.
    softirq: u32,
    ctrl: u32,
    mtime: u64,
    compare: [u64; 2],
    /// System clocks accumulated toward the next `TICKS.RISCV` edge.
    remainder: u64,
}

impl Default for Clint {
    fn default() -> Self {
        Self::new()
    }
}

impl Clint {
    pub fn new() -> Self {
        Clint {
            softirq: 0,
            ctrl: RESET_CTRL,
            mtime: 0,
            compare: [u64::MAX; 2],
            remainder: 0,
        }
    }

    /// The timer interrupt for hart `core`: `MTIME >= MTIMECMP`.
    pub fn match_pending(&self, core: usize) -> bool {
        self.mtime >= self.compare[core.min(1)]
    }

    pub fn soft_pending(&self, core: usize) -> bool {
        self.softirq & (1 << core.min(1)) != 0
    }

    pub fn time(&self) -> u64 {
        self.mtime
    }

    pub fn read(&self, off: u32, core: usize) -> u32 {
        let core = core.min(1);
        match off {
            SOFTIRQ => self.softirq & 0x3,
            MTIME_CTRL => self.ctrl,
            MTIME_LO => self.mtime as u32,
            MTIME_HI => (self.mtime >> 32) as u32,
            MTIMECMP_LO => self.compare[core] as u32,
            MTIMECMP_HI => (self.compare[core] >> 32) as u32,
            _ => 0,
        }
    }

    pub fn write(&mut self, off: u32, value: u32, core: usize) {
        let core = core.min(1);
        match off {
            SOFTIRQ => {
                // Bits 1:0 set, bits 9:8 clear; a set wins over a clear in
                // the same write, as the datasheet specifies.
                let clear = (value >> 8) & 0x3;
                self.softirq &= !clear;
                self.softirq |= value & 0x3;
            }
            MTIME_CTRL => self.ctrl = value & (EN | FULLSPEED | 0xc),
            MTIME_LO => {
                self.mtime = (self.mtime & 0xffff_ffff_0000_0000) | u64::from(value);
            }
            MTIME_HI => {
                self.mtime = (self.mtime & 0xffff_ffff) | (u64::from(value) << 32);
            }
            MTIMECMP_LO => {
                self.compare[core] =
                    (self.compare[core] & 0xffff_ffff_0000_0000) | u64::from(value);
            }
            MTIMECMP_HI => {
                self.compare[core] = (self.compare[core] & 0xffff_ffff) | (u64::from(value) << 32);
            }
            _ => {}
        }
    }

    /// Advance `MTIME`. With `FULLSPEED` clear the counter follows the
    /// `TICKS.RISCV` rate, which starts at one microsecond per edge.
    pub fn tick(&mut self, cycles: u64, sys_hz: u64) {
        if self.ctrl & EN == 0 {
            return;
        }
        if self.ctrl & FULLSPEED != 0 {
            self.mtime = self.mtime.wrapping_add(cycles);
            return;
        }
        let step = (sys_hz / 1_000_000).max(1);
        self.remainder += cycles;
        let ticks = self.remainder / step;
        self.remainder %= step;
        self.mtime = self.mtime.wrapping_add(ticks);
    }

    /// System clocks until the next compare match, for the machine's idle
    /// fast-forward. `None` when the counter is stopped or a match is already
    /// pending, because then the hart is about to wake for another reason.
    pub fn cycles_to_next_match(&self, sys_hz: u64) -> Option<u64> {
        if self.ctrl & EN == 0 {
            return None;
        }
        let fullspeed = self.ctrl & FULLSPEED != 0;
        let step = (sys_hz / 1_000_000).max(1);
        let mut due: Option<u64> = None;
        for &compare in &self.compare {
            if compare == u64::MAX {
                // The comparator's reset value: no alarm is armed.
                continue;
            }
            let ticks = compare.saturating_sub(self.mtime);
            if ticks == 0 {
                continue;
            }
            let cycles = if fullspeed {
                ticks
            } else {
                ticks.saturating_mul(step).saturating_sub(self.remainder)
            };
            due = Some(due.map_or(cycles, |earliest| earliest.min(cycles)));
        }
        due
    }

    /// Whether `off` belongs to this block inside the SIO window.
    pub fn contains(off: u32) -> bool {
        (SOFTIRQ..=MTIMECMP_HI).contains(&off)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_counter_follows_the_tick_rate_then_full_speed() {
        let mut clint = Clint::new();
        clint.tick(150, 150_000_000);
        assert_eq!(clint.time(), 1);
        clint.tick(149, 150_000_000);
        assert_eq!(clint.time(), 1);
        clint.tick(1, 150_000_000);
        assert_eq!(clint.time(), 2);
        clint.write(MTIME_CTRL, EN | FULLSPEED, 0);
        clint.tick(1000, 150_000_000);
        assert_eq!(clint.time(), 1002);
    }

    #[test]
    fn a_compare_match_is_level_sensitive_per_hart() {
        let mut clint = Clint::new();
        // The comparators reset to all ones, so software writes the high word
        // first: clearing it is what lets the next low-word write match.
        clint.write(MTIMECMP_HI, 0, 0);
        clint.write(MTIMECMP_LO, 5, 0);
        clint.write(MTIMECMP_HI, 0, 1);
        clint.write(MTIMECMP_LO, 8, 1);
        clint.write(MTIME_CTRL, EN | FULLSPEED, 0);
        clint.tick(5, 1);
        assert!(clint.match_pending(0));
        assert!(!clint.match_pending(1));
        clint.write(MTIMECMP_HI, 1, 1);
        assert!(!clint.match_pending(1));
    }

    #[test]
    fn the_next_match_is_reported_in_system_clocks() {
        let mut clint = Clint::new();
        assert_eq!(clint.cycles_to_next_match(150_000_000), None);
        clint.write(MTIMECMP_HI, 0, 0);
        clint.write(MTIMECMP_LO, 10, 0);
        // At the tick rate one microsecond is 150 clocks.
        assert_eq!(clint.cycles_to_next_match(150_000_000), Some(1500));
        clint.write(MTIME_CTRL, EN | FULLSPEED, 0);
        assert_eq!(clint.cycles_to_next_match(150_000_000), Some(10));
    }

    #[test]
    fn the_softirq_register_sets_and_clears_one_hart_at_a_time() {
        let mut clint = Clint::new();
        clint.write(SOFTIRQ, 0x1, 0);
        assert!(clint.soft_pending(0));
        assert!(!clint.soft_pending(1));
        clint.write(SOFTIRQ, 0x100, 0);
        assert!(!clint.soft_pending(0));
        clint.write(SOFTIRQ, 0x201, 0);
        assert!(clint.soft_pending(0), "a set beats a clear in one write");
    }
}
