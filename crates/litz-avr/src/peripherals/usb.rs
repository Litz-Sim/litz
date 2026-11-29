//! The ATmega32U4 USB device controller, with a scripted host on the far end
//! of the cable.
//!
//! # The controller
//!
//! The register block is the datasheet's (data-space `0xD7`..`0xF4`): the
//! global control and status registers, `UDADDR`, the endpoint-number select
//! `UENUM`, and the per-endpoint `UECONX`/`UECFG0X`/`UECFG1X`/`UESTA0X`/
//! `UEINTX`/`UEIENX`/`UEDATX`/`UEBCLX`. `UEINTX` follows the hardware's
//! write-zero-to-clear protocol: clearing `TXINI` hands the bank firmware
//! filled to the host and frees it again, clearing `RXOUTI` or `RXSTPI` frees
//! an OUT/SETUP bank, and writing a one leaves a flag alone.
//!
//! The endpoint interrupt and general vectors behave as they do on silicon:
//! `USB_GENERAL` is pending when `UDINT & UDIEN` is non-zero, and
//! `USB_ENDPOINT` when any selected endpoint has `UEINTX & UEIENX` set. The
//! flags are cleared by firmware writing the register, not by vector entry.
//!
//! # The host
//!
//! A host is built into the model so a CDC-ACM firmware can actually
//! enumerate. Once firmware enables the controller (`USBCON.USBE`) and
//! releases `UDCON.DETACH`, the host drives a reset, then the standard
//! enumeration: `GET_DESCRIPTOR(DEVICE)`, `SET_ADDRESS`,
//! `GET_DESCRIPTOR(CONFIGURATION)`, `SET_CONFIGURATION`, and the CDC class
//! requests `SET_LINE_CODING` and `SET_CONTROL_LINE_STATE`. The descriptors
//! are whatever firmware writes into endpoint 0's bank; the host only checks
//! that a transfer ends with a short packet or the requested length.
//!
//! After `SET_CONFIGURATION` the host looks for the first enabled bulk OUT
//! endpoint and the first enabled bulk IN endpoint and uses them for the
//! console: [`Usb::push_console_input`] queues bytes the host sends on the OUT
//! endpoint, and bytes firmware sends on the IN endpoint collect in
//! [`Usb::take_console`]. That is the data path a `Serial.write`/`Serial.read`
//! pair uses on a Leonardo.
//!
//! Only full-speed, one bank per endpoint and endpoint numbers 0..6 are
//! modelled; isochronous scheduling, double buffering and remote wake-up are
//! not.

use std::collections::VecDeque;

/// Data-space addresses of the USB registers.
pub const UHWCON: u16 = 0xd7;
pub const USBCON: u16 = 0xd8;
pub const USBSTA: u16 = 0xd9;
pub const USBINT: u16 = 0xda;
pub const UDCON: u16 = 0xe0;
pub const UDINT: u16 = 0xe1;
pub const UDIEN: u16 = 0xe2;
pub const UDADDR: u16 = 0xe3;
pub const UDFNUML: u16 = 0xe4;
pub const UDFNUMH: u16 = 0xe5;
pub const UDMFN: u16 = 0xe6;
pub const UEINTX: u16 = 0xe8;
pub const UENUM: u16 = 0xe9;
pub const UERST: u16 = 0xea;
pub const UECONX: u16 = 0xeb;
pub const UECFG0X: u16 = 0xec;
pub const UECFG1X: u16 = 0xed;
pub const UESTA0X: u16 = 0xee;
pub const UESTA1X: u16 = 0xef;
pub const UEIENX: u16 = 0xf0;
pub const UEDATX: u16 = 0xf1;
pub const UEBCLX: u16 = 0xf2;
pub const UEBCHX: u16 = 0xf3;
pub const UEINT: u16 = 0xf4;

/// `USBCON` bits.
pub const USBE: u8 = 0x80;
/// `UDCON` bits.
pub const DETACH: u8 = 0x01;
/// `UEINTX` bits.
pub const TXINI: u8 = 0x01;
pub const STALLEDI: u8 = 0x02;
pub const RXOUTI: u8 = 0x04;
pub const RXSTPI: u8 = 0x08;
pub const NAKOUTI: u8 = 0x10;
pub const RWAL: u8 = 0x20;
pub const NAKINI: u8 = 0x40;
pub const FIFOCON: u8 = 0x80;
/// `UECONX` bits.
pub const EPEN: u8 = 0x01;
pub const RSTDT: u8 = 0x08;
pub const STALLRQC: u8 = 0x10;
pub const STALLRQ: u8 = 0x20;
/// `UECFG0X` bits.
pub const EPDIR: u8 = 0x01;
/// `UECFG1X` bits.
pub const ALLOC: u8 = 0x02;
/// `UDINT`/`UDIEN` bits.
pub const SUSPI: u8 = 0x01;
pub const SOFI: u8 = 0x04;
pub const EORSTI: u8 = 0x08;
pub const WAKEUPI: u8 = 0x10;
pub const EORSMI: u8 = 0x20;
pub const UPRSMI: u8 = 0x40;

/// CPU cycles the host waits between control transactions.
const HOST_STEP_CYCLES: u32 = 64;

#[derive(Clone)]
struct Endpoint {
    enabled: bool,
    /// `UECFG0X.EPTYPE`: 0 control, 1 isochronous, 2 bulk, 3 interrupt.
    eptype: u8,
    dir_in: bool,
    size: usize,
    banks: u8,
    stall: bool,
    config0: u8,
    config1: u8,
    intx: u8,
    ienx: u8,
    /// Bytes the host has put in the OUT bank, waiting for firmware.
    out_data: VecDeque<u8>,
    /// Bytes firmware has written into the IN bank, waiting for the host.
    in_bank: Vec<u8>,
}

impl Default for Endpoint {
    fn default() -> Self {
        Self {
            enabled: false,
            eptype: 0,
            dir_in: false,
            size: 64,
            banks: 1,
            stall: false,
            config0: 0,
            config1: 0,
            intx: 0,
            ienx: 0,
            out_data: VecDeque::new(),
            in_bank: Vec::new(),
        }
    }
}

/// What the scripted host is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HostStage {
    /// Controller off, or detached.
    Off,
    /// Bus reset sent; waiting for firmware to configure endpoint 0.
    Reset,
    /// A control transfer is in progress.
    Control,
    /// Enumerated; moving console bytes.
    Running,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScriptStep {
    DeviceDescriptor,
    Address,
    ConfigDescriptor,
    Configure,
    LineCoding,
    ControlLine,
    Done,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Setup,
    SetupWait,
    DataIn,
    DataOut,
    StatusIn,
    StatusOut,
    Done,
}

struct Control {
    request_type: u8,
    request: u8,
    value: u16,
    index: u16,
    length: u16,
    /// Payload the host sends for an OUT data stage.
    out: Vec<u8>,
    /// Payload the device returned.
    received: Vec<u8>,
    last_short: bool,
    phase: Phase,
    status_done: bool,
}

impl Control {
    fn new(request_type: u8, request: u8, value: u16, index: u16, length: u16) -> Self {
        Self {
            request_type,
            request,
            value,
            index,
            length,
            out: Vec::new(),
            received: Vec::new(),
            last_short: false,
            phase: Phase::Setup,
            status_done: false,
        }
    }

    fn setup(&self) -> [u8; 8] {
        let mut bytes = [0u8; 8];
        bytes[0] = self.request_type;
        bytes[1] = self.request;
        bytes[2..4].copy_from_slice(&self.value.to_le_bytes());
        bytes[4..6].copy_from_slice(&self.index.to_le_bytes());
        bytes[6..8].copy_from_slice(&self.length.to_le_bytes());
        bytes
    }

    fn is_in(&self) -> bool {
        self.request_type & 0x80 != 0
    }
}

struct Host {
    stage: HostStage,
    wait: u32,
    step: ScriptStep,
    control: Option<Control>,
    address: u8,
    bulk_out: Option<u8>,
    bulk_in: Option<u8>,
    /// Bytes the board wants the host to send to the device.
    console_in: VecDeque<u8>,
    /// Bytes the device sent to the host's console.
    console_out: Vec<u8>,
}

impl Default for Host {
    fn default() -> Self {
        Self {
            stage: HostStage::Off,
            wait: 0,
            step: ScriptStep::DeviceDescriptor,
            control: None,
            address: 0,
            bulk_out: None,
            bulk_in: None,
            console_in: VecDeque::new(),
            console_out: Vec::new(),
        }
    }
}

/// The USB device controller and its host.
pub struct Usb {
    pub uhwcon: u8,
    pub usbcon: u8,
    pub udcon: u8,
    pub udint: u8,
    pub udien: u8,
    pub udaddr: u8,
    pub uenum: u8,
    pub uerest: u8,
    endpoints: [Endpoint; 7],
    host: Host,
}

impl Default for Usb {
    fn default() -> Self {
        Self::new()
    }
}

impl Usb {
    pub fn new() -> Self {
        Self {
            uhwcon: 0,
            usbcon: 0,
            udcon: DETACH,
            udint: 0,
            udien: 0,
            udaddr: 0,
            uenum: 0,
            uerest: 0,
            endpoints: core::array::from_fn(|_| Endpoint::default()),
            host: Host::default(),
        }
    }

    fn endpoint(&self, number: usize) -> &Endpoint {
        &self.endpoints[number.min(6)]
    }

    fn endpoint_mut(&mut self, number: usize) -> &mut Endpoint {
        &mut self.endpoints[number.min(6)]
    }

    fn selected(&self) -> usize {
        usize::from(self.uenum & 0x07).min(6)
    }

    /// Whether firmware has both enabled the controller and released the
    /// device from the bus.
    fn attached(&self) -> bool {
        self.usbcon & USBE != 0 && self.udcon & DETACH == 0
    }

    /// `USBSTA`: the board supplies VBUS and the ID pin reads high.
    fn status(&self) -> u8 {
        0x03
    }

    /// Whether the general USB vector is pending (`UDINT & UDIEN`).
    pub fn general_interrupt_pending(&self) -> bool {
        self.udint & self.udien & 0x7f != 0
    }

    /// Whether any endpoint has an enabled interrupt condition.
    pub fn endpoint_interrupt_pending(&self) -> bool {
        self.endpoints
            .iter()
            .any(|endpoint| endpoint.intx & endpoint.ienx & 0x7f != 0)
    }

    /// Whether the host has finished enumerating the device.
    pub fn enumerated(&self) -> bool {
        self.host.stage == HostStage::Running
    }

    /// What the scripted host is doing, for a test or a debug view.
    pub fn host_stage(&self) -> HostStage {
        self.host.stage
    }

    /// The USB address the host assigned.
    pub fn host_address(&self) -> u8 {
        self.host.address
    }

    /// The endpoint numbers the host uses for the console.
    pub fn console_endpoints(&self) -> (Option<u8>, Option<u8>) {
        (self.host.bulk_out, self.host.bulk_in)
    }

    /// Queue a byte for the device: the host sends it on the bulk OUT
    /// endpoint once the device has enumerated and the bank is free.
    pub fn push_console_input(&mut self, byte: u8) {
        self.host.console_in.push_back(byte);
    }

    /// Bytes the device sent on the bulk IN endpoint, drained.
    pub fn take_console(&mut self) -> Vec<u8> {
        core::mem::take(&mut self.host.console_out)
    }

    pub(crate) fn read(&mut self, addr: u16) -> u8 {
        let number = self.selected();
        match addr {
            UHWCON => self.uhwcon,
            USBCON => self.usbcon,
            USBSTA => self.status(),
            USBINT => 0,
            UDCON => self.udcon,
            UDINT => self.udint,
            UDIEN => self.udien,
            UDADDR => self.udaddr,
            UDFNUML | UDFNUMH | UDMFN => 0,
            UEINTX => self.endpoint(number).intx,
            UENUM => self.uenum,
            UERST => self.uerest,
            UECONX => {
                let endpoint = self.endpoint(number);
                let mut value = if endpoint.enabled { EPEN } else { 0 };
                if endpoint.stall {
                    value |= STALLRQ;
                }
                value
            }
            UECFG0X => self.endpoint(number).config0,
            UECFG1X => self.endpoint(number).config1,
            UESTA0X => {
                let endpoint = self.endpoint(number);
                if endpoint.enabled {
                    0x80 | ((endpoint.banks.saturating_sub(1)) & 0x03)
                } else {
                    0
                }
            }
            UESTA1X => 0,
            UEIENX => self.endpoint(number).ienx,
            UEDATX => self.endpoint_mut(number).out_data.pop_front().unwrap_or(0),
            UEBCLX => self.endpoint(number).out_data.len() as u8,
            UEBCHX => 0,
            UEINT => self.endpoint_interrupts(),
            _ => 0,
        }
    }

    pub(crate) fn write(&mut self, addr: u16, value: u8) {
        let number = self.selected();
        match addr {
            UHWCON => self.uhwcon = value,
            USBCON => {
                self.usbcon = value;
                if value & USBE == 0 {
                    self.detach();
                }
            }
            USBINT => {}
            UDCON => {
                self.udcon = value;
                if value & DETACH != 0 {
                    self.detach();
                }
            }
            UDINT => self.udint &= !value,
            UDIEN => self.udien = value,
            UDADDR => self.udaddr = value,
            UENUM => self.uenum = value & 0x07,
            UERST => {
                for bit in 0..7u8 {
                    if value & (1 << bit) != 0 {
                        self.endpoints[usize::from(bit)] = Endpoint::default();
                    }
                }
                self.uerest = 0;
            }
            UECONX => {
                let endpoint = self.endpoint_mut(number);
                let was_enabled = endpoint.enabled;
                endpoint.enabled = value & EPEN != 0;
                if endpoint.enabled && !was_enabled && (endpoint.eptype == 0 || endpoint.dir_in) {
                    // With the endpoint enabled the IN bank is free.
                    endpoint.intx |= TXINI;
                }
                if value & RSTDT != 0 {
                    endpoint.intx &= !STALLEDI;
                    endpoint.stall = false;
                }
                if value & STALLRQC != 0 {
                    endpoint.stall = false;
                } else if value & STALLRQ != 0 {
                    endpoint.stall = true;
                    endpoint.intx |= STALLEDI;
                }
                if !endpoint.enabled {
                    endpoint.intx = 0;
                }
            }
            UECFG0X => {
                let endpoint = self.endpoint_mut(number);
                endpoint.config0 = value;
                endpoint.eptype = value >> 6;
                endpoint.dir_in = value & EPDIR != 0;
            }
            UECFG1X => {
                let endpoint = self.endpoint_mut(number);
                endpoint.config1 = value;
                endpoint.size = 8usize << ((value >> 4) & 0x07);
                endpoint.banks = 1u8 << ((value >> 2) & 0x03);
            }
            UESTA0X | UESTA1X => {}
            UEIENX => self.endpoint_mut(number).ienx = value,
            UEDATX => self.endpoint_mut(number).in_bank.push(value),
            UEBCLX | UEBCHX => {}
            UEINT => {}
            UEINTX => self.write_endpoint_flags(number, value),
            _ => {}
        }
    }

    fn write_endpoint_flags(&mut self, number: usize, value: u8) {
        let endpoint = &mut self.endpoints[number.min(6)];
        let cleared = endpoint.intx & !value;
        // Writing a one leaves a flag alone; writing a zero clears it.
        endpoint.intx &= value;
        let dir_in = endpoint.dir_in;
        let sent = if cleared & TXINI != 0 {
            let data = core::mem::take(&mut endpoint.in_bank);
            // The bank is free again as soon as the host has taken the packet.
            endpoint.intx |= TXINI;
            Some(data)
        } else {
            None
        };
        if cleared & (RXOUTI | RXSTPI) != 0 {
            endpoint.out_data.clear();
        }
        if let Some(data) = sent {
            if number == 0 {
                self.host.control_in(data);
            } else if dir_in {
                self.host.bulk_in_packet(number, data);
            }
        }
    }

    fn endpoint_interrupts(&self) -> u8 {
        let mut value = 0u8;
        for (number, endpoint) in self.endpoints.iter().enumerate() {
            if endpoint.intx & endpoint.ienx & 0x7f != 0 {
                value |= 1 << number;
            }
        }
        value
    }

    fn detach(&mut self) {
        self.host.stage = HostStage::Off;
        self.host.control = None;
        self.host.bulk_in = None;
        self.host.bulk_out = None;
        self.host.step = ScriptStep::DeviceDescriptor;
        for endpoint in &mut self.endpoints {
            *endpoint = Endpoint::default();
        }
    }

    /// Drive the bus and the scripted host by `cycles` CPU clocks.
    pub(crate) fn advance(&mut self, cycles: u64) {
        let cycles = cycles.min(u64::from(u32::MAX)) as u32;
        if self.host.stage == HostStage::Off {
            if self.attached() {
                self.bus_reset();
                self.host.stage = HostStage::Reset;
                self.host.wait = HOST_STEP_CYCLES;
            }
            return;
        }
        if self.host.wait > cycles {
            self.host.wait -= cycles;
            return;
        }
        self.host.wait = 0;
        self.host_poll();
        if self.host.wait == 0 {
            self.host.wait = HOST_STEP_CYCLES;
        }
    }

    fn bus_reset(&mut self) {
        for endpoint in &mut self.endpoints {
            *endpoint = Endpoint::default();
        }
        self.udint |= EORSTI;
        self.udaddr = 0;
        self.uenum = 0;
        self.host.control = None;
        self.host.step = ScriptStep::DeviceDescriptor;
        self.host.bulk_out = None;
        self.host.bulk_in = None;
    }

    fn host_poll(&mut self) {
        match self.host.stage {
            HostStage::Off => {}
            HostStage::Reset => {
                let endpoint = self.endpoint(0);
                if endpoint.enabled && endpoint.eptype == 0 {
                    self.host.stage = HostStage::Control;
                    self.host.control = None;
                }
            }
            HostStage::Control => self.poll_control(),
            HostStage::Running => self.poll_running(),
        }
    }

    fn begin_request(&mut self) -> bool {
        let step = self.host.step;
        let control = match step {
            ScriptStep::DeviceDescriptor => {
                // GET_DESCRIPTOR(DEVICE), the whole device descriptor.
                Control::new(0x80, 0x06, 0x0100, 0, 64)
            }
            ScriptStep::Address => {
                // SET_ADDRESS(1), status stage only.
                Control::new(0x00, 0x05, 1, 0, 0)
            }
            ScriptStep::ConfigDescriptor => Control::new(0x80, 0x06, 0x0200, 0, 255),
            ScriptStep::Configure => Control::new(0x00, 0x09, 1, 0, 0),
            ScriptStep::LineCoding => {
                // CDC SET_LINE_CODING: 115200 8N1, OUT data stage.
                let mut control = Control::new(0x21, 0x20, 0, 0, 7);
                control.out = vec![0x00, 0xc2, 0x01, 0x00, 0x00, 0x00, 0x08];
                control
            }
            ScriptStep::ControlLine => Control::new(0x21, 0x22, 0x0003, 0, 0),
            ScriptStep::Done => return false,
        };
        self.host.control = Some(control);
        true
    }

    fn poll_control(&mut self) {
        if self.host.control.is_none() && !self.begin_request() {
            self.host.stage = HostStage::Running;
            self.find_console_endpoints();
            return;
        }
        let Some(control) = self.host.control.as_mut() else {
            return;
        };
        let intx = self.endpoints[0].intx;
        match control.phase {
            Phase::Setup => {
                let setup = control.setup();
                let endpoint = &mut self.endpoints[0];
                endpoint.out_data = setup.iter().copied().collect();
                endpoint.intx |= RXSTPI;
                control.phase = Phase::SetupWait;
            }
            Phase::SetupWait => {
                if intx & RXSTPI != 0 {
                    return;
                }
                if control.length > 0 && !control.is_in() {
                    let out = control.out.clone();
                    let endpoint = &mut self.endpoints[0];
                    endpoint.out_data = out.into_iter().collect();
                    endpoint.intx |= RXOUTI;
                    control.phase = Phase::DataOut;
                } else if control.is_in() && control.length > 0 {
                    control.phase = Phase::DataIn;
                } else {
                    // Zero-length transfer: the status stage is an IN ZLP.
                    let endpoint = &mut self.endpoints[0];
                    endpoint.in_bank.clear();
                    endpoint.intx |= TXINI;
                    control.phase = Phase::StatusIn;
                }
            }
            Phase::DataIn => {
                if control.last_short || control.received.len() >= usize::from(control.length) {
                    // Data stage complete; status is an OUT ZLP.
                    let endpoint = &mut self.endpoints[0];
                    endpoint.out_data.clear();
                    endpoint.intx |= RXOUTI;
                    control.phase = Phase::StatusOut;
                }
            }
            Phase::DataOut => {
                if intx & RXOUTI == 0 {
                    // The device took the OUT payload; status is an IN ZLP.
                    let endpoint = &mut self.endpoints[0];
                    endpoint.in_bank.clear();
                    endpoint.intx |= TXINI;
                    control.phase = Phase::StatusIn;
                }
            }
            Phase::StatusIn => {
                if control.status_done {
                    control.phase = Phase::Done;
                }
            }
            Phase::StatusOut => {
                if intx & RXOUTI == 0 {
                    control.phase = Phase::Done;
                }
            }
            Phase::Done => {}
        }
        if control.phase == Phase::Done {
            let finished = self.host.control.take().expect("control in progress");
            self.finish_request(finished);
        }
    }

    fn finish_request(&mut self, control: Control) {
        match self.host.step {
            ScriptStep::DeviceDescriptor => {
                // The host only needed to see a valid transfer; the bytes are
                // parsed for the record.
                let _ = control.received;
                self.host.step = ScriptStep::Address;
            }
            ScriptStep::Address => {
                self.host.address = (control.value & 0x7f) as u8;
                self.host.step = ScriptStep::ConfigDescriptor;
            }
            ScriptStep::ConfigDescriptor => {
                let _ = control.received;
                self.host.step = ScriptStep::Configure;
            }
            ScriptStep::Configure => {
                self.find_console_endpoints();
                self.host.step = ScriptStep::LineCoding;
            }
            ScriptStep::LineCoding => self.host.step = ScriptStep::ControlLine,
            ScriptStep::ControlLine => self.host.step = ScriptStep::Done,
            ScriptStep::Done => {}
        }
        self.host.control = None;
        self.host.wait = HOST_STEP_CYCLES;
    }

    fn find_console_endpoints(&mut self) {
        self.host.bulk_out = None;
        self.host.bulk_in = None;
        for number in 1..7usize {
            let endpoint = &self.endpoints[number];
            if !endpoint.enabled || endpoint.eptype != 2 {
                continue;
            }
            if endpoint.dir_in {
                if self.host.bulk_in.is_none() {
                    self.host.bulk_in = Some(number as u8);
                }
            } else if self.host.bulk_out.is_none() {
                self.host.bulk_out = Some(number as u8);
            }
        }
    }

    fn poll_running(&mut self) {
        let Some(out_number) = self.host.bulk_out else {
            return;
        };
        let number = usize::from(out_number);
        let size = self.endpoints[number].size.max(1);
        let endpoint = &mut self.endpoints[number];
        if !endpoint.enabled || endpoint.stall {
            return;
        }
        if endpoint.intx & RXOUTI != 0 || !endpoint.out_data.is_empty() {
            return;
        }
        if self.host.console_in.is_empty() {
            return;
        }
        let mut packet = Vec::new();
        while packet.len() < size {
            match self.host.console_in.pop_front() {
                Some(byte) => packet.push(byte),
                None => break,
            }
        }
        endpoint.out_data = packet.into_iter().collect();
        endpoint.intx |= RXOUTI;
    }
}

impl Host {
    fn control_in(&mut self, data: Vec<u8>) {
        let Some(control) = self.control.as_mut() else {
            return;
        };
        if data.is_empty() {
            // A zero-length IN packet in a control transfer is the status
            // stage, which ends the request.
            control.status_done = true;
            return;
        }
        control.last_short = data.len() < 64;
        control.received.extend(data);
    }

    fn bulk_in_packet(&mut self, _number: usize, data: Vec<u8>) {
        self.console_out.extend(data);
    }
}
