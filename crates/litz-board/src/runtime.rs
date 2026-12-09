//! Resolving levels and running the parts.
//!
//! A change on one net can change a part's drive, which changes another net.
//! Within a tick the board is settled to a fixed point: recompute every net,
//! notify the parts on nets that moved, repeat. Eight passes is far more than
//! any passive network of this size needs; not converging is itself a fault.

use crate::BuildError;
use crate::analog::{self, AnalogConfig, AnalogSolution};
use crate::bus::Buses;
use crate::bus_parts::W25Q32;
use crate::fidelity::{self, FidelityDeck};
use crate::flatten::{Device, Endpoint, Engine, FlatBoard, Rail};
use crate::pixels::Framebuffer;
use crate::probe::{self, Channel, Probe};
use crate::storage::MicroSd;
use crate::waveform;
use crate::{amps, devices, parts};
use litz_core::{Drive, Level, Part, PartState, PinId, Strength, TICKS_PER_SEC, Tick};
use litz_diagram::PinKind;
use litz_radio::{RadioHub, RadioHubHandle};
use litz_spice::{AcSweep, Solution, VendorModel, VendorRegistry};
use std::cell::RefCell;
use std::collections::{BTreeMap, VecDeque};
use std::path::Path;

const MAX_SETTLE_ITERATIONS: usize = 8;
/// How many rounds of "advance every due part, settle, look again" one call
/// may take. A part that keeps scheduling events in the past is a bug, not a
/// reason to hang a test. The budget is generous because a millisecond with a
/// handful of stepped tone generators legitimately has hundreds of digital
/// events, each of which needs its own round.
const MAX_ADVANCE_ROUNDS: usize = 1_024;
/// Default analog step when [`Board::analog_advance`] is used before any
/// [`Board::analog_transient`] call has chosen one: 1 µs. A millisecond time
/// constant gets a thousand steps per tau, comfortably inside the solver's
/// first-order error budget.
pub const ANALOG_DEFAULT_DT_NS: u64 = 1_000;
/// Cap on the steps one [`Board::analog_advance`] may take, so a caller that
/// advances by a second in 1 ns steps is refused rather than left spinning.
const MAX_TRANSIENT_STEPS: u64 = 1_000_000;
/// How many runtime BLE advertisers one circuit's air may hold. The circuit's
/// own beacons are not counted; a guest cannot grow the record without bound.
const MAX_ADVERTISERS: usize = 16;
/// How many GATT links one board may hold at once.
const MAX_GATT_LINKS: usize = 32;
/// The largest raw radio frame a station may put on the shared medium.
const MAX_RADIO_PAYLOAD: usize = 256;
/// How many writes a peripheral may leave unread before the oldest is dropped.
const MAX_PENDING_WRITES: usize = 32;

/// The line rate the observation record draws a UART byte at when nothing
/// declares one. 115 200 is what the ESP32 and AVR boards in this repository
/// boot their console at; a decoder infers the rate from the record anyway.
pub const OBSERVED_UART_BAUD: u32 = 115_200;
/// The SCL rate the observation record draws an I2C transaction at: standard
/// mode, which every device on these boards accepts.
pub const OBSERVED_I2C_HZ: u32 = 100_000;
/// The clock rate the observation record draws an SPI transaction at.
pub const OBSERVED_SPI_HZ: u32 = 1_000_000;
/// CPOL/CPHA of an observed SPI frame. Mode 0 is what the catalog's devices
/// use; a part configured otherwise is still recorded, with its clock and
/// data lines swapped relative to the sample edge.
pub const OBSERVED_SPI_MODE: u8 = 0;

/// A transient run kept across calls.
///
/// The netlist is built once; every step updates `solution`, so reading a node
/// between steps costs a clone and never rebuilds the circuit. Any drive,
/// press, control or configuration change discards the whole run.
struct TransientRun {
    run: litz_analog::Transient,
    circuit: analog::Circuit,
    dt_ns: u64,
    at_ns: Tick,
    solution: AnalogSolution,
    ne555_states: Vec<bool>,
}

/// How often a net is driven two ways at once.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Conflict {
    pub net: u16,
    pub detail: String,
}

/// The line rate each backend configured for a bus, keyed by `(board,
/// controller)`. A byte-level transfer carries no clock of its own, so this is
/// what turns it back into edges at the firmware's timing rather than at a
/// fixed sample rate. A bus with no entry uses the observation defaults above.
#[derive(Clone, Debug, Default)]
struct BusRates {
    uart: BTreeMap<(u16, u8), u32>,
    i2c: BTreeMap<(u16, u8), u32>,
    spi: BTreeMap<(u16, u8), u32>,
}

fn not_found(service: u16, characteristic: u16) -> String {
    format!("the table has no characteristic {service:04x}/{characteristic:04x}")
}

/// One open GATT connection: which central, which advertiser's table, and the
/// characteristics that central subscribed to.
struct GattLink {
    handle: u16,
    central: u16,
    /// The board that owns the table, or `None` for a circuit beacon.
    peripheral: Option<u16>,
    address: [u8; 6],
    subscriptions: Vec<(u16, u16)>,
    notifications: Vec<litz_ble::GattNotification>,
    /// The next connection event, in simulated time. Every request is served
    /// at an event, so a burst of host calls cannot overtake the air.
    next_event: Tick,
}

/// How long after a connection request the first connection event happens.
/// Bluetooth LE calls this the connection delay; 7.5 ms is the value a central
/// programs when it has no estimate for the peripheral's anchor.
pub const CONNECTION_DELAY_NS: u64 = 7_500_000;

/// The connection interval the board uses: 30 ms, the value a central picks
/// when it wants throughput without draining a coin cell.
pub const CONNECTION_INTERVAL_NS: u64 = 30_000_000;

/// How much of an interval an empty connection event occupies: two 150 µs
/// windows, the central's and the peripheral's.
pub const CONNECTION_EVENT_NS: u64 = 300_000;

/// Bytes waiting for a UART peer, by the port that sent them.
type UartWire = BTreeMap<(u16, u8), VecDeque<(Tick, Vec<u8>)>>;

pub struct Board {
    flat: FlatBoard,
    parts: Vec<Box<dyn Part>>,
    /// The shared radio medium. The parts hold clones of this handle, and the
    /// board holds one so the medium outlives every part even when no part is
    /// a radio.
    radios: RadioHubHandle,
    /// Devices that answer transactions instead of pins. The board owns them;
    /// an adapter borrows the board to reach one.
    buses: Buses,
    /// The network behind the access point, when the circuit places a router
    /// part. It belongs to the board, not to any chip adapter, so the same
    /// circuit carries the same network on every backend.
    network: Option<litz_net::NetworkConfig>,
    /// The advertisers the circuit places. Like the network, it belongs to the
    /// board: any radio backend reads it and puts the same beacons in its air.
    bluetooth: litz_ble::BleConfig,
    /// Advertisements a chip started at runtime, with the board index that
    /// owns each. A station hears every advertiser except its own.
    advertised: RefCell<Vec<(u16, litz_ble::Beacon)>>,
    /// Bumped whenever the runtime advertisements change, so a native radio
    /// backend can refresh its scan list without cloning the air every step.
    ble_generation: std::cell::Cell<u64>,
    /// The GATT table each board serves as a peripheral. A table outlives one
    /// advertisement: a guest may register it before it starts advertising.
    gatt: RefCell<BTreeMap<u16, Vec<litz_ble::GattService>>>,
    /// Values written to a table that no board owns (a circuit beacon's), and
    /// the current values of a runtime table once a central has written them.
    gatt_overrides: RefCell<BTreeMap<[u8; 6], Vec<litz_ble::GattService>>>,
    /// Open GATT connections, one per (central, peripheral) pair.
    links: RefCell<Vec<GattLink>>,
    next_link: RefCell<u16>,
    /// Writes each peripheral board has not read yet.
    writes: RefCell<BTreeMap<u16, Vec<litz_ble::GattWrite>>>,
    /// The radio each board registered on the shared medium, if any.
    radio_ids: RefCell<BTreeMap<u16, litz_radio::RadioId>>,
    /// The furthest point in simulated time any station has used the medium.
    /// A station that polls later than its own clock sees frames the air has
    /// already carried, without making the air travel backwards.
    radio_clock: RefCell<Tick>,
    net_level: Vec<Level>,
    /// The chip's drive per `(board, GPIO)`. Board 0 is the one every
    /// existing single-chip backend addresses; a second board's pin with the
    /// same GPIO number is a separate entry because the board index is part
    /// of the key.
    chip_drive: BTreeMap<(u16, u8), Drive>,
    /// The average a pad holds from a running PWM, as the fraction of its
    /// high level. A pad absent from the map is not switching, so its drive
    /// is the level.
    chip_pwm: BTreeMap<(u16, u8), f64>,
    /// A chip's own analog outputs (the ESP32 DAC), in volts, by board and GPIO. A driven
    /// digital level and a PWM average both give way to this on the same pin.
    chip_analog: BTreeMap<(u16, u8), f64>,
    /// The resolved level on each `(board, GPIO)` pad.
    chip_level: BTreeMap<(u16, u8), Level>,
    /// Levels waiting to be reported to a chip, as `(board, GPIO, level)`.
    pending_inputs: Vec<(u16, u8, Level)>,
    conflicts: Vec<Conflict>,
    /// Every net transition since [`Board::start_trace`], for a VCD. Off by
    /// default: recording is opt-in so a CI run pays nothing for it.
    trace: Option<Vec<(Tick, u16, Level)>>,
    /// Pin transitions a peripheral produced behind the pad layer: a UART
    /// byte, an I2C clock, an SPI frame. They are net transitions too, but
    /// they are not produced by a `Drive`, so they live apart from `trace`
    /// and are merged in time order when a probe or a VCD is read.
    observed: Vec<(Tick, u16, Level)>,
    /// The level each net was last observed at, so a line that starts a
    /// transaction from a floating state gets the idle level a pull-up would
    /// have held it at before its first active edge.
    observed_levels: BTreeMap<u16, Level>,
    /// Net levels at the moment tracing started, which is the VCD's time 0.
    trace_initial: Vec<Level>,
    /// The tick the record started at; every channel's first sample.
    trace_started: Tick,
    /// Solved volts on each probed net at every settle, alongside the digital
    /// trace. Only filled while a trace runs, probes exist and analog
    /// co-simulation is on.
    analog_trace: Option<Vec<(Tick, u16, f64)>>,
    /// The points a host asked to watch.
    probes: Vec<Probe>,
    /// The last tick the board settled at. A probe's record starts here.
    now: Tick,
    /// The audio-band sample clock. Active only when a part declares audio;
    /// a board with no sources, amplifiers or speakers never runs it.
    audio: crate::audio::AudioGraph,
    /// Whether analog co-simulation is part of this run. Off by default: a
    /// digital-only board never builds a netlist and never touches the solver.
    analog: bool,
    /// Rail voltages and part models the analog view uses.
    analog_config: AnalogConfig,
    /// Vendor subcircuits bound to parts, used by the fidelity deck only.
    vendor_models: VendorRegistry,
    /// The last solved operating point, cleared whenever a drive or a host
    /// control changes. Inside a `RefCell` so an ADC read through `&self`
    /// (which is how `analog_inputs` is called) can still reuse it.
    analog_cache: RefCell<Option<AnalogSolution>>,
    /// The live transient run, if the board is in transient mode. `None` means
    /// DC mode, which is the default and the only mode the digital runtime
    /// needs.
    analog_transient: Option<TransientRun>,
    /// Line rates the backends configured, so a reconstructed waveform follows
    /// the firmware rather than a fixed sample rate.
    bus_rates: BusRates,
    /// The pads each chip assigned to a UART port. Two boards can be wired
    /// straight to each other with no part on the bus, so finding the far end
    /// of a transmission means resolving the sender's TX pads through the
    /// netlist to another chip's RX pad.
    uart_pins: BTreeMap<(u16, u8), UartPins>,
    /// Bytes one board's UART sent onto a wire that ends at another board's
    /// receiver, stamped with the tick they arrive. The receiver drains them
    /// the next time it polls.
    uart_wire: UartWire,
    /// When each pad's UART line is free again, keyed by `(board, GPIO)`.
    /// A firmware that writes a burst of bytes hands them over in one call,
    /// but the line still takes ten bit times per byte; this is what keeps a
    /// reconstructed waveform from stacking the whole burst at one tick.
    uart_pin_end: BTreeMap<(u16, u8), Tick>,
    /// Each board's own power switch, in board order. It starts at the
    /// diagram's `power` attribute and a host can flip it at runtime.
    power_switch: Vec<bool>,
    /// Each board's powered state, recomputed from the switch and from the
    /// level an external supply holds on the board's VSYS/VBUS pin.
    powered: Vec<bool>,
}

/// The pads a chip routed a UART port to, as the firmware configured them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UartPins {
    /// One bit per GPIO the port transmits on.
    pub tx: u64,
    /// The GPIO the port receives on, if one is assigned.
    pub rx: Option<u8>,
}

impl Board {
    /// A board with its own private radio medium.
    pub fn new(flat: FlatBoard) -> Result<Self, BuildError> {
        Self::new_with_radios(flat, RadioHub::shared())
    }

    /// A board on a caller-supplied medium.
    ///
    /// Two boards given one hub are two independent chips in one radio
    /// neighbourhood: a packet a part on the first sends is heard by a part on
    /// the second when their networks, channels and addresses agree. The board
    /// keeps the handle alive for as long as its parts live.
    pub fn new_with_radios(flat: FlatBoard, radios: RadioHubHandle) -> Result<Self, BuildError> {
        let controls = amps::AudioControls::new(&flat);
        let parts = flat
            .parts
            .iter()
            .map(|part| build_part(part, &radios, &controls))
            .collect::<Result<Vec<_>, _>>()?;
        let buses = devices::build_with_controls(&flat, &controls)?;
        let network = crate::network_parts::board_network(&flat.parts)?;
        let bluetooth = crate::ble_parts::config(&flat.parts)?;
        let power_switch = flat.board_power.clone();
        let analog_config = AnalogConfig::default();
        let mut audio = crate::audio::AudioGraph::build(&flat, &parts, &analog_config);
        audio.start();
        let mut board = Self {
            net_level: vec![Level::HighZ; flat.nets.len()],
            powered: power_switch.clone(),
            power_switch,
            flat,
            parts,
            audio,
            radios,
            buses,
            network,
            bluetooth,
            advertised: RefCell::new(Vec::new()),
            ble_generation: std::cell::Cell::new(0),
            gatt: RefCell::new(BTreeMap::new()),
            gatt_overrides: RefCell::new(BTreeMap::new()),
            links: RefCell::new(Vec::new()),
            next_link: RefCell::new(1),
            writes: RefCell::new(BTreeMap::new()),
            radio_ids: RefCell::new(BTreeMap::new()),
            radio_clock: RefCell::new(0),
            chip_drive: BTreeMap::new(),
            chip_pwm: BTreeMap::new(),
            chip_analog: BTreeMap::new(),
            chip_level: BTreeMap::new(),
            pending_inputs: Vec::new(),
            conflicts: Vec::new(),
            trace: None,
            observed: Vec::new(),
            observed_levels: BTreeMap::new(),
            trace_initial: Vec::new(),
            trace_started: 0,
            analog_trace: None,
            probes: Vec::new(),
            now: 0,
            analog: false,
            analog_config,
            vendor_models: VendorRegistry::new(),
            analog_cache: RefCell::new(None),
            analog_transient: None,
            bus_rates: BusRates::default(),
            uart_pins: BTreeMap::new(),
            uart_wire: BTreeMap::new(),
            uart_pin_end: BTreeMap::new(),
        };
        board.settle(0);
        // The first settle produced the board's initial input levels; they are
        // still pending so an adapter that attaches afterwards applies them.
        Ok(board)
    }

    pub fn flat(&self) -> &FlatBoard {
        &self.flat
    }

    /// The radio medium this board and its parts share.
    pub fn radios(&self) -> &RadioHubHandle {
        &self.radios
    }

    /// The network the circuit's router part describes, when it has one.
    /// The Bluetooth advertisers the circuit places, in board order. `None`
    /// means the diagram has none, so no backend turns a controller on.
    /// Put an advertisement on the air from `board`.
    ///
    /// The circuit's beacons are static; this is the runtime half, so a custom
    /// chip can be an advertiser rather than only a scanner. Addresses are
    /// unique across the air, and the number of live advertisers is bounded so
    /// a guest cannot grow the record without limit.
    pub fn advertise(&self, board: u16, beacon: litz_ble::Beacon) -> Result<(), String> {
        let mut advertised = self.advertised.borrow_mut();
        if advertised.len() >= MAX_ADVERTISERS {
            return Err(format!(
                "the air already carries {MAX_ADVERTISERS} runtime advertisers"
            ));
        }
        if self
            .bluetooth
            .beacons
            .iter()
            .chain(advertised.iter().map(|(_, beacon)| beacon))
            .any(|other| other.address == beacon.address)
        {
            return Err(format!("{} is already advertising", beacon.address_text()));
        }
        advertised.push((board, beacon));
        self.ble_generation.set(self.ble_generation.get() + 1);
        Ok(())
    }

    /// Stop one board's advertisement on `address`. Stopping an address that
    /// is not advertising is a no-op, as the host contract says.
    pub fn stop_advertising(&self, board: u16, address: &[u8]) {
        if address.len() != 6 {
            return;
        }
        let before = self.advertised.borrow().len();
        self.advertised
            .borrow_mut()
            .retain(|(owner, beacon)| !(*owner == board && beacon.address.as_slice() == address));
        if self.advertised.borrow().len() != before {
            self.ble_generation.set(self.ble_generation.get() + 1);
        }
    }

    /// A counter that changes whenever a runtime advertisement starts or
    /// stops. A backend that mirrors the air into a native controller compares
    /// it each step instead of cloning the beacon list.
    pub fn ble_generation(&self) -> u64 {
        self.ble_generation.get()
    }

    /// What a station on `board` hears: the circuit's advertisers plus every
    /// runtime advertisement another board started, in address order.
    pub fn ble_air(&self, board: u16) -> Vec<litz_ble::Beacon> {
        let mut air = self.bluetooth.beacons.clone();
        air.extend(
            self.advertised
                .borrow()
                .iter()
                .filter(|(owner, _)| *owner != board)
                .map(|(_, beacon)| beacon.clone()),
        );
        air.sort_by_key(|beacon| beacon.address);
        air
    }

    pub fn bluetooth(&self) -> Option<&litz_ble::BleConfig> {
        (!self.bluetooth.is_empty()).then_some(&self.bluetooth)
    }

    /// Register the GATT table `board` serves as a peripheral. The table is
    /// kept apart from any advertisement, so a guest may register it before
    /// calling `ble-advertise` and replace it later.
    pub fn set_gatt(&self, board: u16, services: Vec<litz_ble::GattService>) -> Result<(), String> {
        if services.len() > litz_ble::MAX_SERVICES {
            return Err(format!(
                "a GATT table holds at most {} services",
                litz_ble::MAX_SERVICES
            ));
        }
        for service in &services {
            if service.characteristics.len() > litz_ble::MAX_CHARACTERISTICS {
                return Err(format!(
                    "service {:04x} holds at most {} characteristics",
                    service.uuid,
                    litz_ble::MAX_CHARACTERISTICS
                ));
            }
            for characteristic in &service.characteristics {
                if characteristic.value.len() > litz_ble::MAX_VALUE {
                    return Err(format!(
                        "characteristic {:04x} is {} bytes; the limit is {}",
                        characteristic.uuid,
                        characteristic.value.len(),
                        litz_ble::MAX_VALUE
                    ));
                }
            }
        }
        self.gatt.borrow_mut().insert(board, services);
        Ok(())
    }

    /// The table `board` serves, as registered.
    pub fn gatt_table(&self, board: u16) -> Vec<litz_ble::GattService> {
        self.gatt.borrow().get(&board).cloned().unwrap_or_default()
    }

    /// Connect to the advertiser at `address` from the station on `central`.
    ///
    /// The table is the advertiser's: a circuit beacon's `gatt` attribute, or
    /// the table its owning board registered. An advertiser without a table is
    /// a pure beacon and refuses the connection, as a real one would.
    pub fn gatt_connect(&self, central: u16, address: &[u8]) -> Result<u16, String> {
        let address: [u8; 6] = address
            .try_into()
            .map_err(|_| "a BLE address is six octets, least significant first")?;
        let air = self.ble_air(central);
        let Some(beacon) = air.iter().find(|beacon| beacon.address == address) else {
            return Err(format!(
                "{} is not advertising in range",
                litz_ble::address_text(&address)
            ));
        };
        let peripheral = self
            .advertised
            .borrow()
            .iter()
            .find(|(_, advertisement)| advertisement.address == address)
            .map(|(owner, _)| *owner);
        let table = self.gatt_current(&address, peripheral);
        if table.is_empty() {
            return Err(format!(
                "{} is a beacon; it does not accept connections",
                beacon.address_text()
            ));
        }
        if self.links.borrow().len() >= MAX_GATT_LINKS {
            return Err(format!(
                "the air already carries {MAX_GATT_LINKS} GATT links"
            ));
        }
        let handle = self.free_link_handle();
        self.links.borrow_mut().push(GattLink {
            handle,
            central,
            peripheral,
            address,
            subscriptions: Vec::new(),
            notifications: Vec::new(),
            next_event: 0,
        });
        Ok(handle)
    }

    /// Move `handle` to its next connection event and say how much simulated
    /// time that costs the central: the wait until the event plus the air the
    /// request and its response occupy.
    ///
    /// A connection is not a pipe. Every ATT request rides one connection
    /// event, events repeat once per interval, and a guest that issues two
    /// reads back to back waits a whole interval between them. A host that
    /// calls this after each GATT operation spends the result through its own
    /// clock, so the timing is visible in a trace, in the guest's timers and
    /// in the pcap rather than collapsing to zero.
    pub fn gatt_advance(&self, central: u16, handle: u16, now: Tick) -> u64 {
        let mut links = self.links.borrow_mut();
        let Some(link) = links
            .iter_mut()
            .find(|link| link.handle == handle && link.central == central)
        else {
            return 0;
        };
        let event = link.next_event.max(now);
        link.next_event = event.saturating_add(CONNECTION_INTERVAL_NS);
        (event - now).saturating_add(CONNECTION_EVENT_NS)
    }

    /// When the next connection event on `handle` starts, without moving it.
    /// A central that signed a value or is polling notifications uses this to
    /// wait for the event that carries it.
    pub fn gatt_next_event(&self, central: u16, handle: u16) -> Option<Tick> {
        self.links
            .borrow()
            .iter()
            .find(|link| link.handle == handle && link.central == central)
            .map(|link| link.next_event)
    }

    /// Close one connection.
    pub fn gatt_disconnect(&self, central: u16, handle: u16) -> Result<(), String> {
        let mut links = self.links.borrow_mut();
        let Some(index) = links
            .iter()
            .position(|link| link.handle == handle && link.central == central)
        else {
            return Err(format!("no connection {handle} on this station"));
        };
        links.remove(index);
        Ok(())
    }

    /// The services and characteristics of a connection, without values.
    pub fn gatt_discover(
        &self,
        central: u16,
        handle: u16,
    ) -> Result<Vec<litz_ble::GattService>, String> {
        let (address, peripheral) = self.link(central, handle)?;
        Ok(litz_ble::gatt::discovery(
            &self.gatt_current(&address, peripheral),
        ))
    }

    /// Read one characteristic.
    pub fn gatt_read(
        &self,
        central: u16,
        handle: u16,
        service: u16,
        characteristic: u16,
    ) -> Result<Vec<u8>, String> {
        let (address, peripheral) = self.link(central, handle)?;
        let table = self.gatt_current(&address, peripheral);
        let found = litz_ble::gatt::characteristic(&table, service, characteristic)
            .ok_or_else(|| not_found(service, characteristic))?;
        if !found.readable() {
            return Err(format!(
                "{service:04x}/{characteristic:04x} is not readable"
            ));
        }
        Ok(found.value.clone())
    }

    /// Write one characteristic. The peripheral reads the write through
    /// [`Board::gatt_take_writes`].
    pub fn gatt_write(
        &self,
        central: u16,
        handle: u16,
        service: u16,
        characteristic: u16,
        value: &[u8],
    ) -> Result<(), String> {
        if value.len() > litz_ble::MAX_VALUE {
            return Err(format!(
                "a write is {} bytes; the limit is {}",
                value.len(),
                litz_ble::MAX_VALUE
            ));
        }
        let (address, peripheral) = self.link(central, handle)?;
        let mut table = self.gatt_current(&address, peripheral);
        let found = litz_ble::gatt::characteristic(&table, service, characteristic)
            .ok_or_else(|| not_found(service, characteristic))?;
        if !found.writable() {
            return Err(format!(
                "{service:04x}/{characteristic:04x} is not writable"
            ));
        }
        litz_ble::gatt::set_value(&mut table, service, characteristic, value.to_vec());
        self.gatt_overrides.borrow_mut().insert(address, table);
        if let Some(owner) = peripheral {
            let mut writes = self.writes.borrow_mut();
            let queue = writes.entry(owner).or_default();
            if queue.len() >= MAX_PENDING_WRITES {
                queue.remove(0);
            }
            queue.push(litz_ble::GattWrite {
                service,
                characteristic,
                value: value.to_vec(),
            });
        }
        Ok(())
    }

    /// Subscribe to (or stop subscribing to) a characteristic's notifications.
    pub fn gatt_subscribe(
        &self,
        central: u16,
        handle: u16,
        service: u16,
        characteristic: u16,
        enabled: bool,
    ) -> Result<(), String> {
        let (address, peripheral) = self.link(central, handle)?;
        let table = self.gatt_current(&address, peripheral);
        let found = litz_ble::gatt::characteristic(&table, service, characteristic)
            .ok_or_else(|| not_found(service, characteristic))?;
        if enabled && !found.notifiable() {
            return Err(format!(
                "{service:04x}/{characteristic:04x} does not notify"
            ));
        }
        let mut links = self.links.borrow_mut();
        let link = links
            .iter_mut()
            .find(|link| link.handle == handle && link.central == central)
            .ok_or_else(|| format!("no connection {handle} on this station"))?;
        link.subscriptions
            .retain(|subscription| *subscription != (service, characteristic));
        if enabled {
            link.subscriptions.push((service, characteristic));
        }
        Ok(())
    }

    /// Notifications received on a connection since the last call.
    pub fn gatt_notifications(
        &self,
        central: u16,
        handle: u16,
    ) -> Result<Vec<litz_ble::GattNotification>, String> {
        let mut links = self.links.borrow_mut();
        let link = links
            .iter_mut()
            .find(|link| link.handle == handle && link.central == central)
            .ok_or_else(|| format!("no connection {handle} on this station"))?;
        Ok(std::mem::take(&mut link.notifications))
    }

    /// Writes centrals made to `board`'s table since the last call.
    pub fn gatt_take_writes(&self, board: u16) -> Vec<litz_ble::GattWrite> {
        self.writes.borrow_mut().remove(&board).unwrap_or_default()
    }

    /// Notify every subscribed central that `board`'s characteristic changed.
    pub fn gatt_notify(
        &self,
        board: u16,
        service: u16,
        characteristic: u16,
        value: &[u8],
    ) -> Result<(), String> {
        if value.len() > litz_ble::MAX_VALUE {
            return Err(format!(
                "a notification is {} bytes; the limit is {}",
                value.len(),
                litz_ble::MAX_VALUE
            ));
        }
        let mut table = self.gatt_table(board);
        if table.is_empty() {
            return Err("this station has no GATT table".into());
        }
        let found = litz_ble::gatt::characteristic(&table, service, characteristic)
            .ok_or_else(|| not_found(service, characteristic))?;
        if !found.notifiable() {
            return Err(format!(
                "{service:04x}/{characteristic:04x} does not notify"
            ));
        }
        litz_ble::gatt::set_value(&mut table, service, characteristic, value.to_vec());
        self.gatt.borrow_mut().insert(board, table);

        // Every open link owns a copy of its peripheral's current values, so a
        // central that already wrote sees the notification's value too.
        let addresses: Vec<[u8; 6]> = self
            .links
            .borrow()
            .iter()
            .filter(|link| link.peripheral == Some(board))
            .map(|link| link.address)
            .collect();
        for address in &addresses {
            let mut current = self.gatt_current(address, Some(board));
            litz_ble::gatt::set_value(&mut current, service, characteristic, value.to_vec());
            self.gatt_overrides.borrow_mut().insert(*address, current);
        }
        let mut links = self.links.borrow_mut();
        for link in links.iter_mut() {
            if link.peripheral != Some(board) {
                continue;
            }
            if link.subscriptions.contains(&(service, characteristic)) {
                link.notifications.push(litz_ble::GattNotification {
                    service,
                    characteristic,
                    value: value.to_vec(),
                });
                // A central that does not poll yet cannot grow the queue.
                if link.notifications.len() > MAX_PENDING_WRITES {
                    link.notifications.remove(0);
                }
            }
        }
        Ok(())
    }

    /// Register `board` as a station on the shared packet medium, or retune
    /// the one it already has. A custom chip uses this to put raw frames on
    /// the same air the nRF24, SX1276 and AT86RF233 parts share.
    pub fn radio_configure(
        &self,
        board: u16,
        network: &str,
        channel: u16,
        address: &[u8],
    ) -> Result<(), String> {
        if network.is_empty() {
            return Err("a radio needs a network name".into());
        }
        if network.len() > 32 {
            return Err("a network name is at most 32 bytes".into());
        }
        if address.len() > 8 {
            return Err("a radio address is at most eight bytes".into());
        }
        let mut ids = self.radio_ids.borrow_mut();
        let mut hub = self.radios.borrow_mut();
        match ids.get(&board) {
            Some(id) => {
                hub.set_network(*id, network.to_string());
                hub.set_channel(*id, channel);
                hub.set_address(*id, address.to_vec());
            }
            None => {
                let id = hub.register(litz_radio::RadioConfig {
                    network: network.to_string(),
                    channel,
                    address: address.to_vec(),
                    power_dbm: 0,
                    range_m: None,
                });
                ids.insert(board, id);
            }
        }
        Ok(())
    }

    /// Put one raw frame on the air at `now`. `airtime_ns` is the caller's
    /// modulation result, as it is for every other part on this medium.
    pub fn radio_send(
        &self,
        board: u16,
        bytes: &[u8],
        to: Option<&[u8]>,
        airtime_ns: u64,
        now: Tick,
    ) -> Result<(), String> {
        if bytes.is_empty() {
            return Err("a radio frame is at least one byte".into());
        }
        if bytes.len() > MAX_RADIO_PAYLOAD {
            return Err(format!(
                "a radio frame is at most {MAX_RADIO_PAYLOAD} bytes"
            ));
        }
        if let Some(to) = to
            && to.len() > 8
        {
            return Err("a radio address is at most eight bytes".into());
        }
        let id =
            *self.radio_ids.borrow().get(&board).ok_or_else(|| {
                "this station has no radio; call radio-configure first".to_string()
            })?;
        self.radios
            .borrow_mut()
            .transmit(id, now, bytes, airtime_ns, to)
            .ok_or_else(|| "the radio is not registered on the medium".to_string())?;
        let end = now.saturating_add(airtime_ns);
        let mut clock = self.radio_clock.borrow_mut();
        *clock = (*clock).max(end);
        Ok(())
    }

    /// The furthest point in simulated time any station has used the medium.
    pub fn radio_clock(&self) -> Tick {
        *self.radio_clock.borrow()
    }

    /// Frames that have finished by `now` and are addressed to `board`,
    /// with the sender's address alongside each one.
    pub fn radio_receive(&self, board: u16, now: Tick) -> Vec<(Vec<u8>, litz_radio::Packet)> {
        let ids = self.radio_ids.borrow();
        let Some(id) = ids.get(&board).copied() else {
            return Vec::new();
        };
        let mut hub = self.radios.borrow_mut();
        let packets = hub.inbox(id, now);
        packets
            .into_iter()
            .map(|packet| {
                let from = hub
                    .config(packet.from)
                    .map(|config| config.address.clone())
                    .unwrap_or_default();
                (from, packet)
            })
            .collect()
    }

    fn link(&self, central: u16, handle: u16) -> Result<([u8; 6], Option<u16>), String> {
        self.links
            .borrow()
            .iter()
            .find(|link| link.handle == handle && link.central == central)
            .map(|link| (link.address, link.peripheral))
            .ok_or_else(|| format!("no connection {handle} on this station"))
    }

    fn gatt_current(
        &self,
        address: &[u8; 6],
        peripheral: Option<u16>,
    ) -> Vec<litz_ble::GattService> {
        if let Some(table) = self.gatt_overrides.borrow().get(address) {
            return table.clone();
        }
        if let Some(owner) = peripheral
            && let Some(table) = self.gatt.borrow().get(&owner)
        {
            return table.clone();
        }
        self.bluetooth
            .beacons
            .iter()
            .find(|beacon| &beacon.address == address)
            .map(|beacon| beacon.gatt.clone())
            .unwrap_or_default()
    }

    fn free_link_handle(&self) -> u16 {
        let mut next = self.next_link.borrow_mut();
        loop {
            let handle = (*next).max(1);
            *next = handle.wrapping_add(1).max(1);
            if !self.links.borrow().iter().any(|link| link.handle == handle) {
                return handle;
            }
        }
    }

    pub fn network(&self) -> Option<&litz_net::NetworkConfig> {
        self.network.as_ref()
    }

    /// Replace the network the board carries, which is how a runner attaches
    /// a capture or a `--wifi` override before any chip is built.
    pub fn set_network(&mut self, network: litz_net::NetworkConfig) {
        self.network = Some(network);
    }

    /// The earliest tick at which a part wants its own clock moved.
    ///
    /// An adapter that only pushes pin changes never needs this; one that
    /// schedules chip work (a QEMU-style backend, or the esp32sim bus) uses it
    /// to know when to call [`Board::advance_to`].
    pub fn next_event(&self) -> Option<Tick> {
        self.parts.iter().filter_map(|part| part.next_event()).min()
    }

    /// The next tick the audio graph wants a sample. `None` for a board with
    /// no audio parts. Deliberately kept out of [`Board::next_event`], which
    /// is the chip's digital schedule: an adapter that only pushes pin changes
    /// should not have to wake up 48 000 times a second, while `advance_to`
    /// still interleaves the samples between the digital events it is given.
    pub fn next_audio_event(&self) -> Option<Tick> {
        self.audio.next_event()
    }

    /// Whether the board carries an audio path at all.
    pub fn audio_enabled(&self) -> bool {
        self.audio.is_active()
    }

    /// The rate of the board's audio sample clock, in hertz.
    pub fn audio_rate(&self) -> u32 {
        crate::audio::RATE_HZ
    }

    /// Record the voltage between a part's output pins for the rest of the
    /// run. With no id, the first speaker is used, then the first part with
    /// a named analog audio output. A part with a named left and right output is
    /// recorded as interleaved stereo, which
    /// [`Board::audio_channels`] reports. A circuit with no audio path is an
    /// error rather than an empty file.
    pub fn start_audio_capture(&mut self, part: Option<&str>) -> Result<(), String> {
        if !self.audio.is_active() {
            return Err("the circuit has no audio part to record".into());
        }
        self.audio.select_capture(&self.flat, part)
    }

    /// The samples recorded so far, as signed 16-bit PCM at
    /// [`Board::audio_rate`], mono or interleaved stereo as
    /// [`Board::audio_channels`] reports. Takes them out of the recorder, so a
    /// caller writes the file once.
    pub fn take_audio(&mut self) -> Option<Vec<i16>> {
        self.audio.take_capture()
    }

    /// How many samples the recorder holds, without taking them.
    pub fn audio_samples(&self) -> usize {
        self.audio.capture_len()
    }

    /// How many channels the recorder writes: 1 for mono, 2 for interleaved
    /// stereo.
    pub fn audio_channels(&self) -> u8 {
        self.audio.channels()
    }

    /// Move every part's own clock forward to `now`.
    ///
    /// Advancing can change a part's drive, which changes a net, which can
    /// schedule another event in the same window; the loop repeats until no
    /// part has work due. Every round settles at `now`, so a chip reading its
    /// inputs afterwards sees the final levels rather than an intermediate
    /// one. A part that never stops asking for the past is cut off after
    /// [`MAX_ADVANCE_ROUNDS`] and reported as a board conflict.
    pub fn advance_to(&mut self, now: Tick) {
        for _ in 0..MAX_ADVANCE_ROUNDS {
            let part_at = self.next_event().filter(|at| *at <= now);
            let audio_at = self.audio.next_event().filter(|at| *at <= now);
            let at = match (part_at, audio_at) {
                (None, None) => return,
                // With no digital event left in the window, the remaining
                // samples are due in one uninterrupted run. Taking them one
                // at a time would spend the round budget on the clock.
                (None, Some(_)) => {
                    self.advance_audio(now);
                    return;
                }
                // The next thing due is a digital event. Every audio sample
                // before it sees the same part state, so take them in one
                // run instead of waking once per sample. A board with a few
                // tone generators otherwise spends the whole round budget on
                // the sample clock.
                (Some(at), Some(audio)) if audio < at => {
                    self.advance_audio(at);
                    continue;
                }
                (Some(at), _) => at,
            };
            if audio_at == Some(at) {
                self.advance_audio(at);
            }
            // Move only the parts that are due at the earliest tick, then
            // settle there. Doing them one tick at a time is what keeps two
            // events in the same call from collapsing into the later one in a
            // waveform or in a chip's input queue.
            for part in self.parts.iter_mut() {
                while let Some(next) = part.next_event() {
                    if next > at {
                        break;
                    }
                    part.advance(next);
                }
            }
            // A part's own clock is a drive change like any other, so the
            // cached operating point belongs to the old state. A transient run
            // keeps its history: its steps are the caller's to take.
            self.analog_cache.get_mut().take();
            self.settle(at);
        }
        self.conflicts.push(Conflict {
            net: u16::MAX,
            detail: "a part kept scheduling events in the past".into(),
        });
    }

    /// Run the audio sample clock up to `now`.
    fn advance_audio(&mut self, now: Tick) {
        let flat = &self.flat;
        let chip_analog = &self.chip_analog;
        let config = &self.analog_config;
        self.audio
            .advance_to(now, &mut self.parts, flat, chip_analog, config);
    }

    /// Whether this board participates in analog co-simulation.
    pub fn analog_enabled(&self) -> bool {
        self.analog
    }

    /// Whether analog co-simulation is on. A short alias for
    /// [`Board::analog_enabled`].
    pub fn analog(&self) -> bool {
        self.analog
    }

    /// Turn analog co-simulation on or off.
    ///
    /// Off is the default and the fast path: the digital runtime behaves
    /// exactly as it always has and no netlist is ever built. On makes
    /// [`Board::analog_inputs`] prefer a solved node voltage for an analog
    /// pin, and [`Board::state`] report an LED from its solved current.
    pub fn set_analog(&mut self, enabled: bool) {
        self.analog = enabled;
        // Turning analog off (or on) starts a fresh analog view: a transient
        // history belongs to the old mode and cannot be resumed.
        self.clear_analog();
    }

    /// A board with analog co-simulation already enabled, for a one-expression
    /// construction.
    pub fn with_analog(mut self, enabled: bool) -> Self {
        self.analog = enabled;
        self
    }

    /// Whether a transient is live. False is DC mode, the default.
    pub fn analog_transient_active(&self) -> bool {
        self.analog_transient.is_some()
    }

    /// The simulated time of the live transient, in nanoseconds. `None` in DC
    /// mode.
    pub fn analog_time(&self) -> Option<Tick> {
        self.analog_transient.as_ref().map(|run| run.at_ns)
    }

    /// Advance the analog transient by one step of `dt_ns` nanoseconds and
    /// return the new node voltages.
    ///
    /// The first call starts a zero-state transient (every node at 0 V, every
    /// inductor at 0 A) from the board's current wiring and drives, so a
    /// capacitor charges from discharged rather than from its DC steady state.
    /// Every later call continues the same run; only the step size, a drive,
    /// a press, a control or a configuration change starts a new one. To step
    /// without owning the step-size choice, use [`Board::analog_advance`].
    pub fn analog_transient(&mut self, dt_ns: u64) -> Result<AnalogSolution, String> {
        if dt_ns == 0 {
            return Err("analog: a transient step must be a positive number of nanoseconds".into());
        }
        let restart = match &self.analog_transient {
            Some(run) => run.dt_ns != dt_ns,
            None => true,
        };
        if restart {
            self.start_transient(dt_ns)?;
        }
        self.step_transient(dt_ns)
    }

    /// Advance the analog transient to `to_ns`, stepping in equal `dt` slices,
    /// and return the new node voltages.
    ///
    /// `to_ns` is the chip's time, so an adapter calls this with the tick it
    /// has just reached. The run keeps its own clock, starting at 0 when
    /// transient mode begins; `to_ns` is that clock's time. The step size is
    /// the one chosen by the most recent [`Board::analog_transient`], or
    /// [`ANALOG_DEFAULT_DT_NS`] if none was chosen. The final slice is
    /// shortened so the run lands exactly on `to_ns`. Asking for an earlier
    /// time is an error; asking for the current time is a no-op that returns
    /// the last solution.
    pub fn analog_advance(&mut self, to_ns: Tick) -> Result<AnalogSolution, String> {
        if self.analog_transient.is_none() {
            self.start_transient(ANALOG_DEFAULT_DT_NS)?;
        }
        let at_ns = self
            .analog_transient
            .as_ref()
            .map(|run| run.at_ns)
            .unwrap_or(0);
        if to_ns < at_ns {
            return Err(format!(
                "analog: cannot advance the transient backwards from {at_ns} ns to {to_ns} ns"
            ));
        }
        let mut steps = 0u64;
        while let Some((at_ns, dt_ns)) = self.transient_clock() {
            if at_ns >= to_ns {
                break;
            }
            let step = (to_ns - at_ns).min(dt_ns);
            self.step_transient(step)?;
            steps += 1;
            if steps > MAX_TRANSIENT_STEPS {
                return Err(format!(
                    "analog: advancing to {to_ns} ns needs more than {MAX_TRANSIENT_STEPS} steps; \
                     call analog_transient with a larger step"
                ));
            }
        }
        self.sample_analog(to_ns);
        self.analog_transient
            .as_ref()
            .map(|run| run.solution.clone())
            .ok_or_else(|| "analog: the transient did not start".to_string())
    }

    /// The live transient's time and step size, copied out so a stepping loop
    /// does not hold a borrow of the run it is about to advance.
    fn transient_clock(&self) -> Option<(Tick, u64)> {
        self.analog_transient
            .as_ref()
            .map(|run| (run.at_ns, run.dt_ns))
    }

    /// Build a fresh zero-state transient from the current wiring and drives.
    fn start_transient(&mut self, dt_ns: u64) -> Result<(), String> {
        let driven = self.analog_sources();
        let circuit = analog::build_operating(
            &self.flat,
            &self.chip_drive,
            &self.chip_pwm,
            &self.chip_analog,
            &self.parts,
            &self.analog_config,
            true,
            &self.powered,
            &driven,
        )?;
        let run = litz_analog::Transient::with_zero_state(circuit.netlist())
            .map_err(|e| format!("analog: the transient could not start: {e}"))?;
        let solution = circuit.initial_solution();
        let ne555_states = vec![false; circuit.ne555s().len()];
        self.analog_transient = Some(TransientRun {
            run,
            circuit,
            dt_ns,
            at_ns: 0,
            solution,
            ne555_states,
        });
        Ok(())
    }

    /// Step the live transient by `dt_ns`, if there is one.
    fn step_transient(&mut self, dt_ns: u64) -> Result<AnalogSolution, String> {
        let config = self.analog_config;
        let run = self
            .analog_transient
            .as_mut()
            .ok_or_else(|| "analog: no transient is running".to_string())?;
        if !run.ne555_states.is_empty() {
            let mut src_updates: Vec<(litz_analog::ElementId, f64)> = Vec::new();
            let mut res_updates: Vec<(litz_analog::ElementId, f64)> = Vec::new();
            {
                let prev_v = run.run.solution().map(|s| s.node_volts.as_slice());
                let node_v = |node: Option<usize>| -> Option<f64> {
                    let n = node?;
                    prev_v.and_then(|v| v.get(n).copied())
                };
                for (idx, inst) in run.circuit.ne555s().iter().enumerate() {
                    let v_vcc = node_v(inst.vcc).unwrap_or(5.0);
                    let v_gnd = node_v(inst.gnd).unwrap_or(0.0);
                    let v_ctrl = node_v(inst.ctrl)
                        .unwrap_or_else(|| v_gnd + (2.0 / 3.0) * (v_vcc - v_gnd));
                    let v_trig_th = v_gnd + 0.5 * (v_ctrl - v_gnd);
                    let v_trig = node_v(inst.trig).unwrap_or(v_vcc);
                    let v_thres = node_v(inst.thres).unwrap_or(v_gnd);
                    let v_reset = node_v(inst.reset).unwrap_or(v_vcc);
                    let q = &mut run.ne555_states[idx];
                    if v_reset < v_gnd + 0.7 {
                        *q = false;
                    } else if v_trig < v_trig_th {
                        *q = true;
                    } else if v_thres > v_ctrl {
                        *q = false;
                    }
                    if let Some(src) = inst.out_source {
                        let out_v = if *q { (v_vcc - v_gnd - 0.1).max(0.0) } else { 0.05 };
                        src_updates.push((src, out_v));
                    }
                    if let Some(res) = inst.disch_res {
                        let disch_ohms = if *q { 1e9 } else { 10.0 };
                        res_updates.push((res, disch_ohms));
                    }
                }
            }
            for (src, out_v) in src_updates {
                let _ = run.run.set_source_voltage(src, out_v);
            }
            for (res, disch_ohms) in res_updates {
                let _ = run.run.set_resistance(res, disch_ohms);
            }
        }
        let solved = run
            .run
            .step(dt_ns as f64 * 1e-9)
            .map_err(|e| run.circuit.describe_error(&e))?;
        run.at_ns = run
            .at_ns
            .checked_add(dt_ns)
            .ok_or_else(|| "analog: transient time overflowed".to_string())?;
        run.solution = run.circuit.solution(&solved, &config);
        Ok(run.solution.clone())
    }

    /// Drop the cached DC solution and any transient history.
    ///
    /// This is the circuit-invalidation rule in one place: a new chip drive, a
    /// press, a control change or a configuration change makes every earlier
    /// voltage stale, and a transient may not splice old state onto new
    /// topology.
    fn clear_analog(&mut self) {
        self.analog_cache.get_mut().take();
        self.analog_transient = None;
    }

    /// The rail and driver values the analog view uses.
    pub fn analog_config(&self) -> AnalogConfig {
        self.analog_config
    }

    /// Replace the analog configuration and drop any cached solution or transient.
    pub fn set_analog_config(&mut self, config: AnalogConfig) {
        self.analog_config = config;
        self.clear_analog();
    }

    /// The vendor models bound to this board's parts.
    pub fn vendor_models(&self) -> &VendorRegistry {
        &self.vendor_models
    }

    /// Bind a vendor subcircuit to a part for the fidelity deck. The
    /// built-in element for that part is left out of the deck, so the
    /// vendor model and the built-in model never both drive it.
    pub fn set_vendor_model(&mut self, model: VendorModel) {
        self.vendor_models.insert(model);
    }

    /// Remove a part's vendor binding. Returns whether one was bound.
    pub fn remove_vendor_model(&mut self, target: &str) -> bool {
        self.vendor_models.remove(target)
    }

    /// Build a SPICE deck from the board's current circuit and run its
    /// operating point through [`litz_spice`].
    ///
    /// The circuit is the one the fast analog solver would see: current
    /// chip drives, part positions, regulator folds and vendor
    /// bindings. The deck and the solution are returned together
    /// because the solution addresses deck nodes, which the deck maps
    /// back to flat nets.
    pub fn fidelity_op(&self) -> Result<(FidelityDeck, Solution), String> {
        let deck = self.fidelity_deck()?;
        let op = deck.deck.op().map_err(|error| error.to_string())?;
        Ok((deck, op.solution))
    }

    /// Build the fidelity deck without running it, for export or for an
    /// analysis [`litz_spice::SpiceDeck`] exposes directly.
    pub fn fidelity_deck(&self) -> Result<FidelityDeck, String> {
        let driven = self.analog_sources();
        let circuit = analog::build_operating(
            &self.flat,
            &self.chip_drive,
            &self.chip_pwm,
            &self.chip_analog,
            &self.parts,
            &self.analog_config,
            false,
            &self.powered,
            &driven,
        )
        .or_else(|_| {
            // The fast solver may not converge on a circuit the fidelity
            // engine can still describe (a source loop is a valid deck
            // error, but a floating network is not). Fall back to the
            // unfolded circuit: the deck still describes every element.
            analog::build_unfolded(
                &self.flat,
                &self.chip_drive,
                &self.chip_pwm,
                &self.chip_analog,
                &self.parts,
                &self.analog_config,
                false,
                &self.powered,
                &driven,
            )
        })?;
        fidelity::build(&circuit, &self.flat, &self.vendor_models)
    }

    /// Voltage on one named pin of a named part from the fidelity
    /// operating point. `None` when the pin is floating or the run
    /// failed.
    pub fn fidelity_node_voltage(&self, part: &str, pin: &str) -> Option<f64> {
        let (deck, solution) = self.fidelity_op().ok()?;
        deck.pin_voltage(&self.flat, &solution, part, pin)
    }

    /// Run an AC sweep on the fidelity deck, driving the voltage source on
    /// the net under `drive`'s pin and measuring `probe`'s pin. Returns the
    /// frequency points and the voltage magnitude at the probe.
    pub fn fidelity_ac(
        &self,
        drive: (&str, &str),
        probe: (&str, &str),
        sweep: AcSweep,
        points: usize,
        start_hz: f64,
        stop_hz: f64,
    ) -> Result<(Vec<f64>, Vec<f64>), String> {
        let deck = self.fidelity_deck()?;
        let drive_net = self.pin_net(drive.0, drive.1)?;
        let probe_net = self.pin_net(probe.0, probe.1)?;
        let ac = deck
            .ac_at(drive_net, sweep, points, start_hz, stop_hz)
            .map_err(|error| error.to_string())?;
        let hz: Vec<f64> = ac
            .solution
            .column_complex("frequency")
            .ok_or_else(|| "the AC result has no frequency column".to_string())?
            .iter()
            .map(|value| value.re)
            .collect();
        let magnitude = deck.ac_magnitudes(&ac.solution, probe_net).ok_or_else(|| {
            format!(
                "the AC result has no voltage for pin {}.{}",
                probe.0, probe.1
            )
        })?;
        Ok((hz, magnitude))
    }

    /// The flat net under one named pin.
    fn pin_net(&self, part: &str, pin: &str) -> Result<u16, String> {
        let part_index = self
            .flat
            .parts
            .iter()
            .position(|candidate| candidate.id == part)
            .ok_or_else(|| format!("no part {part:?} in the diagram"))?;
        let pin_index = self.flat.parts[part_index]
            .pins
            .iter()
            .position(|candidate| candidate == pin)
            .ok_or_else(|| format!("part {part:?} has no pin {pin:?}"))?;
        self.flat
            .endpoint_net
            .get(&Endpoint::Part {
                part: part_index as u16,
                pin: pin_index as u16,
            })
            .copied()
            .ok_or_else(|| format!("pin {part}.{pin} is not on a net"))
    }

    /// Solve the board's DC operating point.
    ///
    /// This is always the DC solve, even while a transient is live: use
    /// [`Board::analog_transient`] or [`Board::analog_advance`] to move the
    /// transient and [`Board::node_voltage`] or [`Board::analog_inputs`] to
    /// read it. The solution is cached until a chip drive, a press, a control
    /// change or a configuration change invalidates it, so reading several
    /// pins costs one solve. A board with no analog elements solves to an
    /// empty solution; a node the solver cannot reference is reported as
    /// floating (`None`), never as 0 V.
    ///
    /// A board past [`litz_analog::MAX_NODES`] is solved by the fidelity
    /// engine instead of failing: the same circuit becomes a SPICE deck, and
    /// the operating point is mapped back onto nets, pins and GPIOs.
    /// Current-limited supplies and drooping regulators are folded against
    /// that solve, so a large board's supply behaves as it does on a small
    /// one. Transient runs still use the dense solver.
    pub fn analog_solve(&self) -> Result<AnalogSolution, String> {
        self.analog_dc_solution()
    }

    /// Voltage on one named pin of a named part, solving if necessary.
    /// `None` when the pin is floating or the solve failed.
    pub fn node_voltage(&self, part: &str, pin: &str) -> Option<f64> {
        self.analog_solution().ok()?.node_voltage(part, pin)
    }

    /// Voltage on a chip GPIO of board 0, solving if necessary. `None` when
    /// floating.
    pub fn node_voltage_gpio(&self, gpio: u8) -> Option<f64> {
        self.node_voltage_gpio_on(0, gpio)
    }

    /// Voltage on GPIO `gpio` of board `board`, solving if necessary.
    pub fn node_voltage_gpio_on(&self, board: u16, gpio: u8) -> Option<f64> {
        self.analog_solution()
            .ok()?
            .node_voltage_gpio_on(board, gpio)
    }

    /// Current through one named part's main element, in amperes.
    ///
    /// For a resistor (and a multimeter in either mode) that is the current
    /// from its first pin to its second; for an LED it is the forward current.
    /// `None` when the part is not in the solve or the solve failed.
    pub fn node_current(&self, part: &str) -> Option<f64> {
        self.analog_solution().ok()?.current(part)
    }

    /// The operating point a reader sees.
    ///
    /// In transient mode that is the last transient step; otherwise it is the
    /// cached DC solve. Keeping this separate from [`Board::analog_solve`]
    /// means a test can still ask for the DC point while a transient is live.
    fn analog_solution(&self) -> Result<AnalogSolution, String> {
        if let Some(run) = &self.analog_transient {
            return Ok(run.solution.clone());
        }
        self.analog_dc_solution()
    }

    fn analog_dc_solution(&self) -> Result<AnalogSolution, String> {
        if let Some(cached) = (*self.analog_cache.borrow()).clone() {
            return Ok(cached);
        }
        let driven = self.analog_sources();
        let solution = match analog::solve(
            &self.flat,
            &self.chip_drive,
            &self.chip_pwm,
            &self.chip_analog,
            &self.parts,
            &self.analog_config,
            &self.powered,
            &driven,
        ) {
            Ok(solution) => solution,
            // The dense solver has a hard node cap. A board past it is still
            // solvable: the fidelity engine describes the same circuit and
            // factorises it sparsely. Any other failure keeps the dense
            // solver's diagnosis, which names the wiring fault precisely.
            Err(dense_error) => match self.fidelity_operating(&driven) {
                Ok(Some(solution)) => solution,
                Ok(None) => return Err(dense_error),
                Err(error) => return Err(format!("{dense_error}; {error}")),
            },
        };
        *self.analog_cache.borrow_mut() = Some(solution.clone());
        Ok(solution)
    }

    /// The operating point of a board past the dense solver's node cap,
    /// solved by the fidelity engine.
    ///
    /// `None` when the circuit fits: the caller then keeps the dense
    /// solver's own result or error. The fold loop is the same one
    /// [`analog::build_operating`] runs, with the engine's solution in
    /// place of the dense one, so current-limited supplies and drooping
    /// regulators behave the same on a large board as on a small one.
    fn fidelity_operating(
        &self,
        driven: &BTreeMap<u16, f64>,
    ) -> Result<Option<AnalogSolution>, String> {
        let Ok(unfolded) = analog::build_unfolded(
            &self.flat,
            &self.chip_drive,
            &self.chip_pwm,
            &self.chip_analog,
            &self.parts,
            &self.analog_config,
            false,
            &self.powered,
            driven,
        ) else {
            return Ok(None);
        };
        if unfolded.netlist().node_count() <= litz_analog::MAX_NODES {
            return Ok(None);
        }
        let config = self.analog_config;
        analog::build_operating_solved(
            &self.flat,
            &self.chip_drive,
            &self.chip_pwm,
            &self.chip_analog,
            &self.parts,
            &config,
            false,
            &self.powered,
            driven,
            |circuit| {
                let deck = fidelity::build(circuit, &self.flat, &self.vendor_models)?;
                let op = deck
                    .deck
                    .op()
                    .map_err(|error| format!("the fidelity engine failed: {error}"))?;
                Ok(fidelity::analog_solution(
                    circuit,
                    &self.flat,
                    &deck,
                    &op.solution,
                    &config,
                ))
            },
        )
        .map(|(_, solution)| Some(solution))
    }

    /// Volts the bus devices source into the analog view, by flat part index.
    ///
    /// Only a DAC has one today: its output pin holds the code the firmware
    /// last wrote over I2C, referenced to the supply the manifest names.
    fn analog_sources(&self) -> BTreeMap<u16, f64> {
        let mut sources = BTreeMap::new();
        for (index, part) in self.flat.parts.iter().enumerate() {
            let Some(Device::I2c {
                board,
                controller,
                address,
            }) = part.device
            else {
                continue;
            };
            let Engine::Builtin(engine) = &part.engine else {
                continue;
            };
            if !matches!(engine.as_str(), "mcp4725" | "pcf8591") {
                continue;
            }
            let fallback = if engine == "pcf8591" { 3.3 } else { 5.0 };
            let vref = self.dac_reference(index, part).unwrap_or_else(|| {
                part.attrs
                    .get("vref")
                    .and_then(|text| text.trim().parse::<f32>().ok())
                    .unwrap_or(fallback)
            });
            let bus = self.buses.i2c.get(&(board, controller));
            if engine == "pcf8591" {
                if let Some(dac) =
                    bus.and_then(|bus| bus.device_as::<crate::sensor_ics::Pcf8591>(address))
                {
                    let volts = f64::from(dac.dac()) / 255.0 * f64::from(vref);
                    sources.insert(index as u16, volts);
                }
            } else if let Some(dac) =
                bus.and_then(|bus| bus.device_as::<crate::sensor_ics::Mcp4725>(address))
            {
                sources.insert(index as u16, f64::from(dac.volts(vref)));
            }
        }
        sources
    }

    /// The supply a DAC's output is referenced to: its VCC pin's rail when
    /// that pin is on one, so a board wired to 3V3 scales to 3.3 V and one on
    /// 5 V to 5 V. `None` when VCC is not on a rail; the manifest's `vref`
    /// then applies.
    fn dac_reference(&self, index: usize, part: &crate::flatten::FlatPart) -> Option<f32> {
        let pin = part.pins.iter().position(|name| name == "VCC")? as u16;
        let net = *self.flat.endpoint_net.get(&Endpoint::Part {
            part: index as u16,
            pin,
        })?;
        for endpoint in self.flat.nets.get(net as usize)? {
            match endpoint {
                Endpoint::Rail(Rail::V33)
                | Endpoint::BoardRail {
                    rail: Rail::V33, ..
                } => {
                    return Some(self.analog_config.v33 as f32);
                }
                Endpoint::Rail(Rail::V5) | Endpoint::BoardRail { rail: Rail::V5, .. } => {
                    return Some(self.analog_config.v5 as f32);
                }
                Endpoint::Rail(Rail::Vin)
                | Endpoint::BoardRail {
                    rail: Rail::Vin, ..
                } => {
                    return Some(self.analog_config.vin as f32);
                }
                _ => {}
            }
        }
        None
    }

    /// The tick the board last settled at. A backend that drives a device
    /// byte by byte uses it to stamp the transaction it is about to describe.
    pub fn now(&self) -> Tick {
        self.now
    }

    /// Whether development board `board` is running.
    ///
    /// A board is powered while its own switch is on, or while an external
    /// source holds its VSYS/VBUS pin high. An unpowered board's core is
    /// stopped, its pads stop driving, and its 3V3 pin goes quiet; its flash
    /// keeps what it held, so powering it back on starts the firmware from its
    /// reset vector with the same non-volatile contents.
    ///
    /// An index that names no board has no switch to turn it off, so it reads
    /// as powered. That keeps a chip attached to a bare medium — a guest pair
    /// that only shares a radio, say — running.
    pub fn board_powered(&self, board: u16) -> bool {
        self.powered
            .get(usize::from(board))
            .copied()
            .unwrap_or(true)
    }

    /// Whether board `board`'s own power switch is on.
    pub fn board_power_switch(&self, board: u16) -> bool {
        self.power_switch
            .get(usize::from(board))
            .copied()
            .unwrap_or(true)
    }

    /// The board index a diagram instance id names.
    pub fn board_index(&self, id: &str) -> Option<u16> {
        self.flat
            .board_ids
            .iter()
            .position(|candidate| candidate == id)
            .map(|index| index as u16)
    }

    /// Turn board `board`'s power switch on or off and settle the circuit.
    ///
    /// This is the switch, not the supply: a board wired to another board's
    /// 5 V pin can still be powered with its switch off, and `board_powered`
    /// reports that. Returns `false` for a board index the diagram does not
    /// have.
    pub fn set_board_power(&mut self, board: u16, on: bool, now: Tick) -> bool {
        let Some(switch) = self.power_switch.get_mut(usize::from(board)) else {
            return false;
        };
        *switch = on;
        self.clear_analog();
        self.settle(now);
        true
    }

    /// The pads of `board` stop driving because its chip lost power.
    ///
    /// The board keeps a chip's last drive so a settlement does not have to
    /// ask the chip every pass; a core that is no longer running must not keep
    /// holding a line. The adapter calls this on the falling power edge.
    pub fn release_chip_outputs(&mut self, board: u16, now: Tick) {
        for ((owner, _), drive) in self.chip_drive.iter_mut() {
            if *owner == board {
                *drive = Drive::HIGH_Z;
            }
        }
        self.chip_pwm.retain(|(owner, _), _| *owner != board);
        self.chip_analog.retain(|(owner, _), _| *owner != board);
        self.clear_analog();
        self.settle(now);
    }

    /// Record the baud a backend configured for a UART. Reconstructed bytes
    /// and the UART decoder use it; without a call the port keeps
    /// [`OBSERVED_UART_BAUD`].
    pub fn set_uart_baud(&mut self, board: u16, port: u8, baud: u32) {
        if baud > 0 {
            self.bus_rates.uart.insert((board, port), baud);
        }
    }

    /// The configured baud for a UART, or the observation default.
    pub fn uart_baud(&self, board: u16, port: u8) -> u32 {
        self.bus_rates
            .uart
            .get(&(board, port))
            .copied()
            .unwrap_or(OBSERVED_UART_BAUD)
    }

    /// Record the pads a chip routed a UART port to.
    ///
    /// A backend reports this from the firmware's own pin assignment, so the
    /// runtime can follow a wire from one chip's TX pad to another chip's RX
    /// pad. A port that is unconfigured again (`tx` 0 and no `rx`) is
    /// forgotten. Calling it again with the same values clears nothing, so a
    /// backend may report every step without losing an earlier route.
    pub fn set_uart_pins(&mut self, board: u16, port: u8, tx: u64, rx: Option<u8>) {
        let key = (board, port);
        if tx == 0 && rx.is_none() {
            self.uart_pins.remove(&key);
        } else {
            self.uart_pins.insert(key, UartPins { tx, rx });
        }
    }

    /// The pads a chip routed a UART port to, if it has reported them.
    pub fn uart_pins_of(&self, board: u16, port: u8) -> Option<UartPins> {
        self.uart_pins.get(&(board, port)).copied()
    }

    /// The tick a batch of UART bytes starts on a pad, and the pad's new
    /// free time. A burst handed over in one call still leaves at the line
    /// rate: ten bit times per byte, back to back with the previous batch.
    fn uart_line_start(&mut self, board: u16, pin: u8, at: Tick, baud: u32, bytes: usize) -> Tick {
        let bit = (TICKS_PER_SEC / u64::from(baud.max(1))).max(1);
        let start = at.max(self.uart_pin_end.get(&(board, pin)).copied().unwrap_or(0));
        self.uart_pin_end.insert(
            (board, pin),
            start.saturating_add(bit.saturating_mul(10).saturating_mul(bytes as u64)),
        );
        start
    }

    /// The receiver another board's wire connects `board`'s `port` to.
    ///
    /// The search is physical: each TX pad of the sender is looked up in the
    /// netlist, and any chip pad sharing that net is checked against the
    /// routes other boards have reported. Only a pad that is another board's
    /// receive pad counts; a wire into a plain part is not a UART link, and
    /// that transaction already goes through the bus.
    fn uart_wire_to(&self, board: u16, port: u8) -> Option<(u16, u8)> {
        let route = self.uart_pins.get(&(board, port))?;
        for pin in 0..64u8 {
            if route.tx >> pin & 1 == 0 {
                continue;
            }
            let Some(&net) = self.flat.endpoint_net.get(&Endpoint::chip(board, pin)) else {
                continue;
            };
            for endpoint in &self.flat.nets[usize::from(net)] {
                let Some((other_board, other_pin)) = endpoint.chip_pin() else {
                    continue;
                };
                if other_board == board {
                    continue;
                }
                let found = self
                    .uart_pins
                    .iter()
                    .find(|&(&(b, _), route)| b == other_board && route.rx == Some(other_pin))
                    .map(|(&(b, p), _)| (b, p));
                if let Some(target) = found {
                    return Some(target);
                }
            }
        }
        None
    }

    /// Record the SCL rate a backend configured for an I2C controller.
    pub fn set_i2c_hz(&mut self, board: u16, controller: u8, hz: u32) {
        if hz > 0 {
            self.bus_rates.i2c.insert((board, controller), hz);
        }
    }

    /// The configured I2C rate, or the observation default.
    pub fn i2c_hz(&self, board: u16, controller: u8) -> u32 {
        self.bus_rates
            .i2c
            .get(&(board, controller))
            .copied()
            .unwrap_or(OBSERVED_I2C_HZ)
    }

    /// Record the SCK rate a backend configured for an SPI controller.
    pub fn set_spi_hz(&mut self, board: u16, controller: u8, hz: u32) {
        if hz > 0 {
            self.bus_rates.spi.insert((board, controller), hz);
        }
    }

    /// The configured SPI rate, or the observation default.
    pub fn spi_hz(&self, board: u16, controller: u8) -> u32 {
        self.bus_rates
            .spi
            .get(&(board, controller))
            .copied()
            .unwrap_or(OBSERVED_SPI_HZ)
    }

    /// Every bus on the board. A backend reaches a device through
    /// `buses_mut`; a test reads back the same record the runtime uses.
    /// Save the image of every SPI microSD card on this board whose guest
    /// wrote a block. One card writes to `path` itself; several treat `path`
    /// as a directory and write `<controller>-cs<select>.img` in it. Returns
    /// the files written (empty when nothing changed).
    pub fn save_sd_images(&mut self, path: &Path) -> Result<Vec<String>, String> {
        let mut cards: Vec<(String, u64)> = Vec::new();
        for (&(_, controller), spi) in &self.buses.spi {
            for select in spi.chip_selects().collect::<Vec<_>>() {
                if let Some(sd) = spi.device_as::<crate::storage::MicroSd>(select) {
                    cards.push((
                        format!("sd{controller}-cs{select}.img"),
                        sd.written_blocks(),
                    ));
                }
            }
        }
        if cards.is_empty() {
            return Err(format!(
                "{}: this board has no SPI microSD card",
                path.display()
            ));
        }
        let mut written = Vec::new();
        if cards.len() == 1 {
            let mut index = 0;
            for spi in self.buses.spi.values_mut() {
                for select in spi.chip_selects().collect::<Vec<_>>() {
                    let Some(sd) = spi.device_as_mut::<crate::storage::MicroSd>(select) else {
                        continue;
                    };
                    if index == 0
                        && sd
                            .save_changed(path)
                            .map_err(|e| format!("{}: {e}", path.display()))?
                    {
                        written.push(path.display().to_string());
                    }
                    index += 1;
                }
            }
            return Ok(written);
        }
        std::fs::create_dir_all(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let mut index = 0;
        for spi in self.buses.spi.values_mut() {
            for select in spi.chip_selects().collect::<Vec<_>>() {
                let Some(sd) = spi.device_as_mut::<crate::storage::MicroSd>(select) else {
                    continue;
                };
                let file = path.join(&cards[index].0);
                if sd
                    .save_changed(&file)
                    .map_err(|e| format!("{}: {e}", file.display()))?
                {
                    written.push(file.display().to_string());
                }
                index += 1;
            }
        }
        Ok(written)
    }

    /// Write back every storage device whose diagram named a `save` path and
    /// whose guest changed it.
    ///
    /// This is the "solidify it" half of a storage part: a run that logged to
    /// a card or programmed a flash chip leaves the result on the host, and
    /// the next run can load it with `image`. A part the guest never touched
    /// is left alone, so a read-only run does not rewrite its image.
    pub fn save_storage_images(&mut self) -> Result<Vec<String>, String> {
        let mut written = Vec::new();
        for spi in self.buses.spi.values_mut() {
            for select in spi.chip_selects().collect::<Vec<_>>() {
                if let Some(card) = spi.device_as_mut::<crate::storage::MicroSd>(select)
                    && let Some(path) = card.save_target().map(Path::to_path_buf)
                    && card
                        .save_changed(&path)
                        .map_err(|error| format!("{}: {error}", path.display()))?
                {
                    written.push(path.display().to_string());
                }
                if let Some(flash) = spi.device_as_mut::<crate::bus_parts::W25Q32>(select)
                    && let Some(path) = flash.save_target().map(Path::to_path_buf)
                    && flash
                        .save_changed(&path)
                        .map_err(|error| format!("{}: {error}", path.display()))?
                {
                    written.push(path.display().to_string());
                }
            }
        }
        Ok(written)
    }

    pub fn buses(&self) -> &Buses {
        &self.buses
    }

    pub fn buses_mut(&mut self) -> &mut Buses {
        &mut self.buses
    }

    /// The current pixels of the display part `part_id`, if it has one.
    ///
    /// `part_id` is the diagram id (`tft`, `oled`, `paper`), not the catalog
    /// type key. The built-in displays with a whole-frame model are covered —
    /// ILI9341, SSD1306, the e-paper panels, a MAX7219 chain and the Nokia
    /// 5110. A pin-level display (an HD44780 character LCD) and an unknown id
    /// both answer `None`.
    ///
    /// The pixels are copied out of the bus device, so the board may keep
    /// running while a caller encodes or compares the image.
    pub fn part_framebuffer(&self, part_id: &str) -> Option<Framebuffer> {
        let part = self.flat.parts.iter().find(|part| part.id == part_id)?;
        let Engine::Builtin(engine) = &part.engine else {
            return None;
        };
        match (engine.as_str(), part.device?) {
            (
                "ili9341",
                Device::Spi {
                    board,
                    controller,
                    chip_select,
                },
            ) => {
                let panel = self
                    .buses
                    .spi
                    .get(&(board, controller))?
                    .device_as::<crate::displays::Ili9341>(chip_select)?;
                let (pixels, width, height) = panel.framebuffer();
                Some(Framebuffer::from_rgb565(pixels, width, height))
            }
            (
                "st7735",
                Device::Spi {
                    board,
                    controller,
                    chip_select,
                },
            ) => {
                let panel = self
                    .buses
                    .spi
                    .get(&(board, controller))?
                    .device_as::<crate::displays::St7735>(chip_select)?;
                let (pixels, width, height) = panel.framebuffer();
                Some(Framebuffer::from_rgb565(pixels, width, height))
            }
            (
                "ssd1306",
                Device::I2c {
                    board,
                    controller,
                    address,
                },
            ) => {
                let panel = self
                    .buses
                    .i2c
                    .get(&(board, controller))?
                    .device_as::<crate::bus_parts::Ssd1306>(address)?;
                let (bytes, width, height) = panel.framebuffer();
                Some(Framebuffer::from_page_bits_lsb_first(bytes, width, height))
            }
            (
                "sh1106",
                Device::I2c {
                    board,
                    controller,
                    address,
                },
            ) => {
                let panel = self
                    .buses
                    .i2c
                    .get(&(board, controller))?
                    .device_as::<crate::bus_parts::Sh1106>(address)?;
                let (bytes, width, height) = panel.framebuffer();
                Some(Framebuffer::from_page_bits_lsb_first(bytes, width, height))
            }
            (
                "epaper",
                Device::Spi {
                    board,
                    controller,
                    chip_select,
                },
            ) => {
                let panel = self
                    .buses
                    .spi
                    .get(&(board, controller))?
                    .device_as::<crate::displays::Epd>(chip_select)?;
                Some(Framebuffer::from_row_bits_msb_first(
                    panel.displayed(),
                    panel.width() as u32,
                    panel.height() as u32,
                ))
            }
            (
                "max7219",
                Device::Spi {
                    board,
                    controller,
                    chip_select,
                },
            ) => {
                let matrix = self
                    .buses
                    .spi
                    .get(&(board, controller))?
                    .device_as::<crate::protocol_displays::Max7219>(chip_select)?;
                let width = matrix.chain() as u32 * 8;
                let mut pixels = vec![0u8; width as usize * 8 * 3];
                for y in 0..8 {
                    for x in 0..width as usize {
                        if matrix.pixel(x, y) {
                            let at = (y * width as usize + x) * 3;
                            pixels[at..at + 3].fill(0xff);
                        }
                    }
                }
                Some(Framebuffer::rgb8(width, 8, pixels))
            }
            (
                "pcd8544",
                Device::Spi {
                    board,
                    controller,
                    chip_select,
                },
            ) => {
                let panel = self
                    .buses
                    .spi
                    .get(&(board, controller))?
                    .device_as::<crate::protocol_displays::Pcd8544>(chip_select)?;
                Some(Framebuffer::from_page_bits_lsb_first(
                    panel.framebuffer(),
                    panel.width() as u32,
                    panel.height() as u32,
                ))
            }
            _ => None,
        }
    }

    /// A counter for the display part `part_id`, matching
    /// [`Board::part_framebuffer`].
    ///
    /// A host reads it before and after a run to tell whether the picture
    /// moved without copying the frame. The TFT, OLED and e-paper models keep
    /// their own counter, which grows when a write reaches the pixels; e-paper
    /// counts the refresh that reaches the glass, not the pending frame. A
    /// MAX7219 or PCD8544 has no counter, so a stable FNV-1a hash of its
    /// framebuffer stands in for one.
    ///
    /// An unknown id, a part with no display model, and a builtin part whose
    /// device is not attached all answer `0`.
    pub fn part_framebuffer_version(&self, part_id: &str) -> u64 {
        let Some(part) = self.flat.parts.iter().find(|part| part.id == part_id) else {
            return 0;
        };
        let Engine::Builtin(engine) = &part.engine else {
            return 0;
        };
        let Some(device) = part.device else {
            return 0;
        };
        match (engine.as_str(), device) {
            (
                "ili9341",
                Device::Spi {
                    board,
                    controller,
                    chip_select,
                },
            ) => self
                .buses
                .spi
                .get(&(board, controller))
                .and_then(|spi| spi.device_as::<crate::displays::Ili9341>(chip_select))
                .map_or(0, crate::displays::Ili9341::frame_version),
            (
                "st7735",
                Device::Spi {
                    board,
                    controller,
                    chip_select,
                },
            ) => self
                .buses
                .spi
                .get(&(board, controller))
                .and_then(|spi| spi.device_as::<crate::displays::St7735>(chip_select))
                .map_or(0, crate::displays::St7735::frame_version),
            (
                "ssd1306",
                Device::I2c {
                    board,
                    controller,
                    address,
                },
            ) => self
                .buses
                .i2c
                .get(&(board, controller))
                .and_then(|bus| bus.device_as::<crate::bus_parts::Ssd1306>(address))
                .map_or(0, crate::bus_parts::Ssd1306::frame_version),
            (
                "sh1106",
                Device::I2c {
                    board,
                    controller,
                    address,
                },
            ) => self
                .buses
                .i2c
                .get(&(board, controller))
                .and_then(|bus| bus.device_as::<crate::bus_parts::Sh1106>(address))
                .map_or(0, crate::bus_parts::Sh1106::frame_version),
            (
                "epaper",
                Device::Spi {
                    board,
                    controller,
                    chip_select,
                },
            ) => self
                .buses
                .spi
                .get(&(board, controller))
                .and_then(|spi| spi.device_as::<crate::displays::Epd>(chip_select))
                .map_or(0, crate::displays::Epd::frame_version),
            (
                "max7219",
                Device::Spi {
                    board,
                    controller,
                    chip_select,
                },
            ) => {
                let Some(matrix) = self.buses.spi.get(&(board, controller)).and_then(|spi| {
                    spi.device_as::<crate::protocol_displays::Max7219>(chip_select)
                }) else {
                    return 0;
                };
                let mut rows = Vec::with_capacity(matrix.chain() * 8);
                for unit in 0..matrix.chain() {
                    if let Some(bytes) = matrix.rows(unit) {
                        rows.extend_from_slice(&bytes);
                    }
                }
                // The MAX7219 has no change counter, so a hash of the row
                // bytes stands in for one.
                fnv1a(&rows)
            }
            (
                "pcd8544",
                Device::Spi {
                    board,
                    controller,
                    chip_select,
                },
            ) => {
                let Some(panel) = self.buses.spi.get(&(board, controller)).and_then(|spi| {
                    spi.device_as::<crate::protocol_displays::Pcd8544>(chip_select)
                }) else {
                    return 0;
                };
                // The PCD8544 has no change counter, so a hash of its GDDRAM
                // stands in for one.
                fnv1a(panel.framebuffer())
            }
            _ => 0,
        }
    }

    /// Put a finger on (or lift it from) the first XPT2046 touch controller on
    /// any SPI controller of any board.
    ///
    /// `x` and `y` are the controller's raw 12-bit codes (`0..=4095`); the
    /// panel state is clamped to that range. The point is what the next SPI
    /// read of the X and Y channels returns, and `down` is the pen state the
    /// controller's `touched` reports. A board with no XPT2046 is an error, so
    /// a scenario cannot silently press a panel that is not there.
    ///
    /// A TFT module's touch controller is a separate chip from its display, so
    /// this never touches the display model.
    pub fn touch_panel(&mut self, x: u16, y: u16, down: bool) -> Result<(), String> {
        for spi in self.buses.spi.values_mut() {
            for chip_select in spi.chip_selects().collect::<Vec<_>>() {
                if let Some(touch) = spi.device_as_mut::<crate::touch::Xpt2046>(chip_select) {
                    touch.touch(x, y, down);
                    return Ok(());
                }
            }
        }
        Err("this board has no XPT2046 touch controller on any SPI bus".to_string())
    }

    /// An I2C register read on `controller` of `board`, the transaction a
    /// driver writes. The transaction is stamped at the board's current tick.
    pub fn i2c_write_read(
        &mut self,
        board: u16,
        controller: u8,
        address: u8,
        write: &[u8],
        len: usize,
    ) -> Option<Vec<u8>> {
        let at = self.now;
        self.i2c_write_read_at(board, controller, address, write, len, at)
    }

    /// An I2C transaction that starts at `at`, which is the tick a probe shows
    /// the first START on. A driver with its own clock passes it; everything
    /// else uses [`Board::i2c_write_read`].
    pub fn i2c_write_read_at(
        &mut self,
        board: u16,
        controller: u8,
        address: u8,
        write: &[u8],
        len: usize,
        at: Tick,
    ) -> Option<Vec<u8>> {
        self.i2c_begin(board, controller, address);
        let wiring = self.flat.buses.i2c.get(&(board, controller)).cloned()?;
        let read = self
            .buses
            .i2c
            .get_mut(&(board, controller))?
            .write_read(address, write, len)?;
        self.i2c_end(board, controller, address);
        if self.trace.is_some() {
            let hz = self.i2c_hz(board, controller);
            let edges = waveform::i2c(wiring.sda, wiring.scl, at, hz, address, write, &read);
            // Both lines are pulled up while the bus is idle, which is what
            // makes START a falling edge rather than an arbitrary one.
            self.observe(
                board,
                at,
                &[(wiring.sda, Level::High), (wiring.scl, Level::High)],
                &edges,
            );
        }
        Some(read)
    }

    /// Bring one I2C transaction up to date with the analog view before the
    /// addressed device answers.
    ///
    /// A controller that drives the bus itself — the builtin ESP, RP and AVR
    /// chips all do, byte by byte — calls this when it opens a transaction, so
    /// an ADC converts the voltage its channel pin carries rather than a
    /// stale one. [`Board::i2c_write_read_at`] calls it for the controllers
    /// that go through the board in one call.
    pub fn i2c_begin(&mut self, board: u16, controller: u8, address: u8) {
        if self.analog {
            self.feed_i2c_inputs(board, controller, address);
        }
    }

    /// Settle one I2C transaction.
    ///
    /// A DAC's registers are a source in the analog view, so a write to one
    /// makes the cached operating point stale; dropping it here is what makes
    /// the next read of the circuit see the code the firmware just latched.
    pub fn i2c_end(&mut self, board: u16, controller: u8, address: u8) {
        if self.analog
            && matches!(
                self.engine_at_i2c(board, controller, address),
                Some("mcp4725" | "pcf8591")
            )
        {
            self.analog_cache.get_mut().take();
        }
    }

    /// The builtin engine of the part at one I2C address, when a part is there.
    fn engine_at_i2c(&self, board: u16, controller: u8, address: u8) -> Option<&str> {
        let part = self.flat.parts.iter().find(|part| {
            matches!(
                part.device,
                Some(Device::I2c {
                    board: b,
                    controller: c,
                    address: a,
                }) if b == board && c == controller && a == address
            )
        })?;
        match &part.engine {
            Engine::Builtin(engine) => Some(engine.as_str()),
            Engine::Wasm(_) => None,
        }
    }

    /// Hand the ADC at one I2C address the voltages its channel pins carry.
    ///
    /// The analog view is pulled when an ADC reads, not pushed at every step,
    /// because a conversion is the only moment the result matters. A channel
    /// whose pin is unwired or floating keeps the manifest attribute, so a
    /// diagram that only sets `a0` behaves as it did before the pins existed.
    fn feed_i2c_inputs(&mut self, board: u16, controller: u8, address: u8) {
        let engine = self.engine_at_i2c(board, controller, address);
        if !matches!(engine, Some("ads111x" | "pcf8591")) {
            return;
        }
        let Some(index) = self.flat.parts.iter().position(|part| {
            matches!(
                part.device,
                Some(Device::I2c {
                    board: b,
                    controller: c,
                    address: a,
                }) if b == board && c == controller && a == address
            )
        }) else {
            return;
        };
        let Ok(solution) = self.analog_dc_solution() else {
            return;
        };
        let part = &self.flat.parts[index];
        // The ADS111x names its inputs `A0..A3` and its fallback attributes
        // `a0..a3`; the PCF8591 names them `AIN0..AIN3` and `ain0..ain3`.
        let (pin_prefix, attr_prefix) = if engine == Some("pcf8591") {
            ("AIN", "ain")
        } else {
            ("A", "a")
        };
        let mut inputs = [0.0f32; 4];
        for (channel, input) in inputs.iter_mut().enumerate() {
            let pin = part
                .pins
                .iter()
                .position(|name| *name == format!("{pin_prefix}{channel}"));
            let solved = pin.and_then(|pin| solution.node_voltage_pin(index as u16, pin as u16));
            *input = match solved {
                Some(volts) => volts as f32,
                None => part
                    .attrs
                    .get(&format!("{attr_prefix}{channel}"))
                    .and_then(|text| text.trim().parse::<f32>().ok())
                    .unwrap_or(0.0),
            };
        }
        if engine == Some("pcf8591") {
            if let Some(device) = self
                .buses
                .i2c
                .get_mut(&(board, controller))
                .and_then(|bus| bus.device_as_mut::<crate::sensor_ics::Pcf8591>(address))
            {
                device.set_inputs(inputs);
            }
        } else if let Some(device) = self
            .buses
            .i2c
            .get_mut(&(board, controller))
            .and_then(|bus| bus.device_as_mut::<crate::sensor_ics::Ads111x>(address))
        {
            device.set_inputs(inputs);
        }
    }

    /// The same pull for an SPI ADC: the channels are its `CHn` pins.
    fn feed_spi_inputs(&mut self, board: u16, controller: u8, chip_select: u8) {
        let Some(index) = self.flat.parts.iter().position(|part| {
            matches!(
                part.device,
                Some(Device::Spi {
                    board: b,
                    controller: c,
                    chip_select: s,
                }) if b == board && c == controller && s == chip_select
            ) && matches!(&part.engine, Engine::Builtin(engine) if engine == "mcp3008")
        }) else {
            return;
        };
        let Ok(solution) = self.analog_dc_solution() else {
            return;
        };
        let part = &self.flat.parts[index];
        let mut channels = [0.0f32; 8];
        for (channel, input) in channels.iter_mut().enumerate() {
            let pin = part
                .pins
                .iter()
                .position(|name| *name == format!("CH{channel}"));
            let solved = pin.and_then(|pin| solution.node_voltage_pin(index as u16, pin as u16));
            *input = match solved {
                Some(volts) => volts as f32,
                None => part
                    .attrs
                    .get(&format!("v{channel}"))
                    .and_then(|text| text.trim().parse::<f32>().ok())
                    .unwrap_or(0.0),
            };
        }
        if let Some(device) = self
            .buses
            .spi
            .get_mut(&(board, controller))
            .and_then(|spi| spi.device_as_mut::<crate::bus_parts::Mcp3008>(chip_select))
        {
            device.set_channels(channels);
        }
    }

    /// A full SPI transaction on one chip select of `board`. An unpopulated
    /// select reads 0xFF, the floating MISO a real controller sees.
    pub fn spi_transfer(
        &mut self,
        board: u16,
        controller: u8,
        chip_select: u8,
        tx: &[u8],
        rx_len: usize,
    ) -> Vec<u8> {
        let at = self.now;
        self.spi_transfer_at(board, controller, chip_select, tx, rx_len, at)
    }

    /// A full SPI transaction that starts at `at`.
    pub fn spi_transfer_at(
        &mut self,
        board: u16,
        controller: u8,
        chip_select: u8,
        tx: &[u8],
        rx_len: usize,
        at: Tick,
    ) -> Vec<u8> {
        if self.analog {
            self.feed_spi_inputs(board, controller, chip_select);
        }
        let wiring = self.flat.buses.spi.get(&(board, controller)).cloned();
        let rx = match self.buses.spi.get_mut(&(board, controller)) {
            Some(spi) => spi.transfer(chip_select, tx, rx_len),
            None => vec![0xff; rx_len],
        };
        if self.trace.is_some()
            && let Some(wiring) = wiring
        {
            let hz = self.spi_hz(board, controller);
            let edges = waveform::spi(
                wiring.sck,
                wiring.mosi,
                wiring.miso,
                chip_select,
                at,
                hz,
                OBSERVED_SPI_MODE,
                tx,
                &rx,
            );
            let mut seeds = vec![(chip_select, Level::High)];
            // The clock idles at CPOL, and data lines idle low when nobody is
            // clocking them.
            seeds.push((
                wiring.sck,
                if OBSERVED_SPI_MODE & 2 != 0 {
                    Level::High
                } else {
                    Level::Low
                },
            ));
            for pin in [wiring.mosi, wiring.miso].into_iter().flatten() {
                seeds.push((pin, Level::Low));
            }
            self.observe(board, at, &seeds, &edges);
        }
        rx
    }

    /// Bytes the chip on `board` transmitted reach the part on `port`, or the
    /// other board wired to the chip's TX pad. False when neither is there.
    pub fn uart_receive(&mut self, board: u16, port: u8, at: Tick, bytes: &[u8]) -> bool {
        if bytes.is_empty() {
            return false;
        }
        let wiring = self.flat.buses.uart.get(&(board, port)).cloned();
        let delivered = match self.buses.uart.get_mut(&(board, port)) {
            Some(uart) => uart.receive(port, at, bytes),
            None => false,
        };
        if delivered
            && self.trace.is_some()
            && let Some(wiring) = wiring
        {
            // The chip drives `chip_tx`; the part hears it. The part's own
            // answers are observed when the chip polls them.
            let baud = self.uart_baud(board, port);
            let start = self.uart_line_start(board, wiring.chip_tx, at, baud, bytes.len());
            let edges = waveform::uart(wiring.chip_tx, None, start, baud, bytes, &[]);
            let idle = uart_idle_before(start, baud);
            self.observe(board, idle, &[(wiring.chip_tx, Level::High)], &edges);
        }

        // A wire from this TX pad to another chip's RX pad carries the same
        // bytes. The receiver polls them on its own schedule, so they wait in
        // a queue stamped with their arrival.
        let mut wired = false;
        if let Some((to_board, to_port)) = self.uart_wire_to(board, port) {
            self.uart_wire
                .entry((to_board, to_port))
                .or_default()
                .push_back((at, bytes.to_vec()));
            wired = true;
            if self.trace.is_some() {
                let baud = self.uart_baud(board, port);
                let route = self.uart_pins.get(&(board, port)).copied();
                let rx = self.uart_pins.get(&(to_board, to_port)).and_then(|r| r.rx);
                for pin in 0..64u8 {
                    if route.map(|r| r.tx >> pin & 1 != 0) != Some(true) {
                        continue;
                    }
                    // Both ends see the same byte stream on their own pad.
                    let start = self.uart_line_start(board, pin, at, baud, bytes.len());
                    let edges = waveform::uart(pin, None, start, baud, bytes, &[]);
                    let idle = uart_idle_before(start, baud);
                    self.observe(board, idle, &[(pin, Level::High)], &edges);
                    if let Some(rx) = rx {
                        let start = self.uart_line_start(to_board, rx, at, baud, bytes.len());
                        let edges = waveform::uart(rx, None, start, baud, bytes, &[]);
                        let idle = uart_idle_before(start, baud);
                        self.observe(to_board, idle, &[(rx, Level::High)], &edges);
                    }
                }
            }
        }
        delivered || wired
    }

    /// Bytes the part on `board`'s `port` has for the chip, followed by bytes
    /// another board's wire has delivered to it.
    pub fn uart_poll(&mut self, board: u16, port: u8, at: Tick) -> Vec<u8> {
        let wiring = self.flat.buses.uart.get(&(board, port)).cloned();
        let mut bytes = self
            .buses
            .uart
            .get_mut(&(board, port))
            .map(|uart| uart.poll(port, at))
            .unwrap_or_default();
        // A wire and a part can both feed the same port; the chip sees one
        // stream, in arrival order.
        if let Some(queue) = self.uart_wire.get_mut(&(board, port)) {
            while let Some((due, chunk)) = queue.front() {
                if *due > at {
                    break;
                }
                bytes.extend_from_slice(chunk);
                queue.pop_front();
            }
        }
        if self.trace.is_some()
            && !bytes.is_empty()
            && let Some(wiring) = wiring
        {
            {
                // The part's transmission reaches the chip on `chip_rx`.
                let baud = self.uart_baud(board, port);
                let start = self.uart_line_start(board, wiring.chip_rx, at, baud, bytes.len());
                let edges = waveform::uart(
                    wiring.chip_tx,
                    Some(wiring.chip_rx),
                    start,
                    baud,
                    &[],
                    &bytes,
                );
                self.observe(
                    board,
                    at,
                    &[(wiring.chip_tx, Level::High), (wiring.chip_rx, Level::High)],
                    &edges,
                );
            }
        }
        bytes
    }

    /// Record an I2C transaction a backend performed byte by byte.
    ///
    /// `esp32sim` and the AVR core drive a bus device through `I2c`'s
    /// callbacks rather than [`Board::i2c_write_read_at`], so they hand the
    /// completed write and read phases here. `at` is when the START happened.
    pub fn observe_i2c(
        &mut self,
        board: u16,
        controller: u8,
        address: u8,
        write: &[u8],
        read: &[u8],
        at: Tick,
    ) {
        if self.trace.is_none() {
            return;
        }
        let Some(wiring) = self.flat.buses.i2c.get(&(board, controller)).cloned() else {
            return;
        };
        let hz = self.i2c_hz(board, controller);
        let edges = waveform::i2c(wiring.sda, wiring.scl, at, hz, address, write, read);
        self.observe(
            board,
            at,
            &[(wiring.sda, Level::High), (wiring.scl, Level::High)],
            &edges,
        );
    }

    /// File the edges of a bus transaction against the nets their pins belong
    /// to.
    ///
    /// This is the one place a byte-level transfer becomes a waveform. The
    /// edges are held separately from `trace` because they can be stamped
    /// ahead of the tick the host runs at: a UART byte written at `now` takes
    /// ten bit times, so the last edge belongs to a tick the board has not
    /// settled yet. Merging at read time keeps both orders intact.
    fn observe(&mut self, board: u16, at: Tick, idle: &[(u8, Level)], edges: &[waveform::Edge]) {
        for &(pin, level) in idle {
            let endpoint = Endpoint::chip(board, pin);
            let Some(&net) = self.flat.endpoint_net.get(&endpoint) else {
                continue;
            };
            let known = self
                .observed_levels
                .get(&net)
                .copied()
                .unwrap_or(self.net_level[net as usize]);
            if known != level {
                // A bus idles at this level, so the first start bit or START
                // has to fall from it. A pad that was not driving yet reads
                // high impedance, and one the GPIO block held low before the
                // pinmux took it over is not what a receiver sees either;
                // either way the level the protocol names belongs in the
                // record before the frame, or the first edge is lost.
                self.observed.push((at, net, level));
                self.observed_levels.insert(net, level);
            }
        }
        for edge in edges {
            let endpoint = Endpoint::chip(board, edge.pin);
            if let Some(&net) = self.flat.endpoint_net.get(&endpoint) {
                self.observed_levels.insert(net, edge.level);
                self.observed.push((edge.at, net, edge.level));
            }
        }
    }

    /// A chip pin started or stopped driving. `drive` carries both the level
    /// and whether the pin is an output at all.
    ///
    /// This names GPIO `gpio` of board 0, which is the board every backend
    /// that predates multi-board diagrams drives. A second board's chip uses
    /// [`Board::set_chip_output_on`].
    pub fn set_chip_output(&mut self, gpio: u8, drive: Drive, now: Tick) {
        self.set_chip_output_on(0, gpio, drive, now);
    }

    /// A pin of board `board` started or stopped driving.
    ///
    /// `board` is the index in [`FlatBoard::boards`], the same index
    /// [`Endpoint::ChipOn`] uses. Two boards' GPIO 4 are independent pads on
    /// one shared net list, so a change on one settles the nets and can reach
    /// the other exactly as a wire between their header pins says.
    pub fn set_chip_output_on(&mut self, board: u16, gpio: u8, drive: Drive, now: Tick) {
        if self.chip_drive.get(&(board, gpio)) == Some(&drive) {
            return;
        }
        self.chip_drive.insert((board, gpio), drive);
        self.clear_analog();
        self.settle(now);
    }

    /// A pad of board 0 started, changed or stopped a PWM output. This is
    /// [`Board::set_chip_pwm_on`] for the single-board backends.
    pub fn set_chip_pwm(&mut self, gpio: u8, duty: Option<f64>, now: Tick) {
        self.set_chip_pwm_on(0, gpio, duty, now);
    }

    /// A pad of board `board` started, changed or stopped a PWM output.
    ///
    /// `duty` is the fraction of each switching period the pin spends high —
    /// 0.05 at 5% — and `None` when the peripheral stopped switching. The
    /// analog view reads the pad as its average, `duty × 3.3 V`, instead of
    /// whichever level the digital side happened to hold last; a meter on a
    /// 30% PWM pin reads 0.99 V, which is what a load integrating that pin
    /// sees.
    pub fn set_chip_pwm_on(&mut self, board: u16, gpio: u8, duty: Option<f64>, now: Tick) {
        let duty = duty
            .filter(|value| value.is_finite())
            .map(|value| value.clamp(0.0, 1.0));
        match (self.chip_pwm.get(&(board, gpio)).copied(), duty) {
            (None, None) => return,
            (Some(old), Some(new)) if (old - new).abs() <= 1e-9 => return,
            (_, Some(value)) => {
                self.chip_pwm.insert((board, gpio), value);
            }
            (_, None) => {
                self.chip_pwm.remove(&(board, gpio));
            }
        }
        self.clear_analog();
        self.settle(now);
    }

    /// A pad of board 0 holds an analog output voltage. This is
    /// [`Board::set_chip_analog_on`] for the single-board backends.
    pub fn set_chip_analog(&mut self, gpio: u8, volts: Option<f64>, now: Tick) {
        self.set_chip_analog_on(0, gpio, volts, now);
    }

    /// A pad of board `board` holds an analog output voltage, or stops doing
    /// so with `None`.
    ///
    /// The classic ESP32's DAC is such an output: the pin is not a switched
    /// level but a programmed voltage between 0 and 3.3 V, so the analog view
    /// sources it directly instead of reading a duty cycle.
    pub fn set_chip_analog_on(&mut self, board: u16, gpio: u8, volts: Option<f64>, now: Tick) {
        let volts = volts
            .filter(|value| value.is_finite())
            .map(|value| value.clamp(0.0, 3.3));
        match (self.chip_analog.get(&(board, gpio)).copied(), volts) {
            (None, None) => return,
            (Some(old), Some(new)) if (old - new).abs() <= 1e-9 => return,
            (_, Some(value)) => {
                self.chip_analog.insert((board, gpio), value);
            }
            (_, None) => {
                self.chip_analog.remove(&(board, gpio));
            }
        }
        self.clear_analog();
        self.settle(now);
    }

    /// Levels board 0's chip should apply to its own input pads. `HighZ` means
    /// the pad is floating and the host drive should be released.
    pub fn take_chip_inputs(&mut self) -> Vec<(u8, Level)> {
        self.take_chip_inputs_on(0)
    }

    /// Levels board `board`'s chip should apply to its own input pads.
    ///
    /// Only that board's pending changes are drained; another board's queue is
    /// left for its own backend.
    pub fn take_chip_inputs_on(&mut self, board: u16) -> Vec<(u8, Level)> {
        let mut mine = Vec::new();
        let mut rest = Vec::with_capacity(self.pending_inputs.len());
        for (at, pin, level) in std::mem::take(&mut self.pending_inputs) {
            if at == board {
                mine.push((pin, level));
            } else {
                rest.push((at, pin, level));
            }
        }
        self.pending_inputs = rest;
        mine
    }

    /// Levels the board currently holds on board 0's chip pins, for attaching
    /// a backend that needs the state before any edge is produced.
    pub fn input_levels(&self) -> Vec<(u8, Level)> {
        self.input_levels_on(0)
    }

    /// Levels board `board` currently holds on its chip pins.
    pub fn input_levels_on(&self, board: u16) -> Vec<(u8, Level)> {
        self.chip_level
            .iter()
            .filter(|((at, _), _)| *at == board)
            .map(|((_, pin), level)| (*pin, *level))
            .collect()
    }

    /// Whether board 0's chip has levels waiting.
    pub fn has_pending_inputs(&self) -> bool {
        self.has_pending_inputs_on(0)
    }

    /// Whether board `board`'s chip has levels waiting.
    pub fn has_pending_inputs_on(&self, board: u16) -> bool {
        self.pending_inputs.iter().any(|(at, _, _)| *at == board)
    }

    /// The level board `board`'s chip sees on `gpio`, if that pad is wired.
    pub fn chip_level_on(&self, board: u16, gpio: u8) -> Option<Level> {
        self.chip_level.get(&(board, gpio)).copied()
    }

    /// How many development boards the diagram places.
    ///
    /// This is the number of indices [`Board::set_chip_output_on`] and
    /// [`Board::take_chip_inputs_on`] accept. A hand-built flat board with no
    /// board records but wired chip pins still counts as one chip, so the
    /// value is never below one when any chip pin exists.
    pub fn chips(&self) -> usize {
        let from_pins = self
            .flat
            .nets
            .iter()
            .flat_map(|members| members.iter())
            .filter_map(|endpoint| endpoint.chip_pin().map(|(board, _)| board as usize + 1))
            .max()
            .unwrap_or(0);
        from_pins.max(self.flat.boards.len())
    }

    pub fn conflicts(&self) -> &[Conflict] {
        &self.conflicts
    }

    pub fn state(&self, id: &str) -> Option<PartState> {
        let index = self.flat.parts.iter().position(|p| p.id == id)?;
        let state = self.parts[index].state();
        // With analog on, an LED's brightness is its forward current, not the
        // digital level on its pins: a diode below its forward voltage is
        // dark even when the anode's net is high.
        if self.analog
            && matches!(state, PartState::Led { .. })
            && let Ok(solution) = self.analog_solution()
            && let Some(lit) = solution.is_lit(id)
        {
            return Some(PartState::Led { lit });
        }
        // A speaker's power is the current through its coil, which only the
        // solved circuit knows. The rating comes from the part.
        if let PartState::Speaker {
            sounding,
            hz,
            milliwatts: 0,
            rated_milliwatts,
            ..
        } = state
            && self.analog
            && let Ok(solution) = self.analog_solution()
            && let Some(amps) = solution.current(id)
            && let Some((ohms, _)) = self.parts[index].speaker_rating()
        {
            let watts = amps * amps * f64::from(ohms);
            let milliwatts = (watts * 1000.0).round().clamp(0.0, f64::from(u32::MAX)) as u32;
            return Some(PartState::Speaker {
                sounding,
                hz,
                milliwatts,
                rated_milliwatts,
            });
        }
        Some(state)
    }

    /// The chip pin a named part is wired to, which is what a test script
    /// addresses: `press btn1` becomes a level on that GPIO.
    ///
    /// The board is dropped, so this keeps its old meaning for board 0. Use
    /// [`Board::named_pin_on`] when the part may sit on another board and the
    /// board index matters.
    pub fn named_pin(&self, id: &str) -> Option<u8> {
        self.named_chip_pin(id).map(|(_, gpio)| gpio)
    }

    /// The board index and chip pin a named part is wired to.
    pub fn named_pin_on(&self, id: &str) -> Option<(u16, u8)> {
        self.named_chip_pin(id)
    }

    fn named_chip_pin(&self, id: &str) -> Option<(u16, u8)> {
        let index = self.flat.parts.iter().position(|p| p.id == id)? as u16;
        for members in &self.flat.nets {
            if members
                .iter()
                .any(|e| matches!(e, Endpoint::Part { part, .. } if *part == index))
                && let Some(chip) = members.iter().find_map(|e| e.chip_pin())
            {
                return Some(chip);
            }
        }
        None
    }

    /// A host pressed or released a named part. Returns false when the part
    /// does not take a press (an LED, a resistor), so a UI can tell.
    pub fn press(&mut self, id: &str, pressed: bool, now: Tick) -> bool {
        let Some(index) = self.flat.parts.iter().position(|p| p.id == id) else {
            return false;
        };
        if !self.parts[index].press(pressed) {
            return false;
        }
        self.clear_analog();
        self.settle(now);
        true
    }

    /// A host moved a continuous control on a named part, in permille. Returns
    /// false when the part has no such control.
    pub fn set_control(&mut self, id: &str, value: u16, now: Tick) -> bool {
        let Some(index) = self.flat.parts.iter().position(|p| p.id == id) else {
            return false;
        };
        if !self.parts[index].set_control(value) {
            return false;
        }
        self.clear_analog();
        self.settle(now);
        true
    }

    /// Load a host-supplied file tree onto a storage part's FAT volume.
    ///
    /// The attributes `image` and `files` are paths, which a browser build
    /// cannot read. This is the in-memory door: the same formatter, the same
    /// deterministic image, built from bytes the host already holds. The
    /// part's `size` decides the capacity.
    pub fn set_storage_files(
        &mut self,
        id: &str,
        files: &[(String, Vec<u8>)],
    ) -> Result<(), String> {
        let Some(Device::Spi {
            board,
            controller,
            chip_select,
        }) = self.storage_device(id)
        else {
            return Err(format!("{id:?} is not a storage part on an SPI bus"));
        };
        let spi = self.buses.spi_mut(board, controller);
        if let Some(card) = spi.device_as_mut::<MicroSd>(chip_select) {
            return card.load_files(files);
        }
        if let Some(flash) = spi.device_as_mut::<W25Q32>(chip_select) {
            return flash.load_files(files);
        }
        Err(format!(
            "{id:?} is not a microSD card or a W25Q flash this build can format"
        ))
    }

    /// Every file on a storage part's FAT volume, as the guest left it.
    ///
    /// A firmware that writes a log or a settings file leaves it on the
    /// volume; a host can read it back without a `save` path.
    pub fn storage_files(&mut self, id: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
        let Some(Device::Spi {
            board,
            controller,
            chip_select,
        }) = self.storage_device(id)
        else {
            return Err(format!("{id:?} is not a storage part on an SPI bus"));
        };
        let spi = self.buses.spi_mut(board, controller);
        if let Some(card) = spi.device_as::<MicroSd>(chip_select) {
            return card.files();
        }
        if let Some(flash) = spi.device_as::<W25Q32>(chip_select) {
            return flash.files();
        }
        Err(format!(
            "{id:?} is not a microSD card or a W25Q flash this build can read"
        ))
    }

    /// The bus attachment of a part that sits on one.
    fn storage_device(&self, id: &str) -> Option<Device> {
        self.flat
            .parts
            .iter()
            .find(|part| part.id == id)
            .and_then(|part| part.device)
    }

    /// A host set a named control (`pressed`, `temperature`, `lux`) on a part.
    /// The part reads the text in its own units; the board only settles the
    /// nets afterwards so the new value is visible to the chip at `now`.
    pub fn set_named_control(&mut self, id: &str, name: &str, value: &str, now: Tick) -> bool {
        // A board instance is not a leaf part, so its control is answered
        // here: `power` is its switch, not a pin level.
        if let Some(board) = self
            .flat
            .board_ids
            .iter()
            .position(|candidate| candidate == id)
        {
            let on = match value.trim().to_ascii_lowercase().as_str() {
                "on" | "true" | "1" | "high" => true,
                "off" | "false" | "0" | "low" => false,
                _ => return false,
            };
            if name != "power" {
                return false;
            }
            self.set_board_power(board as u16, on, now);
            return true;
        }
        let Some(index) = self.flat.parts.iter().position(|p| p.id == id) else {
            return false;
        };
        // Bus devices are not `Part`s: an I²C sensor's registers live behind
        // its controller, so its named controls are reached through the same
        // address the firmware talks to.
        let mpu = matches!(
            &self.flat.parts[index].engine,
            Engine::Builtin(name) if name == "mpu6050"
        );
        if mpu
            && let Some(Device::I2c {
                board,
                controller,
                address,
            }) = self.flat.parts[index].device
            && let Some(sensor) = self
                .buses
                .i2c
                .get_mut(&(board, controller))
                .and_then(|i2c| i2c.device_as_mut::<crate::bus_parts::Mpu6050>(address))
            && sensor.set_named_control(name, value)
        {
            self.clear_analog();
            self.settle(now);
            return true;
        }
        if !self.parts[index].set_named_control(name, value) {
            return false;
        }
        self.clear_analog();
        self.settle(now);
        true
    }

    /// Analog voltages board 0 holds on its chip pins, from parts that source
    /// one. A digital-only board returns nothing, and the pads keep whatever
    /// the backend gives them.
    pub fn analog_inputs(&self) -> Vec<(u8, f32)> {
        self.analog_inputs_on(0)
    }

    /// Analog voltages board `board` holds on its chip pins.
    ///
    /// A net is reported only to the board that has a chip pin on it, so one
    /// board's GPIO 4 cannot overwrite another's. A net spanning both boards
    /// reports the same voltage to both, which is what an ADC on either end
    /// would read.
    pub fn analog_inputs_on(&self, board: u16) -> Vec<(u8, f32)> {
        // With analog on, a solved node voltage is the truth and the part's
        // static `analog()` value is only the fallback when the solve failed.
        // With analog off, nothing is solved and the static path is untouched.
        let solved = if self.analog {
            self.analog_solution().ok()
        } else {
            None
        };
        let mut volts: BTreeMap<u8, f32> = BTreeMap::new();
        for members in &self.flat.nets {
            let Some(gpio) = members
                .iter()
                .filter_map(|e| e.chip_pin())
                .find_map(|(at, pin)| (at == board).then_some(pin))
            else {
                continue;
            };
            for &endpoint in members {
                let Endpoint::Part { part, pin } = endpoint else {
                    continue;
                };
                // A pin is analog either because its kind says so (a sensor
                // output) or because the part sources a sampled value (the
                // potentiometer's wiper).
                let analog_kind = self.flat.parts[part as usize]
                    .pin_kinds
                    .get(pin as usize)
                    .is_some_and(|kind| {
                        matches!(
                            kind,
                            PinKind::AnalogIn | PinKind::AnalogOut | PinKind::AnalogIo
                        )
                    });
                let static_value = self.parts[part as usize].analog(PinId(pin));
                if !analog_kind && static_value.is_none() {
                    continue;
                }
                let value = match &solved {
                    Some(solution) => match solution.node_voltage_pin(part, pin) {
                        Some(volts) => volts as f32,
                        // A floating analog node is not a voltage; leave the
                        // pad alone rather than inventing one.
                        None => continue,
                    },
                    None => match static_value {
                        Some(value) => value,
                        None => continue,
                    },
                };
                volts.insert(gpio, value);
            }
        }
        volts.into_iter().collect()
    }

    /// The resolved level on one pin of a named part, whichever net it sits on.
    /// A scenario asks about a pin this way because a part in series with a
    /// resistor is two nets away from the chip and still has a level.
    pub fn part_pin_level(&self, part: &str, pin: &str) -> Option<Level> {
        let index = self.flat.parts.iter().position(|p| p.id == part)? as u16;
        let flat_part = self.flat.parts.get(index as usize)?;
        let pin_index = flat_part.pins.iter().position(|name| name == pin)? as u16;
        for (id, members) in self.flat.nets.iter().enumerate() {
            let here = members.iter().any(
                |e| matches!(e, Endpoint::Part { part: p, pin: q } if *p == index && *q == pin_index),
            );
            if here {
                return Some(self.net_level[id]);
            }
        }
        None
    }

    /// The level the chip sees on the pin a named part is wired to.
    ///
    /// The board is the one the part's net actually reaches, so this is
    /// already board-correct for a part on any board. Use
    /// [`Board::chip_pin_level_on`] to insist on a particular board.
    pub fn chip_pin_level(&self, part: &str) -> Option<Level> {
        let (board, gpio) = self.named_chip_pin(part)?;
        self.chip_level_on(board, gpio)
    }

    /// The level board `board`'s chip sees on the pin a named part is wired
    /// to. `None` when the part is not wired to that board.
    pub fn chip_pin_level_on(&self, board: u16, part: &str) -> Option<Level> {
        let (at, gpio) = self.named_chip_pin(part)?;
        (at == board)
            .then(|| self.chip_level_on(board, gpio))
            .flatten()
    }

    pub fn part_ids(&self) -> impl Iterator<Item = &str> {
        self.flat.parts.iter().map(|p| p.id.as_str())
    }

    /// Begin recording net transitions for [`Board::vcd`]. Time 0 of the
    /// waveform is the moment this is called, so a trace started after boot
    /// shows the board as the chip first sees it.
    pub fn start_trace(&mut self) {
        self.trace_initial = self.net_level.clone();
        self.trace_started = self.now;
        self.trace = Some(Vec::new());
        self.observed.clear();
        self.observed_levels.clear();
        self.analog_trace = Some(Vec::new());
    }

    /// Watch a point in the circuit.
    ///
    /// `point` is either `<board>:<pin>` with a board instance id and any
    /// header pin — a GPIO by name or number (`esp:GPIO8`, `esp:GP0`, `b:4`)
    /// or a supply pin (`esp:3V3`, `esp:VSYS`, `esp:GND`) — or `<part>:<pin>`
    /// with a part id and the pin name the catalog gives it (`led1:A`,
    /// `esp/led_pwr:A`). The name is what the host prints and draws, so it has
    /// to be unique. There is no channel limit, and a pin nothing is wired to
    /// is still a point: it reads high impedance.
    ///
    /// A probe records nothing until [`Board::start_trace`]; registering one
    /// after a run has begun starts its channel empty rather than inventing a
    /// past.
    pub fn add_probe(&mut self, name: &str, point: &str) -> Result<(), String> {
        if self.probes.iter().any(|probe| probe.name == name) {
            return Err(format!("probe {name:?} is already defined"));
        }
        let endpoint = self.probe_endpoint(point)?;
        // An unwired pad is still a point a scope can watch: it reads high
        // impedance, which is what the pin actually is. `u16::MAX` names no
        // net, so every record lookup misses and the channel stays flat.
        let net = self
            .flat
            .endpoint_net
            .get(&endpoint)
            .copied()
            .unwrap_or(u16::MAX);
        self.probes.push(Probe {
            name: name.to_string(),
            point: point.to_string(),
            net,
        });
        Ok(())
    }

    /// The points this board is watching.
    pub fn probes(&self) -> &[Probe] {
        &self.probes
    }

    /// Every probe's record, with the measurements taken from it.
    ///
    /// The digital part is the net trace and the analog part is the solved
    /// voltage at each settle, so a channel is a step waveform: it holds the
    /// last value between changes rather than sampling a fixed grid.
    pub fn scope(&self) -> Vec<Channel> {
        let recorded = self.recorded();
        probe::channels(
            &self.probes,
            &recorded,
            self.analog_trace.as_deref().unwrap_or(&[]),
            &self.trace_initial,
            self.trace.as_ref().map(|_| self.trace_started),
        )
    }

    /// The net transitions the scope and the VCD read: settled edges and
    /// per-peripheral edges in one time-ordered record.
    fn recorded(&self) -> Vec<(Tick, u16, Level)> {
        let mut all = self.trace.clone().unwrap_or_default();
        all.extend(self.observed.iter().copied());
        all.sort_by_key(|(at, ..)| *at);
        all
    }

    /// Resolve `point` to the endpoint its net is found through.
    fn probe_endpoint(&self, point: &str) -> Result<Endpoint, String> {
        let (head, tail) = point.split_once(':').ok_or_else(|| {
            format!(
                "{point:?} is not a point; write <board>:<GPIO> or <part>:<pin>, \
                 e.g. {}:GPIO8 or led1:A",
                self.flat
                    .board_ids
                    .first()
                    .map(String::as_str)
                    .unwrap_or("esp")
            )
        })?;
        if let Some(board) = self.flat.board_ids.iter().position(|id| id == head) {
            let board = board as u16;
            // Any header pin is a point: a GPIO by name (`GP0`) or number
            // (`GPIO0`, `0`), and a supply pin (`3V3`, `VSYS`, `GND`) too, so
            // a scope can watch a board being switched on.
            let info = &self.flat.boards[usize::from(board)];
            if let Some(endpoint) = crate::flatten::header_endpoint(info, tail, board) {
                return Ok(endpoint);
            }
            if let Some(endpoint) = info
                .header
                .iter()
                .find(|pin| pin.name.eq_ignore_ascii_case(tail))
                .and_then(|pin| crate::flatten::header_endpoint(info, &pin.name, board))
            {
                return Ok(endpoint);
            }
            let number = tail.strip_prefix("GPIO").unwrap_or(tail);
            let gpio: u8 = number.parse().map_err(|_| {
                format!(
                    "{point:?}: {tail:?} is not a pin of board {head:?}; \
                     write a header pin ({})",
                    info.header
                        .iter()
                        .take(8)
                        .map(|pin| pin.name.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            })?;
            return Ok(Endpoint::chip(board, gpio));
        }
        let Some(part) = self.flat.parts.iter().position(|part| part.id == head) else {
            return Err(format!(
                "{point:?}: {head:?} is neither a board ({}) nor a part in diagram.json",
                self.flat.board_ids.join(", ")
            ));
        };
        let flat_part = &self.flat.parts[part];
        let pin = flat_part
            .pins
            .iter()
            .position(|name| name == tail)
            .ok_or_else(|| {
                format!(
                    "{point:?}: part {head:?} has no pin {tail:?}; its pins are {}",
                    flat_part.pins.join(", ")
                )
            })?;
        Ok(Endpoint::Part {
            part: part as u16,
            pin: pin as u16,
        })
    }

    /// Record the solved voltage on every probed net.
    ///
    /// Called after each settle while a trace is running. The solution only
    /// changes when a drive does, so the analog channel is sampled at change
    /// points rather than on a fixed time grid: a scope draws exactly the
    /// states the circuit was in, with no resampling error.
    fn sample_analog(&mut self, now: Tick) {
        if !self.analog || self.probes.is_empty() || self.analog_trace.is_none() {
            return;
        }
        let Ok(solution) = self.analog_solution() else {
            return;
        };
        let samples: Vec<(u16, f64)> = self
            .probes
            .iter()
            .filter_map(|probe| {
                solution
                    .node_voltage_net(probe.net)
                    .map(|volts| (probe.net, volts))
            })
            .collect();
        let Some(trace) = self.analog_trace.as_mut() else {
            return;
        };
        for (net, volts) in samples {
            // A fixed-point settle runs several passes at one tick; the state
            // that matters is the settled one, so a repeated sample replaces
            // the earlier value instead of stacking at the same instant.
            let duplicate = trace
                .iter()
                .rev()
                .take_while(|(at, ..)| *at == now)
                .any(|(_, recorded, _)| *recorded == net);
            if duplicate {
                if let Some(last) = trace
                    .iter_mut()
                    .rev()
                    .find(|(at, recorded, _)| *at == now && *recorded == net)
                {
                    last.2 = volts;
                }
            } else {
                trace.push((now, net, volts));
            }
        }
    }

    /// How many transitions have been recorded, for a caller that wants to
    /// bound a capture.
    pub fn trace_len(&self) -> usize {
        self.trace.as_ref().map_or(0, Vec::len) + self.observed.len()
    }

    /// The recorded waveform as a Value Change Dump, with one channel per net.
    ///
    /// Nanoseconds are the timescale because that is the simulator's unit; a
    /// viewer such as PulseView or GTKWave reads the file directly. Net names
    /// carry their first endpoint (`net3_esp_GPIO8`) so a waveform is readable
    /// without cross-referencing the diagram.
    pub fn vcd(&self) -> String {
        let mut out = String::from("$timescale 1ns $end\n$scope module litz $end\n");
        for id in 0..self.flat.nets.len() {
            out.push_str(&format!("$var wire 1 n{id} {} $end\n", self.net_name(id)));
        }
        out.push_str("$upscope $end\n$enddefinitions $end\n#0\n");
        for (id, level) in self.trace_initial.iter().enumerate() {
            out.push_str(&format!("{}n{id}\n", vcd_value(*level)));
        }
        let mut last = 0;
        for (at, net, level) in self.recorded() {
            if at != last {
                out.push_str(&format!("#{at}\n"));
                last = at;
            }
            out.push_str(&format!("{}n{net}\n", vcd_value(level)));
        }
        out
    }

    fn net_name(&self, id: usize) -> String {
        let mut name = format!("net{id}");
        if let Some(endpoint) = self.flat.nets[id].first() {
            let label = match *endpoint {
                // Board 0 keeps the old `gpio4` name so a single-board VCD is
                // byte-for-byte unchanged; another board is prefixed so the
                // two `gpio4`s in one waveform cannot collide.
                Endpoint::Chip(gpio) => format!("gpio{gpio}"),
                Endpoint::ChipOn { board, pin } => format!("b{board}_gpio{pin}"),
                Endpoint::Part { part, pin } => {
                    let flat = &self.flat.parts[part as usize];
                    format!(
                        "{}_{}",
                        flat.id,
                        flat.pins.get(pin as usize).map_or("?", String::as_str)
                    )
                }
                Endpoint::Rail(rail) => rail.name().into(),
                // Board 0 keeps the bare rail name so a single-board VCD is
                // unchanged; a second board is prefixed like its GPIOs.
                Endpoint::BoardRail { board: 0, rail } => rail.name().into(),
                Endpoint::BoardRail { board, rail } => format!("b{board}_{}", rail.name()),
            };
            name.push('_');
            name.push_str(&label);
        }
        name.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '_' {
                    c
                } else {
                    '_'
                }
            })
            .collect()
    }

    fn settle(&mut self, now: Tick) -> bool {
        self.now = now;
        let mut converged = false;
        for _ in 0..MAX_SETTLE_ITERATIONS {
            let mut changed = false;
            {
                let Self {
                    flat,
                    parts,
                    net_level,
                    chip_drive,
                    trace,
                    powered,
                    power_switch,
                    ..
                } = self;
                for (id, members) in flat.nets.iter().enumerate() {
                    let level = resolve(flat, members, chip_drive, parts, powered, power_switch)
                        .unwrap_or(Level::HighZ);
                    if level != net_level[id] {
                        net_level[id] = level;
                        changed = true;
                        if let Some(trace) = trace {
                            trace.push((now, id as u16, level));
                        }
                        for endpoint in members {
                            if let Endpoint::Part { part, pin } = *endpoint {
                                parts[part as usize].set_pin(PinId(pin), level, now);
                            }
                        }
                    }
                }
            }
            // A board's 3V3 follows its powered state, and its powered state
            // follows the supply pins this pass just resolved: one more pass
            // after a power edge, and the loop is settled.
            if self.recompute_power() {
                changed = true;
            }
            if !changed {
                converged = true;
                break;
            }
        }

        let mut conflicts = Vec::new();
        if !converged {
            conflicts.push(Conflict {
                net: u16::MAX,
                detail: "the board did not settle; a passive loop is feeding itself".into(),
            });
        }
        for (id, members) in self.flat.nets.iter().enumerate() {
            if let Err(detail) = resolve(
                &self.flat,
                members,
                &self.chip_drive,
                &self.parts,
                &self.powered,
                &self.power_switch,
            ) {
                conflicts.push(Conflict {
                    net: id as u16,
                    detail,
                });
            }
        }
        self.conflicts = conflicts;

        let mut pending = std::mem::take(&mut self.pending_inputs);
        for (id, members) in self.flat.nets.iter().enumerate() {
            let level = self.net_level[id];
            for endpoint in members {
                let Some((board, gpio)) = endpoint.chip_pin() else {
                    continue;
                };
                if self.chip_level.get(&(board, gpio)) != Some(&level) {
                    self.chip_level.insert((board, gpio), level);
                    pending.push((board, gpio, level));
                }
            }
        }
        self.pending_inputs = pending;
        let unsettled = !self.pending_inputs.is_empty();
        self.sample_analog(now);
        unsettled
    }

    /// Recompute each board's powered state from its switch and its supply
    /// pins, and report whether any board changed.
    ///
    /// A board is powered when its own switch is on or when an external
    /// source holds its VSYS or VBUS pin high. The reverse holds too: a board
    /// whose switch is on drives those pins, so a wire from one board's 5 V
    /// header to another's VSYS powers the second from the first.
    fn recompute_power(&mut self) -> bool {
        let mut changed = false;
        for board in 0..self.power_switch.len() {
            let index = board as u16;
            let external = [crate::Rail::V5, crate::Rail::Vin]
                .into_iter()
                .any(|rail| self.rail_level(index, rail) == Some(Level::High));
            let powered = self.power_switch[board] || external;
            if powered != self.powered[board] {
                self.powered[board] = powered;
                changed = true;
            }
        }
        if changed {
            self.clear_analog();
        }
        changed
    }

    /// The settled level on one of a board's own supply rails.
    fn rail_level(&self, board: u16, rail: crate::Rail) -> Option<Level> {
        let endpoint = crate::flatten::supply_endpoint(board, rail);
        let net = *self.flat.endpoint_net.get(&endpoint)?;
        self.net_level.get(usize::from(net)).copied()
    }
}

/// Build a part's digital behaviour, tolerating an analog-only engine that
/// this build does not implement yet.
///
/// A capacitor, inductor, transistor or op-amp only matters to the analog
/// view; its pins carry no digital drive. If `parts::build` reports that the
/// engine is not in this build, a silent shell keeps the pins as net
/// endpoints so the analog solver can read them. A genuine error from a known
/// engine is still propagated.
fn build_part(
    part: &crate::flatten::FlatPart,
    radios: &RadioHubHandle,
    controls: &amps::AudioControls,
) -> Result<Box<dyn Part>, BuildError> {
    match parts::build_with_controls(part, radios, controls) {
        Ok(built) => Ok(built),
        Err(error)
            if analog::is_analog_only_engine(part)
                && error.to_string().contains("which this build does not have") =>
        {
            Ok(Box::new(parts::BusShell))
        }
        Err(error) => Err(error),
    }
}

/// The tick an idle UART line goes high before a frame starting at `start`.
///
/// A transmitter's first edge is the start bit falling from idle high, but a
/// pad that has not driven yet reads high impedance, so the trace would begin
/// on the falling edge with no level before it. Seeding high one bit time
/// earlier gives the analyzer the edge a receiver actually sees, which is what
/// makes the first byte decode like every later one.
fn uart_idle_before(start: Tick, baud: u32) -> Tick {
    let bit = (TICKS_PER_SEC / u64::from(baud.max(1))).max(1);
    start.saturating_sub(bit)
}

/// The 64-bit FNV-1a hash of `bytes`.
///
/// A display model with no change counter needs some stable value that moves
/// with its pixels and does not depend on the process, so the version a host
/// polls is the same in a browser, in a test and across runs.
fn fnv1a(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325u64, |hash, &byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

/// The one-character value a VCD uses for a level.
fn vcd_value(level: Level) -> char {
    match level {
        Level::Low => '0',
        Level::High => '1',
        Level::HighZ => 'z',
    }
}

fn resolve(
    flat: &FlatBoard,
    members: &[Endpoint],
    chip_drive: &BTreeMap<(u16, u8), Drive>,
    parts: &[Box<dyn Part>],
    powered: &[bool],
    power_switch: &[bool],
) -> Result<Level, String> {
    let mut strong: Option<(Level, Endpoint)> = None;
    let mut weak: Option<(Level, Endpoint)> = None;
    let mut weak_split = false;
    for &endpoint in members {
        let drive = match endpoint {
            Endpoint::Chip(_) | Endpoint::ChipOn { .. } => {
                // `chip_pin` never fails for these two arms; the board index
                // is what keeps two GPIO 4s apart in the drive map. A chip
                // that has lost power holds nothing back: its pads load
                // toward ground through their protection diodes, the same
                // bleed a dead rail has. Weak, so a part or another board
                // still decides the net, and a passive that was mirroring the
                // dead pad's last level cannot keep itself alive.
                let (board, gpio) = endpoint.chip_pin().expect("chip endpoint");
                if powered.get(usize::from(board)).copied().unwrap_or(true) {
                    chip_drive
                        .get(&(board, gpio))
                        .copied()
                        .unwrap_or(Drive::HIGH_Z)
                } else {
                    Drive::weak(Level::Low)
                }
            }
            Endpoint::Part { part, pin } => parts[part as usize].drive(PinId(pin)),
            Endpoint::Rail(rail) => Drive::strong(rail.level()),
            Endpoint::BoardRail { board, rail } => {
                let board = usize::from(board);
                let live = match rail {
                    // The regulator output exists only while the board runs.
                    crate::Rail::V33 => powered.get(board).copied().unwrap_or(true),
                    // The supply pins are the board's input. A board that is
                    // switched on feeds them; otherwise an external source on
                    // the wire decides, and a floating pin drives nothing.
                    crate::Rail::V5 | crate::Rail::Vin => {
                        power_switch.get(board).copied().unwrap_or(true)
                    }
                    crate::Rail::Gnd => true,
                };
                if live {
                    Drive::strong(rail.level())
                } else {
                    // A dead rail does not float: its load and bleed path hold
                    // it near ground. Weak, so anything that supplies the
                    // board from outside still wins.
                    Drive::weak(Level::Low)
                }
            }
        };
        if !drive.is_driving() {
            continue;
        }
        let slot = match drive.strength {
            Strength::Strong => &mut strong,
            Strength::Weak => &mut weak,
        };
        match slot {
            None => *slot = Some((drive.level, endpoint)),
            Some((level, _)) if *level == drive.level => {}
            Some((_, first)) if drive.strength == Strength::Strong => {
                return Err(format!(
                    "{} and {} drive the net to opposite levels",
                    describe(flat, *first),
                    describe(flat, endpoint)
                ));
            }
            // Two resistors pulling apart is a divider, not a fault: legal
            // hardware holding an indeterminate level. Two states cannot say
            // "half way", so the net reads as floating.
            Some(_) => weak_split = true,
        }
    }
    Ok(match strong {
        Some((level, _)) => level,
        None if weak_split => Level::HighZ,
        None => weak.map_or(Level::HighZ, |(level, _)| level),
    })
}

fn describe(flat: &FlatBoard, endpoint: Endpoint) -> String {
    match endpoint {
        // Board 0 keeps the wording every existing conflict message used; a
        // second board is named so a short between two boards is readable.
        Endpoint::Chip(gpio) => format!("chip GPIO{gpio}"),
        Endpoint::ChipOn { board, pin } => format!("chip {board} GPIO{pin}"),
        Endpoint::Rail(rail) => format!("{rail:?}"),
        Endpoint::BoardRail { board, rail } => {
            format!("board {board} {}", rail.header_name())
        }
        Endpoint::Part { part, pin } => {
            let p = &flat.parts[part as usize];
            let name = p.pins.get(pin as usize).map(String::as_str).unwrap_or("?");
            format!("{}:{name}", p.id)
        }
    }
}
