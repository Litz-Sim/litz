//! The TPA2016D2 register map.
//!
//! The part is a class-D amplifier whose gain, channel enables and limiter
//! live in seven I2C registers. The audio path stays the averaged switching
//! model in [`crate::amps`]; this module is what makes a firmware's
//! `Wire.write` reach that model. A write is a register address followed by
//! data bytes with auto-increment, and a read returns the same file.
//!
//! Registers 2 to 4 (attack, release and hold) and 6 to 7 (limiter and the
//! compression ratio) are stored and read back but do not change the output:
//! the audio stage has no envelope detector. Register 5, the fixed gain, is
//! the one the audio path reads every sample, and register 1's speaker-enable
//! bits mute it.

use std::sync::{Arc, Mutex, MutexGuard};

use crate::bus::I2cDevice;

/// The register file shared by the I2C device and the audio part.
pub(crate) type Handle = Arc<Mutex<Tpa2016>>;

/// One TPA2016D2, as the I2C side sees it.
#[derive(Debug)]
pub(crate) struct Tpa2016 {
    /// Register 0 is not implemented; the datasheet numbers the file 1..7.
    registers: [u8; 8],
    pointer: u8,
    pointer_set: bool,
    reading: bool,
}

impl Default for Tpa2016 {
    fn default() -> Self {
        // The power-on defaults from the datasheet: both speakers on, the
        // fixed gain at +6 dB, and the limiter at its default threshold.
        Self {
            registers: [0x00, 0xC3, 0x05, 0x0B, 0x00, 0x06, 0x3A, 0xC2],
            pointer: 1,
            pointer_set: false,
            reading: false,
        }
    }
}

impl Tpa2016 {
    /// The fixed gain in decibels. Register 5 holds a 6-bit two's-complement
    /// code in 1 dB steps, so -28 dB through +30 dB are the reachable values.
    pub(crate) fn gain_db(&self) -> i8 {
        let code = self.registers[5] & 0x3F;
        if code & 0x20 != 0 {
            (code as i8) - 64
        } else {
            code as i8
        }
    }

    /// The linear voltage gain the audio stage applies.
    pub(crate) fn gain(&self) -> f32 {
        10f32.powf(f32::from(self.gain_db()) / 20.0)
    }

    /// Set the fixed gain from a linear value, quantised to the register's
    /// 1 dB steps. Used for the `gain` attribute before firmware writes.
    pub(crate) fn set_gain(&mut self, gain: f32) {
        if gain <= 0.0 || !gain.is_finite() {
            return;
        }
        let db = (20.0 * gain.log10()).round().clamp(-28.0, 30.0) as i8;
        let code = if db < 0 {
            ((db as i32 + 64) as u8) & 0x3F
        } else {
            db as u8 & 0x3F
        };
        self.registers[5] = (self.registers[5] & 0xC0) | code;
    }

    /// Whether either speaker-enable bit in register 1 is set.
    pub(crate) fn speakers_enabled(&self) -> bool {
        self.registers[1] & 0xC0 != 0
    }

    /// The register file, for a test or a diagnostic.
    #[allow(dead_code)]
    pub(crate) fn registers(&self) -> [u8; 8] {
        self.registers
    }

    fn lock(handle: &Handle) -> MutexGuard<'_, Self> {
        handle
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// The I2C target on address 0x58.
pub(crate) struct Tpa2016Device {
    control: Handle,
}

impl Tpa2016Device {
    pub(crate) fn new(control: Handle) -> Self {
        Self { control }
    }
}

impl I2cDevice for Tpa2016Device {
    fn connect(&mut self, read: bool) {
        let mut control = Tpa2016::lock(&self.control);
        control.reading = read;
        control.pointer_set = false;
    }

    fn read(&mut self) -> u8 {
        let mut control = Tpa2016::lock(&self.control);
        let pointer = control.pointer.clamp(1, 7) as usize;
        let byte = control.registers[pointer];
        control.pointer = if pointer < 7 { pointer as u8 + 1 } else { 7 };
        byte
    }

    fn write(&mut self, byte: u8) -> bool {
        let mut control = Tpa2016::lock(&self.control);
        if control.reading {
            return true;
        }
        if !control.pointer_set {
            control.pointer = byte.clamp(1, 7);
            control.pointer_set = true;
            return true;
        }
        let pointer = control.pointer.clamp(1, 7) as usize;
        control.registers[pointer] = byte;
        if pointer < 7 {
            control.pointer = pointer as u8 + 1;
        }
        true
    }

    fn stop(&mut self) {
        let mut control = Tpa2016::lock(&self.control);
        control.pointer_set = false;
        control.reading = false;
    }

    fn as_any(&self) -> Option<&dyn std::any::Any> {
        Some(self)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device() -> (Tpa2016Device, Handle) {
        let handle = Arc::new(Mutex::new(Tpa2016::default()));
        (Tpa2016Device::new(Arc::clone(&handle)), handle)
    }

    #[test]
    fn a_register_write_changes_the_gain() {
        let (mut device, control) = device();
        assert_eq!(Tpa2016::lock(&control).gain_db(), 6);
        assert!((Tpa2016::lock(&control).gain() - 1.995).abs() < 0.01);
        // Register 5, code 0: 0 dB, a gain of one.
        device.connect(false);
        assert!(device.write(0x05));
        assert!(device.write(0x00));
        device.stop();
        assert_eq!(Tpa2016::lock(&control).gain_db(), 0);
        assert!((Tpa2016::lock(&control).gain() - 1.0).abs() < 1e-6);
        // Code 0xF4 is -12 dB in six-bit two's complement.
        device.connect(false);
        device.write(0x05);
        device.write(0xF4);
        device.stop();
        assert_eq!(Tpa2016::lock(&control).gain_db(), -12);
        assert!((Tpa2016::lock(&control).gain() - 0.2512).abs() < 0.001);
    }

    #[test]
    fn a_register_read_returns_the_written_byte() {
        let (mut device, control) = device();
        device.connect(false);
        device.write(0x05);
        device.write(0xF4);
        device.stop();
        device.connect(false);
        device.write(0x05);
        device.stop();
        device.connect(true);
        assert_eq!(device.read(), 0xF4);
        device.stop();
        assert_eq!(Tpa2016::lock(&control).gain_db(), -12);
    }

    #[test]
    fn clearing_both_speaker_enables_mutes_the_pair() {
        let (mut device, control) = device();
        assert!(Tpa2016::lock(&control).speakers_enabled());
        device.connect(false);
        device.write(0x01);
        device.write(0x03);
        device.stop();
        assert!(!Tpa2016::lock(&control).speakers_enabled());
    }
}
