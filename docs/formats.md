# Litz file formats

Five primary files describe a simulation. Three describe hardware, two describe how to run it.

| File | Answers | Written by |
|---|---|---|
| `diagram.json` | what is placed and what is wired to what | editors, hand |
| `part.toml` | what a leaf component is and how it behaves | maintainers |
| `board.toml` (+ onboard schematic) | what a dev board is | maintainers |
| `litz.toml` | which firmware to run and what to assert | project author |
| `litz.lock` | which catalog versions produced a result | the runner |

Three more formats feed a run: `litz.build.toml` (§13) builds firmware, `scenario.yaml` (§14) drives a scripted session, and the session JSON accepted by `litz_new_json` is part of the runtime host ABI (§12.1). Observation outputs (VCD, scope CSV, scope JSON and pcap) are in §15.

Circuits are JSON; manifests are TOML because they are read and edited by people, and comments matter.

Two rules override everything else:

1. **Presentation never changes behaviour.** Coordinates, rotation, `hide`, wire colour and wire routing are parsed so a file round-trips, then dropped. Two diagrams that differ only in geometry simulate identically.
2. **Catalog ids never change.** `litz-led` means the same thing forever. Behaviour may change under a version bump; the name may not.

## 1. Circuit: `diagram.json`

```json
{
  "version": 1,
  "author": "Litz",
  "editor": "litz",
  "parts": [
    { "id": "esp",  "type": "board-esp32-c3-devkitm-1", "attrs": {} },
    { "id": "r1",   "type": "litz-resistor", "attrs": { "value": "220" } },
    { "id": "led1", "type": "litz-led", "attrs": { "color": "green" } }
  ],
  "connections": [
    ["esp:GPIO8", "r1:1", "green", []],
    ["r1:2", "led1:A", "green", []],
    ["led1:C", "esp:GND.1", "black", []],
    ["esp:TX", "$serialMonitor:RX", "", []]
  ]
}
```

| Key | Required | Meaning |
|---|---|---|
| `version` | no, default 1 | schema version |
| `author`, `editor` | no | provenance, retained |
| `parts` | no, default empty | placed instances |
| `connections` | no, default empty | wires |
| `dependencies` | no | editor metadata, retained |

A part instance:

| Field | Required | Meaning |
|---|---|---|
| `id` | yes | unique in the file; `$` is reserved for host names |
| `type` | yes | catalog key |
| `attrs` | no | scalar attributes, validated against the catalog |
| `left`, `top`, `rotate`, `hide` | no | presentation only |

Unknown keys at any level are retained in `extra` rather than rejected, so a file from a newer editor still loads. A connection is a four-element array `[from, to, colour, route]`. Only the first two elements carry meaning; `colour` is kept for round-tripping and `route` is accepted and discarded. A three-way join is written as three connections; there are no junction markers.

### 1.1 Pin references

```
part:pin            esp:GPIO8
part:pin.index      esp:GND.1        second GND contact
$rail               $gnd, $v33, $v5, $vin
$host:pin           $serialMonitor:RX
```

The trailing dot-segment is an index **only when it is all digits**. `btn1:1.l` is a pin literally named `1.l`, which is what the pushbutton part uses. `GND` with no index means the first contact.

Host devices and rails do not need a `parts` entry. They are the only `$` names a diagram may use:

| Name | Meaning |
|---|---|
| `$serialMonitor` | host serial endpoint accepted for compatibility; the runner reads the chip's UART0 directly, so a wire to it is decorative |
| `$gnd` | global ground, shared by every board |
| `$v33`, `$v5`, `$vin` | a shared external supply |

A board's own supply pins are not the global rails: `pico:3V3` is the Pico's regulator output and `nano:5V` is the Nano's, so wiring two boards' `3V3` pins together joins those two supplies instead of naming one global net. Wiring `pico:VSYS` to `nano:5V` powers the Pico from the Nano. Each board also accepts a `power` boolean attribute (default `true`) for whether its own switch is on.

## 2. Part: `part.toml`

A leaf component. One file per catalog entry; a directory of them is a catalog.

```toml
[part]
id = "litz-led"
name = "LED"
version = "1.0.0"
description = "5 mm through-hole LED"
license = "MIT"

[pins.A]
kind = "digital-in"
number = 1
label = "anode"

[pins.C]
kind = "ground"
number = 2

[attrs.color]
type = "enum"
values = ["red", "green", "blue", "yellow"]
default = "red"

[simulation]
backend = "builtin"
engine = "led"
```

`[part]` fields: `id` (required, immutable), `name`, `version` (semver, required), `description`, `license`.

Pin fields: `kind` (required), `number` (package pin, presentation), `repeat` (how many contacts share the name, default 1), `label`.

`kind` is one of `digital-in`, `digital-out`, `digital-io`, `analog-in`, `analog-out`, `analog-io`, `passive`, `power`, `ground`, `nc`, or one of the bus kinds `i2c-sda`, `i2c-scl`, `spi-mosi`, `spi-miso`, `spi-sck`, `spi-cs`, `uart-tx`, `uart-rx`. A bus kind says what the wire carrying that pin is; it is what lets flatten find the SDA, SCL, clock, chip-select and UART lines of a device without reading its engine.

Attribute fields: `type` (required; `bool`, `int`, `float`, `string`, `enum`), `values` (enum only, non-empty), `default` (must match `type`; for an enum it must be one of `values`).

### 2.1 Buses

A part that answers transactions instead of pin levels declares the one bus it sits on. The section name is the bus kind and controller index, and the body carries that kind's one field:

```toml
[buses.i2c0]
address = 0x76        # 7-bit I2C address; 0x08..=0x7f

[buses.spi0]
cs = "CS"             # the pin name that acts as chip select; that pin must be spi-cs

[buses.uart0]
port = 0              # the UART port; must agree with the name's index
```

The declared bus and the diagram's wires are the whole source of membership. The part's bus pins (`i2c-sda`/`i2c-scl`, `spi-sck`/`spi-mosi`/`spi-miso`/`spi-cs`, `uart-tx`/`uart-rx`) must each be wired to a chip pin; those are the GPIOs the bus uses. There is no second declaration on the board or in the header `functions`: a pin carrying a bus role is the declaration. Power and ground pins of a bus part remain ordinary pins, so a VCC and GND wire still reach the rails; the part's pin-level side never drives them. The device belongs to the board whose chip pin its bus pins reach, and the fabric is keyed by board and controller: two boards may each wire their own `i2c0`, and a declaration whose bus pins land on two different boards is refused rather than guessed.

A part may declare at most one `[buses.*]` section, and each kind requires exactly its own field: `i2c` takes `address`, `spi` takes `cs`, `uart` takes `port`. The catalog rejects a missing or foreign field, a second section, a non-canonical name such as `i2c01`, and a UART name whose `port` disagrees with its index. Flatten rejects ambiguous wiring: two devices at one address on one controller, two devices whose declared bus pins resolve to different GPIOs for the same controller, two devices on one chip select or UART port, and one GPIO claimed by two different bus roles. An SPI device needs `spi-sck`, its named `spi-cs`, and at least one of `spi-mosi` or `spi-miso`.

Simulation backends:

| Backend | Required | Meaning |
|---|---|---|
| `builtin` | `engine` | a model compiled into the runner, selected by name |
| `wasm` | `module` | a `.wasm` implementing the part ABI; `abi` defaults to `litz-part-2` (`litz-part-1` is still accepted) |

### 2.2 Builtin engines

These ids and engine names are Rust models compiled into the runner. The id is the stable name a `diagram.json` uses; a part is listed with the attributes that carry its simulated value.

| Part id | `engine` | Bus / pins | Attributes and control |
|---|---|---|---|
| `litz-ssd1306` | `ssd1306` | `[buses.i2c0] address = 0x3c`; `SDA`, `SCL` | none; 128x64 page-addressed GDDRAM |
| `litz-ds3231` | `ds3231` | `[buses.i2c0] address = 0x68`; `SDA`, `SCL` | `time` (`YYYY-MM-DDTHH:MM:SS`, default `2024-01-01T00:00:00`), `weekday` (1–7), `temperature` (°C); all in BCD registers |
| `litz-pcf8574` | `pcf8574` | `[buses.i2c0] address = 0x20`; `SDA`, `SCL` | none; `P0`–`P7` are a quasi-bidirectional port |
| `litz-mpu6050` | `mpu6050` | `[buses.i2c0] address = 0x68`; `SDA`, `SCL` | `ax`, `ay`, `az` (g, default 0/0/1) and `gx`, `gy`, `gz` (deg/s, default 0) |
| `litz-mcp3008` | `mcp3008` | `[buses.spi0] cs = "CS"`; `CLK`, `DIN`, `DOUT`, `CS`, `CH0`–`CH7` | `v0`–`v7` (volts per channel, default 0), `vref` (default 3.3) |
| `litz-dht22` | `dht22` | `SDA` (single wire) | `temperature` (°C, default 25), `humidity` (% default 50); a control moves temperature across −40…80 °C |
| `litz-pms5003` | `pms5003` | `[buses.uart0]`; `TX`, `RX` | `pm1`, `pm25`, `pm10` (µg/m³, defaults 4/7/9), `interval` (ms, default 1000); a 32-byte Plantower frame with checksum once per interval |
| `litz-hc-sr04` | `hc-sr04` | `TRIG`, `ECHO` | `distance` (cm, default 100); a control spans 2…400 cm |
| `litz-pir-motion-sensor` | `pir-motion-sensor` | `OUT` | a control at or above half raises `OUT` |
| `litz-photoresistor-sensor` | `photoresistor-sensor` | `AO`, `DO` | `light` (0–1000, default 500); a control moves the light level |
| `litz-ntc-temperature-sensor` | `ntc-temperature-sensor` | `AO`, `DO` | `temperature` (°C, default 25); a control spans −20…100 °C |
| `litz-rgb-led` | `rgb-led` | `R`, `G`, `B`, `COM` | none; a channel is on when its pin is high |
| `litz-led-bar-graph` | `led-bar-graph` | `A1`–`A10`, `C` | none; the count of high anodes is the bar level |
| `litz-relay` | `relay` | `IN`, `NO`, `NC`, `COM` | none; a high `IN` energizes the coil and moves COM to NO |
| `litz-l293d` | `l293d` | `IN1`, `IN2`, `EN`, `OUT1`, `OUT2` | none; `EN` enables the bridge and the two inputs pick direction or brake |
| `litz-74hc165` | `74hc165` | `D0`–`D7`, `PL`, `CP`, `CE`, `DS`, `Q7`, `Q7_N` | none; `PL` low loads, each rising `CP` shifts out MSB first |
| `litz-74hc138` | `74hc138` | `A0`–`A2`, `E1`, `E2`, `E3`, `Y0`–`Y7` | none; `E1`/`E2` active low, `E3` active high, outputs active low |
| `litz-capacitor` | `capacitor` | `1`, `2` | `value` (capacitance text, default `100n`); open at DC |
| `litz-inductor` | `inductor` | `1`, `2` | `value` (inductance text, default `10mH`); short at DC |
| `litz-bjt` | `bjt` | `C`, `B`, `E` | `polarity` (`npn`/`pnp`), `beta` (default 100), `vbe` (default 0.7 V) |
| `litz-mosfet` | `mosfet` | `D`, `G`, `S` | `channel` (`n`/`p`), `vth` (default 2.0 V) |
| `litz-opamp` | `opamp` | `+`, `-`, `OUT`, `V+`, `V-` | `gain` (default 100000) |

The last five are analog shells: `crates/litz-board/src/analog.rs` interprets them; their pin-level model only validates the pins and, for the inductor, passes DC through weakly.

A host control is the ABI's `set_control(permille)`: 0 is the bottom of the part's range and 1000 the top. A sensor also starts from its manifest attribute, so a diagram with no control wired still reads a sensible value. Timing parts use simulated nanoseconds only: the DHT22 frame, the HC-SR04 ECHO pulse and the PMS5003 measurement interval are scheduled through `next_event`/`advance` or the `Tick` a poll carries, never a wall clock.

The fourth group covers protocol displays, analog modules and bus sensors. Several ids share one engine where the electrical behaviour is identical; the attribute that differs is named in the last column.

| Part id | `engine` | Bus / pins | Attributes and control |
|---|---|---|---|
| `litz-tm1637-7segment` | `tm1637` | `CLK`, `DIO` | `color`, `type`; six display registers written with the two-wire start/bit/acknowledge sequence |
| `litz-max7219-matrix` | `max7219` | `[buses.spi0] cs = "CS"`; `DIN`, `CLK`, `DOUT` | `chain`, `color`, `layout`; 16-bit register words fill the row RAM |
| `litz-nokia-5110-screen` | `pcd8544` | `[buses.spi0] cs = "CE"`; `RST`, `DC`, `DIN`, `CLK`, `BL` | `color`; 84x48 bank framebuffer, 0x00 command / 0x40 data framing |
| `litz-ky-040` | `rotary-encoder` | `CLK`, `DT`, `SW` | none; shares the quadrature model with `litz-rotary-encoder` |
| `litz-reed-switch` | `reed-switch` | `1`, `2` | none; a magnet closes the contact (the tilt-switch model) |
| `litz-soil-moisture-sensor` | `analog-sensor` | `AO`, `DO` | `value` (0–1000), `threshold`, `activeLow`, `vref` |
| `litz-sound-sensor` | `analog-sensor` | `AO`, `DO` | same attributes as the soil sensor |
| `litz-vibration-sensor` | `analog-sensor` | `AO`, `DO` | same attributes as the soil sensor |
| `litz-rain-sensor` | `analog-sensor` | `AO`, `DO` | same attributes, defaulting to an active-low output |
| `litz-water-level-sensor` | `analog-sensor` | `AO` | `value`, `threshold`, `vref` |
| `litz-dc-motor` | `dc-motor` | `IN1`, `IN2`, `PWM` | none; direction from the inputs, speed from the measured PWM duty; a control sets signed speed |
| `litz-vibration-motor` | `vibration-motor` | `1`, `2` | none; runs while pin 1 is high and pin 2 is low |
| `litz-traffic-light` | `traffic-light` | `R`, `Y`, `G` | none; any driven lamp reports the module on |
| `litz-led-strip` | `neopixel` | `DIN`, `DOUT` | `pixels`; shares the WS2812 decoder |
| `litz-led-matrix` | `neopixel` | `DIN`, `DOUT` | `rows`, `cols`; shares the WS2812 decoder |
| `litz-relay-module` | `relay` | `IN`, `NC`, `COM`, `NO` | `transistor`; shares the single-pole relay model |
| `litz-clock-generator` | `clock-generator` | `CLK` | `frequency` (Hz with optional `k`/`m` suffix, default `10k`); edges are scheduled on simulated time |
| `litz-oscillator` | `oscillator` | `VCC`, `GND`, `OUT`, `EN` | `frequency` (Hz with optional `k`/`m` suffix, default `16m`, up to 100 MHz), `duty` (percent, default `50`), `startup` (default `1ms`, with `ns`/`us`/`ms`/`s` suffixes), `enable` (`high` or `low`, default `high`). A powered oscillator can: `OUT` is high-Z until `VCC` is high, starts after `startup`, and stops when `EN` is not asserted |
| `litz-crystal` | `crystal` | `1`, `2` | `frequency` (nominal load resonance, default `16m`), `load_capacitance` (default `12p`), `shunt_capacitance` (default `5p`), `esr` (default `50`). The analog view solves the Butterworth-Van Dyke model, with the motional series branch in parallel with `C0`. A bare crystal does not drive a clock without an amplifier, so it has no digital behaviour of its own |
| `litz-signal-generator` | `signal-generator` | `OUT`, `GND` | `wave` (`square`, `sine`, `triangle`, `sawtooth`), `frequency` (default `1k`, clamped 1 Hz–1 MHz), `duty` (percent, default `50`), `amplitude` (peak-to-peak volts, default `3.3`), `offset` (volts, default half the amplitude), `phase` (degrees); a square is scheduled edge by edge, other shapes step 64 times per period |
| `litz-speaker` | `speaker` | `1`, `2` | `power` (rated watts, default `0.5`; `0.5W` and `500mW` also parse), `resistance` (voice-coil ohms, default `8`). The analog view adds that resistance across the terminals; the audio graph reports the coil power in `PartState::Speaker` against the rating, and a digital-only board reports a tone like a buzzer |
| `litz-microphone` | `microphone` | `VCC`, `GND`, `OUT` | `wave` (default `sine`), `frequency` (default `440`), `amplitude` (peak-to-peak volts around the bias, default `0.1`), `offset` (bias volts, default `1.65`). `OUT` is an analog source and never drives the pad digitally; a host can change `frequency`, `amplitude`, `offset` and `mute` on the running part |
| `litz-sn76489` | `sn76489` | `AUDIO`, `CE`, `D0`–`D7`, `GND`, `VCC`, `WE` | none; the data bus is sampled on the rising edge of `/WE` while `/CE` is low, giving three tone channels and one noise channel. `AUDIO` is the thresholded 2 dB-step mix, and `analog()` reports the same mix in volts |
| `litz-ym3812` | `ym3812` | `A0`, `CS`, `D0`–`D7`, `GND`, `MO`, `RD`, `SH`, `SY`, `VCC`, `WR` | `clock` (master hertz, default `3579545`). An address write selects a register and a data write latches it on the rising edge of `/WR`; a read with `/CS` and `/RD` low returns the status byte. Nine two-operator FM channels, the OPL2 waveforms, rhythm mode and both timers. Every 72 master clocks the mixed sample leaves as a 16-bit LSB-first frame on `MO`, clocked by `SY` at a quarter of the master clock and framed by `SH`; the chip has no DAC, so `MO`, `SY` and `SH` feed a `litz-ym3014b` |
| `litz-ym3014b` | `ym3014b` | `CLOCK`, `GND`, `LOAD`, `MP`, `OUT`, `RB`, `SD`, `VDD` | `supply` (volts, default `5`). Shifts `SD` on each `CLOCK` rising edge and latches the word on the trailing edge of `LOAD`. The 16-bit word carries three ignored bits, a 10-bit offset-binary mantissa and a 3-bit exponent; `OUT` sits at `MP + VDD/4 × (mantissa/512 + 1/1024) × 2^(exponent-7)`, and exponent 0 holds the previous value. `RB` is the internal half-supply reference for the buffer that drives `MP` |
| `litz-ay-3-8910` | `ay38910` | `BDIR`, `BC1`, `BC2`, `D0`–`D7`, `GND`, `VCC`, `OUTA`–`OUTC`, `/RESET`, `IOA0`–`IOA7`, `IOB0`–`IOB7` | `clock` (default `1789772`), `supply` (default `5`), `variant` (`ay`). Three tone channels, a 17-bit noise generator and an envelope generator. The three bus-control lines select one of the datasheet's operations, and the two 8-bit ports read and write through the register file |
| `litz-ay-3-8912` | `ay38910` | `BDIR`, `BC1`, `BC2`, `D0`–`D7`, `GND`, `VCC`, `OUTA`–`OUTC`, `/RESET`, `IOA0`–`IOA7` | the AY-3-8910 without port B; same attributes |
| `litz-ym2149` | `ay38910` | `BDIR`, `BC1`, `BC2`, `D0`–`D7`, `GND`, `VCC`, `OUTA`–`OUTC`, `/RESET`, `SEL`, `IOA0`–`IOA7`, `IOB0`–`IOB7` | `clock` (default `2000000`), `supply` (default `5`), `variant` (`ym`). The Yamaha clone, with its finer envelope DAC and `SEL` halving the clock |
| `litz-sid-6581` | `sid` | `A0`–`A4`, `/CS`, `PHI2`, `R/W`, `D0`–`D7`, `/RESET`, `VCC`, `VDD`, `GND`, `AUDIO OUT`, `EXT IN`, `CAP1A`, `CAP1B`, `CAP2A`, `CAP2B`, `POTX`, `POTY` | `clock` (default `985248`), `model` (`6581`). Three oscillators, their envelopes, the analog filter and the output network. A register transfer is sampled on `PHI2` rising while `/CS` is low, with `R/W` choosing the direction; `AUDIO OUT` is the 6 V biased output and `EXT IN` feeds the filter |
| `litz-sid-8580` | `sid` | same as the 6581 | `clock` (default `985248`), `model` (`8580`). The revised filter and mixer |
| `litz-ym2413` | `ym2413` | `D0`–`D7`, `A0`, `/CS`, `/WE`, `/IC`, `MO`, `RO`, `XIN`, `XOUT`, `VCC`, `GND` | `clock` (default `3579545`), `supply` (default `5`). Nine two-operator FM channels, the instrument ROM and the rhythm mode. `MO` and `RO` are the melody and rhythm converters |
| `litz-pokey` | `pokey` | `D0`–`D7`, `A0`–`A3`, `/CS0`, `CS1`, `R/W`, `PHI2`, `AUD`, `VCC`, `VSS`, `P0`–`P7`, `/K0`–`/K5`, `/KR1`, `/KR2`, `SID`, `SOD`, `BCLK`, `OCLK`, `/IRQ` | `clock` (default `1789790`), `supply` (default `5`). Four divider channels with polynomial noise, the keyboard scanner and the paddle inputs; only the audio side is modelled, and `AUD` is the shared mixer |
| `litz-saa1099` | `saa1099` | `/WR`, `/CS`, `A0`, `/DTACK`, `CLK`, `D0`–`D7`, `OUTL`, `OUTR`, `IREF`, `VDD`, `GND` | `clock` (default `8000000`), `supply` (default `5`). Six tone channels in two banks, two noise generators and two envelope generators. `OUTL` and `OUTR` are current-sink outputs whose full-scale current is set by `IREF` |
| `litz-ymf262` | `ymf262` | `A0`, `A1`, `D0`–`D7`, `CS`, `RD`, `WR`, `IC`, `CLK`, `IRQ`, `DOAB`, `DOCD`, `SY`, `SMPAC`, `SMPBD`, `TEST`, `VDD`, `GND` | `clock` (default `14318180`). Two OPL2 register arrays with eighteen two-operator channels, four-operator linking, eight waveforms, stereo panning and five rhythm voices. The chip has no DAC: four offset-binary words per native sample leave on `DOAB` and `DOCD`, clocked by `SY` at an eighth of the master clock and framed by `SMPAC` and `SMPBD`, so the pair feeds a `litz-yac512` |
| `litz-yac512` | `yac512` | `DIN`, `CLK`, `SMP1`, `SMP2`, `CH1`, `CH2`, `FSEL`, `MP`, `CV`, `AOUT`, `SWIN`, `TST1`, `TST2`, `VDD`, `GND` | `supply` (default `5`). Shifts `DIN` on each `CLK` rising edge, latches channel 2 on `SMP1` falling and channel 1 on `SMP2` falling, and drives both outputs around `MP`. `FSEL` selects offset binary or two's complement; `CV` is the internal half-supply reference |
| `litz-ym2612` | `ym2612` | `D0`–`D7`, `A0`, `A1`, `CS`, `RD`, `WR`, `IC`, `CLK`, `IRQ`, `MOL`, `MOR`, `VCC`, `AVCC`, `GND` | `clock` (default `7670445`), `supply` (default `5`). Six four-operator channels, eight algorithms, a sine LFO, noise and two timers, with the chip's own stereo DAC on `MOL` and `MOR`. The mixer truncates each channel to nine bits, which is where its ladder distortion comes from |
| `litz-ym3438` | `ym3438` | same as the YM2612 | `clock` (default `7670445`), `supply` (default `5`). The CMOS twin with the cleaner DAC |
| `litz-ym2151` | `ym2151` | `D0`–`D7`, `A0`, `CS`, `RD`, `WR`, `IC`, `CLK`, `IRQ`, `SO`, `PHI1`, `SH1`, `SH2`, `CT1`, `CT2`, `VDD`, `GND` | `clock` (default `3579545`). Eight four-operator channels with a sine LFO and noise. Each native sample becomes a right and then a left 16-bit word on `SO`, clocked by `PHI1` at half the master clock and framed by `SH1` and `SH2`, so the port feeds a `litz-ym3012` |
| `litz-ym3012` | `ym3012` | `SD`, `CLOCK`, `SAM1`, `SAM2`, `CH1`, `CH2`, `MP`, `RB`, `ICL`, `BC`, `BUFF`, `COM`, `VDD`, `GND` | `supply` (default `5`). Shifts `SD` on each `CLOCK` rising edge and latches channel 1 on `SAM1` falling and channel 2 on `SAM2` falling. `OUT = MP + VDD/4 × (mantissa/512 + 1/1024) × 2^(exponent-7)`, and exponent 0 holds; `/ICL` low centres both outputs |
| `litz-scc` | `k051649` | `D0`–`D7`, `A0`–`A8`, `CS`, `RD`, `WR`, `CLK`, `RESET`, `AUDIO`, `VDD`, `GND` | `clock` (default `3579545`), `supply` (default `5`). Five wavetable channels behind the MSX memory window: waveforms at `0x00`–`0x7f`, frequencies at `0x80`–`0x89`, volumes at `0x8a`–`0x8e`, key-on at `0x8f` and the test register at `0xe0`. Channels 4 and 5 share one waveform |
| `litz-scc-plus` | `k052539` | same as the SCC | `clock` (default `3579545`), `supply` (default `5`). Every channel has its own waveform, and `A8` high selects the second bank |
| `litz-wonderswan-wsg` | `wonderswan` | `D0`–`D7`, `A0`–`A13`, `IO`, `CS`, `WR`, `RESET`, `CLK`, `OUTL`, `OUTR`, `VDD`, `GND` | `clock` (default `3072000`), `supply` (default `3.3`). Four wavetable channels, a sweep unit, noise, the direct voice path and stereo outputs. `IO` high selects the register file and low the 16 KiB waveform RAM |
| `litz-okim6295` | `okim6295` | `D0`–`D7`, `A0`–`A3`, `CS`, `RD`, `WR`, `RESET`, `CLK`, `SS`, `OUT`, `VDD`, `GND` | `clock` (default `1000000`), `supply` (default `5`), `rom-hex`, `rom`. Four ADPCM voices read an external sample ROM, given inline as hexadecimal or as a file. `SS` high selects the `clock / 132` sample rate; a read with `CS` and `RD` low returns the status byte, and a command latches the sample then starts a voice |
| `litz-lm386` | `lm386` | `GAIN1`, `GAIN8`, `IN-`, `IN+`, `GND`, `OUT`, `VS`, `BYPASS` | `gain` (default `20`, or `200` with the gain pins strapped), `supply` (default `5`). A circuit-level class-AB stage solved per sample: error amplifier, Vbe-spread bias, complementary output pair and feedback, with an AC-coupled output. Quiescent current, gain error, clipping, THD and supply rejection versus frequency come from the solve |
| `litz-tda2822m` | `tda2822m` | `OUT1`, `VCC`, `OUT2`, `GND`, `IN1+`, `IN1-`, `IN2+`, `IN2-` | `gain` (default `90`), `supply` (default `9`); two independent circuit-level class-AB channels with AC-coupled outputs |
| `litz-lm4871` | `lm4871` | `SHUTDOWN`, `BYPASS`, `IN+`, `IN-`, `VO1`, `VO2`, `VDD`, `GND` | `gain` (default `10`), `supply` (default `5`); a bridge of two circuit-level class-AB stages, enabled high |
| `litz-pam8403` | `pam8403` | `OUTL+`, `OUTL-`, `OUTR+`, `OUTR-`, `VDD`, `GND`, `INL`, `INR`, `SHDN` | `gain` (default `16`), `supply` (default `5`); two averaged class-D bridge channels, filtering above 22 kHz |
| `litz-pam8302` | `pam8302` | `VIN`, `GND`, `SD`, `IN+`, `IN-`, `OUT+`, `OUT-` | `gain` (default `16`), `supply` (default `5`); one averaged class-D bridge channel |
| `litz-max98357a` | `max98357a` | `BCLK`, `LRC`, `DIN`, `VIN`, `GND`, `OUT+`, `OUT-`, `SD_MODE` | `gain` (default `3`), `supply` (default `5`). Decodes 16-bit I2S on BCLK/LRC, averages the two channels, and drives an averaged class-D bridge; full-code samples reach the rails |
| `litz-tpa2016` | `tpa2016` | `VIN`, `GND`, `SDA`, `SCL`, `SHDN`, `IN+`, `IN-`, `OUT+`, `OUT-` | `gain` (linear, default `2`), `supply` (default `5`). I2C target at `0x58`: register 5's 6-bit fixed gain in 1 dB steps drives the audio stage, register 1's speaker-enable bits mute it, and every register reads back. `gain` seeds register 5. The class-D output is averaged, not switched |
| `litz-lm1875` | `lm1875` | `IN+`, `IN-`, `V+`, `V-`, `OUT` | `gain` (default `20`), `supply` (positive rail, default `25`; the negative rail is its mirror). A circuit-level class-AB power stage on split rails with a directly coupled output |
| `litz-mcp6001` | `mcp6001` | `VIN+`, `VIN-`, `VOUT`, `VDD`, `VSS` | `gain` (default `316000`), `rail_low`, `rail_high`, `supply` (default `5`). One rail-to-rail channel |
| `litz-mcp6002` | `mcp6002` | `VINA+`, `VINA-`, `VOUTA`, `VINB+`, `VINB-`, `VOUTB`, `VDD`, `VSS` | two independent rail-to-rail channels; same attributes as the MCP6001 |
| `litz-mcp6004` | `mcp6004` | `VINA+`/`VINA-`/`VOUTA` through `VIND+`/`VIND-`/`VOUTD`, `VDD`, `VSS` | four independent rail-to-rail channels; same attributes as the MCP6001 |
| `litz-i2s-dac` | `i2s-dac` | `VCC`, `GND`, `BCLK`, `LRC`, `DIN`, `LOUT`, `ROUT` | none; decodes 16-bit I2S and puts each channel on its line output around 1.65 V |
| `litz-a4988` | `a4988` | `STEP`, `DIR`, `ENABLE`, `RESET`, `SLEEP`, `MS1`–`MS3`, `1A`, `1B`, `2A`, `2B` | none; `ENABLE`/`RESET`/`SLEEP` active low, microstep from the `MS` pins |
| `litz-ks2e-m-dc5` | `dpdt-relay` | `COIL1`, `COIL2`, `P1`/`NC1`/`NO1`, `P2`/`NC2`/`NO2` | none; one coil moves both poles |
| `litz-pcf8591` | `pcf8591` | `[buses.i2c0] address = 0x48`; `AIN0`–`AIN3`, `AOUT` | `ain0`–`ain3` (volts), `vref`; control register, auto-increment |
| `litz-ads1115` | `ads111x` | `[buses.i2c0] address = 0x48` | `a0`–`a3` (volts); 16-bit conversion register |
| `litz-ads1015` | `ads111x` | `[buses.i2c0] address = 0x48` | `a0`–`a3`; 12-bit result left-aligned in the same register |
| `litz-ds18b20` | `ds18b20` | `DQ` (1-Wire) | `temperature` (°C), `deviceID`; reset/presence, ROM and scratchpad commands |
| `litz-sht31` | `sht31` | `[buses.i2c0] address = 0x44` | `temperature`, `humidity`; CRC-checked six-byte result |
| `litz-bh1750` | `bh1750` | `[buses.i2c0] address = 0x23` | `lux`; continuous and one-shot modes |
| `litz-tcs34725` | `tcs34725` | `[buses.i2c0] address = 0x29` | `clear`, `red`, `green`, `blue`; ID 0x44 |
| `litz-vl53l0x` | `vl53l0x` | `[buses.i2c0] address = 0x29` | `distance` (mm); model ID 0xEE |
| `litz-pca9685` | `pca9685` | `[buses.i2c0] address = 0x40`; `OE`, `PWM0`–`PWM15` | `frequency`; 12-bit ON/OFF counters per channel |
| `litz-uln2003` | `uln2003` | `IN1`–`IN7`, `OUT1`–`OUT7` | none; a high input pulls its open-collector output low |
| `litz-mcp4725` | `mcp4725` | `[buses.i2c0] address = 0x60`; `VOUT` | `value` (0–4095); normal and fast write both decode |
| `litz-ina219` | `ina219` | `[buses.i2c0] address = 0x40`; `VIN+`, `VIN-` | `busVoltage`, `shuntMillivolts`, `currentMilliamps` |
| `litz-bme280` | `bme280` | `[buses.i2c0] address = 0x76` | `temperature`, `humidity`, `pressure`; raw data registers, ID 0x60 |
| `litz-apds9960` | `apds9960` | `[buses.i2c0] address = 0x39` | `clear`, `red`, `green`, `blue`, `proximity`; ID 0xAB |
| `litz-74hc4067` | `cd4067` | `S0`–`S3`, `E`, `COM`, `I0`–`I15` | none; the selected channel and `COM` are one conductor |
| `litz-tsl2561` | `tsl2561` | `[buses.i2c0] address = 0x39` | `lux`; ID 0x50, two 16-bit channels |
| `litz-veml7700` | `veml7700` | `[buses.i2c0] address = 0x10` | `lux`; 16-bit little-endian ALS and white registers |
| `litz-mlx90614` | `mlx90614` | `[buses.i2c0] address = 0x5a` | `object`, `ambient` (°C); SMBus word reads |
| `litz-fuse` | `fuse` | `1`, `2` | `rating`; conductive until a host control blows it |
| `litz-trimmer-potentiometer` | `potentiometer` | `1`, `2` (wiper), `3` | `value` (percent of travel), `resistance` (end-to-end track, default `10k`) |
| `litz-audio-potentiometer` | `potentiometer` | `1`, `2` (wiper), `3` | `value` (percent of travel, default `100`), `resistance` (end-to-end track, default `10k`) |
| `litz-dip-switch-4` | `dip-switch` | `1a`/`1b` through `4a`/`4b` | none; the control mask sets the four positions |
| `litz-logic-level-converter` | `level-shifter` | `LV`, `HV`, `LV1`–`LV4`, `HV1`–`HV4` | none; a level on one side appears weakly on the other |

Two limits of the shared bus layer show through in this group. The PCD8544 model reads its command/data framing from a leading 0x00/0x40 byte on the SPI stream, as the ILI9341 model does, because [`SpiDevice`] sees bytes rather than a DC line. The PCA9685's PWM pins are declared for wiring, but the register model exposes its duty through its typed read-back rather than driving those nets; the same split applies to any device whose behaviour lives on a bus. The BME280 exposes the raw pressure, temperature and humidity words but leaves the factory calibration registers at zero.

### 2.3 Radio, network and Bluetooth parts

These parts own an air interface rather than a pin-level behaviour. A radio part decodes the SPI edges a driver produces and hands frames to the board's packet medium (`litz-radio`), which schedules each frame at the tick it was armed plus its own airtime and destroys two frames whose airtimes overlap on one network and channel. Two radios hear each other when their network and channel agree, whether they are on one board or on two boards a runner put on the same medium. There is no wall clock and no randomness, so the same calls deliver the same frames in the same order.

| Part id | `engine` | Pins | Attributes |
|---|---|---|---|
| `litz-wifi-router` | `router` | `3V3`, `GND` | `ssid` (default `litz`), `psk`, `channel` (1–14, default 6), `http` (the body on port 80, default `hello from litz\\n`), `echo` (TCP echo port, default 7), `udp_echo`, `https` (body on 443, empty for none), `ws` and `wss` (WebSocket and WebSocket-over-TLS echo ports), `mqtt` (MQTT broker port, default 1883, 0 for none), `nearby` (networks a scan reports, `ssid=NAME[,rssi=-70]`) |
| `litz-ble-beacon` | `ble-beacon` | `3V3`, `GND` | `name` (1–26 bytes), `address` (`aa:bb:cc:dd:ee:ff`, empty derives a stable random-static address from the advertising data), `rssi` (default −60), `services` (four-digit UUIDs), `adv` and `rsp` (hex; `adv` replaces the data `name` and `services` build, so it and `name` are exclusive), `gatt` (services and characteristics a central discovers: `180f.2a19=64, 180f.2a1a+w`, where flags after `+` are `r`, `w` and `n`) |
| `litz-nrf24l01` | `nrf24l01` | `SCK`, `MOSI`, `MISO`, `CSN`, `CE`, `IRQ` | `network`, `channel` (0–125, default 76), `rate` (`1M`/`2M`), `address` (five bytes as hex), `payload_size` (1–32, default 32) |
| `litz-sx1276` | `sx1276` | `SCK`, `MOSI`, `MISO`, `NSS`, `RESET`, `DIO0`, `DIO1` | `network`, `frequency` (MHz, default 868), `sf` (spreading factor, default 7), `bandwidth` (kHz, default 125), `power` |
| `litz-at86rf233` | `at86rf233` | `SCK`, `MOSI`, `MISO`, `SELN`, `RSTN`, `IRQ`, `SLPTR` | `network`, `channel` (11–26, default 15), `pan` (default `0xabcd`), `address` (short, default `0x0001`), `extended_address` (16 hex digits), `power` |

The Wi-Fi router has no behaviour of its own: its attributes become the network the chip's radio puts on the air, read through `Board::network`, and `[sim.wifi]` or `--wifi` replaces that network for a project or a run. Everything past the gateway (DNS, TCP, UDP, TLS, WebSocket and the MQTT broker) is `litz-net`, so the same circuit serves an ESP32, a C6 or a wasm MCU. The MQTT broker speaks 3.1.1 and 5.0: CONNECT with clean and persistent sessions, SUBSCRIBE with shared subscriptions (`$share/<group>/<filter>`), PUBLISH at QoS 0, 1 and 2, retained messages, will messages delivered on an abnormal disconnect, PINGREQ, DISCONNECT and the MQTT 5 property block. A persistent session queues QoS > 0 messages while its client is away and replays them on reconnect.

`--pcap FILE` writes every exchange the router answered as a nanosecond-resolution pcap: synthetic Ethernet II frames carrying IPv4, TCP, UDP and DNS, timestamped from simulated time. The capture is a property of the network, not of the backend, so a run on an ESP32, a C6 or a wasm MCU produces the same bytes for the same firmware, and two runs of the same firmware produce byte-identical files. TLS records appear as ciphertext, exactly as they cross the wire.

The TLS endpoint is TLS 1.3 with the simulated CA in `crates/litz-net/certs/` (`api.litz.dev`, valid 2000–2100). Its handshake randomness comes from a ChaCha20 generator seeded at compile time and its X25519 key exchange from the same stream, so two runs of the same firmware produce the same records and a pcap of an HTTPS connection is reproducible; the same bytes appear whether the run is native or in a wasm host. A firmware trusts the server by loading `ca.pem`; a client that does not is rejected. `Service::https`/`Service::wss` wrap the HTTP and WebSocket services, and `[[sim.wifi.service]]` reaches them with `tls = true`. `websocket = true` makes a WebSocket echo server, which answers the RFC 6455 upgrade and echoes text and binary frames without a mask. The wasm (`wasm32`) build carries the same endpoint: the provider is pure Rust, the suite is pinned to `TLS13_CHACHA20_POLY1305_SHA256`, and the TLS stack needs no JavaScript imports, so an HTTPS service behaves the same in a wasm host and on the command line.

The Bluetooth beacon works the same way through `Board::bluetooth`; a scanning guest reaches it through the chip's HCI controller, which is started by patching the guest's own controller task, so a project with a beacon also needs `[sim] elf` (§4). Without one the runner refuses the run instead of putting nothing on the air. A beacon with a `gatt` table accepts a connection from a custom chip: discovery reports the UUIDs, reads return the current values, writes update them and are queued for the owner, and a notifiable characteristic reaches every subscribed central. A pure beacon has no table and refuses the connection, as a real one would. A connection is not instantaneous: the first event follows the connect request by 7.5 ms and each ATT exchange rides one 30 ms connection event, so the host's clock advances by the interval for every discovery, read, write, subscribe and notification poll. A native ESP32 refreshes its HCI scan list from the board whenever a runtime advertiser starts or stops, and the list carries each beacon's GATT table, so a guest acting as a central can connect to a scanned address and discover, read and write that table. The C3's full link controller (`enable_full_ble`, driven by `ble_command`) models connection events, channel hopping and the 30 ms interval for GATT transactions. The scan-list change lives in `vendor/esp-soc` (see `PATCH.md`) because upstream at `d043ff1` fixes the table to one built-in battery service.

The nRF24L01 and SX1276 models answer the register sequences a real driver sends: mode 0 SPI, a chip select around each transaction, and the subset of registers that changes behaviour. The AT86RF233 speaks its register map and frame buffer and decodes IEEE 802.15.4 MAC data frames (FCF, PAN and address filtering, FCS, broadcast); a bad FCS is dropped, a broadcast on another PAN is filtered, and a frame is only readable after its airtime has elapsed. Security, information elements and the hardware acknowledgement path are not modelled.

## 3. Board: `board.toml`

A board is a composition: one MCU, the parts soldered to it, and the header pins the outside world sees. It resolves to the same `PartManifest` a leaf does, so a diagram treats `board-*` exactly like `litz-*`.

```toml
[board]
id = "board-esp32-c3-devkitm-1"
name = "ESP32-C3-DevKitM-1"
version = "1.0.0"
chip = "esp32c3"
flash_size = "4MB"
psram = false
schematic = "board-esp32-c3-devkitm-1.onboard.json"

[[pins]]
name = "GND"
fixed = "gnd"
repeat = 2

[[pins]]
name = "GPIO8"
gpio = 8
functions = ["strap"]

[[pins]]
name = "TX"
gpio = 21
functions = ["uart"]
```

`[board]`: `id` (immutable), `name`, `version`, `flash_size`, `psram`, `psram_size` (size text such as `16MB`; absent means the adapter's default), `model`, `schematic` (file name next to the manifest), and exactly one of `chip` (a backend chip id such as `esp32c3`) or `[board.simulator]` (§3.1).

Header pin fields: exactly one of `gpio` or `fixed`; plus `repeat` (default 1), `label`, `functions` (free-form capability tags such as `adc`, `pwm`, `i2c`, `uart`, `spi`).

`fixed` is one of `gnd`, `3v3`, `5v`, `vin`.

`model` names the board's own wiring as the chip crate models it, for boards whose parts the backend carries rather than the diagram: `waveshare-p4-lcd35` for the Waveshare ESP32-P4-WIFI6-Touch-LCD-3.5 (an ST7796 panel on SPI, an FT5x06 touch controller and an ES8311 codec) and `mosaico` for the ESP-Mosaico (a CO5300 AMOLED, a CST9220 touch controller, the ES8311, an IMU, two magnetometers and a fuel gauge). The model supplies the devices and their pins beside the manifest's header and the diagram's wires; a name the chip crate does not carry is reported at the end of a run instead of silently leaving the board's parts out. These boards use `chip = "esp32p4rev3"` and `chip = "esp32s31"` respectively. A manifest that names no model behaves exactly as before.

### 3.1 A board whose MCU is a wasm module

`chip` names a backend compiled into the runner. A board can instead name a WebAssembly component that speaks the `litz:mcu` contract (see §10):

```toml
[board]
id = "board-litz-rv32"
name = "Litz RV32 reference"
version = "1.0.0"
schematic = "board-litz-rv32.onboard.json"

[board.simulator]
kind = "wasm"                # the only kind today
module = "litz-rv32.wasm"    # relative to this manifest, no ".."
abi = "litz-mcu-1"           # optional; this is the default
```

A chip that needs buses or the radio is built against `litz:mcu@0.2.0` and names `abi = "litz-mcu-2"` (§10). `litz board check <dir>` parses the manifest, resolves the schematic and module beside it, and instantiates the component under the ABI the manifest names, so a bundle is tested before a project depends on it. Under the native runner `litz-mcu-wasm` hosts the component with wasmtime; in the wasm build the JavaScript host instantiates it and reaches it through `litz_host` (§12). Both ABI versions are fully bridged there: a 0.2 call crosses `litz_guest_call`, which answers it from `litz_mcu_wasm::HostState` over the same board code the native host uses.

`chip` and `[board.simulator]` are mutually exclusive, and one of them is required; a board with both or neither is rejected with `board-simulator`. `module` is resolved next to the manifest, never against the current directory, and a path that is absolute or contains `..` is refused when the catalog loads. Builtin boards carry the module inside the binary, so a stock install needs no files.

A board installed by a user is a directory, `boards/<id>/board.toml` with its module and schematic beside it; the runner and `litz catalog` both read that one level. `litz catalog new board` creates exactly this layout, plus the simulator's source.

### 3.2 Expansion rules

A board instance is flattened before the netlist is built, with names that cannot collide:

| Outside | Inside |
|---|---|
| `esp:GPIO8` | chip GPIO 8 of board `esp` (`Endpoint::Chip(8)` for board 0) |
| `esp:TX` (gpio 21) | chip GPIO 21 of board `esp` |
| `esp:GND.1` | `$gnd` |
| `esp/led_pwr:A` | child part `esp/led_pwr`, pin `A` |

The onboard schematic uses one reserved type, `$chip`, for the MCU. It exposes exactly `GPIO<n>` for every header pin with `gpio = n`; its `$v33`/`$v5`/`$vin` wires name that board's own supply and `$gnd` is the shared ground. Expansion consumes the `$chip` part: it never becomes a leaf part, and a header pin is represented by the chip endpoint it names (with a board index once a second board is present), not by a materialised `esp/chip` part. Child part ids are prefixed with `<instance>/`, so an onboard `led_pwr` is reachable but never collides with a top-level `led_pwr`.

Expansion is depth-first and deterministic. A board inside another board's schematic is an error: a nested board's chip pins would have no second board index to name them, and its firmware no second entry to hide behind.

## 4. Run configuration: `litz.toml`

```toml
[project]
diagram = "diagram.json"

[sim]
firmware = "build/hello.bin"
bootloader = "build/bootloader.bin"
partition_table = "build/partition_table.bin"
seed = 0
runtime = "native"          # or "micropython" with an optional script
# script = "main.py"

[[test]]
name = "boot"
timeout = "10s"
expect = "Hello world!"
fail = "Guru Meditation"
expect_state = "led1:on"

[[test.input]]
at = "2s"
board = "b"                 # only needed when the diagram has several boards
serial = "status\n"

[[probe]]
name = "pwm"
point = "esp:GPIO8"         # <board>:<pin> or <part>:<pin>, e.g. led1:A

[[probe]]
name = "tx"
point = "esp:GPIO8"         # a line the firmware drives itself, e.g. a bit-banged UART

[[decode]]
kind = "uart"               # uart, i2c or spi
rx = "tx"                   # a channel already named by a [[probe]]
baud = 115200               # optional; inferred from the shortest run when absent
```

`[sim]`: `firmware`, optional `bootloader` and `partition_table` (ESP-IDF layout: the bootloader sits at the chip's offset, 0x1000 on the classic ESP32, 0 on the C3, C6 and S3, and 0x2000 on the P4 and S31; the partition table is at 0x8000 and the app at 0x10000. With neither, the app is written at 0x10000 and started directly, which is what a bare image needs), optional `flash_size`, `mac`, `rom`, `elf`, `runtime`, `script`, `scripts` and `analog`. `elf` names the firmware's symbol table: the image runs without it, but a Bluetooth scan needs it, and it is what names addresses in logs, disassembly and the debugger. `scripts` stages extra Python modules beside the entry script and is read only with a Python runtime. `analog = true` solves the circuit's analog network alongside the digital run; the `--analog` flag turns it on for one invocation without editing the file. `wifi = "ssid=NAME,psk=PASS"` attaches a simulated access point to an ESP32-family radio; `--wifi` overrides it for one run. `wifi_sta = "ssid=NAME[,psk=PASS][,mac=..]"` instead puts a virtual station on the air for a guest in AP mode; it is refused beside `wifi`, because AP+STA is not modelled. The radio only exists on imported esp32sim chips, so an `atmega328p` board refuses the option rather than ignoring it. `seed` is reserved: it is parsed and does nothing yet. The mask ROM is Espressif's, Apache-2.0, and is not vendored: `rom` names it, or `LITZ_ROM_DIR` names the directory holding the chip's ROM, for example `esp32c3_rev3_rom.elf`. Durations are strings with an optional SI suffix (`ms`, `us`, `s`, `m`); a bare number is seconds, and fractional values are accepted.

With several boards, `litz.lock` has no single `[firmware]` table to describe the run, so the images are folded into the one firmware hash in board order: each board's id, then the length and bytes of its application image and its mask ROM. Every byte that booted is in that hash, so the run is still repeatable; `rom_sha256`, `bootloader_sha256` and `partition_table_sha256` are left out because the folded hash already covers them.

`firmware` is either an application image or a merged image, decided by its bytes rather than its file name. A merged image has the ESP image magic `0xE9` at byte 0 and the partition-table magic `0xAA50` at 0x8000, or at 0x7000 for a classic ESP32 factory image (whose flash base is 0x1000); a file longer than 0x10000 with an image header at 0x10000 is also merged. A merged image is written in one piece at the chip's bootloader offset and the mask ROM starts it, so it needs `rom`/`LITZ_ROM_DIR`; it already contains the partition table and application, and setting `bootloader` or `partition_table` alongside it is an error. An application image is written at 0x10000 and started directly, unless `bootloader` and `partition_table` name the pieces that should boot it.

A board whose MCU is an RP2040 or RP2350 takes a flat dump of QSPI flash starting at the XIP window, `0x1000_0000`: the file is written to flash offset 0 with no header, and the run follows the chip's own boot. The first 256 bytes are stage 2, which the ROM copies to SRAM at `0x2000_0000` and calls with `LR` pointing back at the ROM and the stack at the top of SRAM (`0x2004_0000` on the RP2040, `0x2008_2000` on the RP2350); the application's vector table must be the 256 bytes after it, at `0x1000_0100`, so stage 2 returning is what starts the program. A `boot2` image from the Pico SDK is such a file already, and `cargo run -p litz-fixture -- stage2 <out>` writes the 256-byte stage 2 the fixtures use. The RP2350's sockets can instead hold Hazard3 (RV32IMAC) harts under `OTP.ARCHSEL`; the layout is unchanged, with the handoff return address in `ra` rather than `LR` and the vector table's second word holding an entry without a Thumb bit, which `litz_fixture::pico2_blink_riscv` writes. The backend reads that entry word to pick the pair, so a diagram or a `litz run` needs no architecture setting: an odd entry starts the Cortex-M33 and an even, non-zero entry starts the Hazard3 harts. MicroPython publishes the Pico build as a UF2 rather than a flat image; `tools/fetch-micropython.sh` verifies it and converts it.

`runtime` is `"native"` (the default), `"micropython"` or `"circuitpython"`. With a Python runtime and a `script`, the runner waits for the REPL prompt (`>>> `) on the console (bounded by the test's `timeout`; `run` and a scenario use a ten-second simulated default, never a wall clock), then sends the runtime's interrupt (Ctrl-C for CircuitPython, which may still be running `code.py`), the raw-paste sequence Ctrl-A (0x01), the script bytes and Ctrl-D (0x04). MicroPython runs `main.py`; CircuitPython runs `code.py` and accepts `main.py` as the fallback entry. The script then runs immediately from the REPL; no filesystem image is needed. A paste is capped at 64 KiB, and a prompt that never appears is reported as an error rather than a failed assertion. With no `script`, the firmware simply runs, and `expect`, `fail` and scenario steps read the same console either way. `script` is a project-relative path and is only valid with a Python runtime.

CircuitPython differs from MicroPython in three ways the runner has to respect. Its build ships with Bluetooth and brings the controller up before `code.py` runs, so a `circuitpython` board gets a Bluetooth controller whether or not the project asks for beacons, because the registers alone are not enough and a controller-less chip stops in the ROM's init. It runs `code.py` on its own and then idles at "Press any key to enter the REPL", so a key has to arrive before the friendly prompt does; the runner sends Ctrl-C every 200 ms of simulated time while the console has said anything and the prompt has not appeared. And its console is the chip's USB serial/JTAG block, which the ESP32-C3 has: `examples/circuitpython` boots the official C3 build through the mask ROM and reaches the REPL. An ESP32-S3 build prints nothing here, because its console is the USB OTG controller, which the model does not provide.

A diagram with more than one development board gives each a `[[board]]` entry, and each chip boots its own image:

```toml
[sim]
flash_size = "4MB"

[[board]]
id = "a"                       # the board instance's id in diagram.json
firmware = "firmware/a.bin"

[[board]]
id = "b"
firmware = "firmware/b.bin"
bootloader = "firmware/b-bootloader.bin"   # optional, per board
partition_table = "firmware/b-ptable.bin"
rom = "build/roms/esp32c3_rev3_rom.elf"
elf = "firmware/b.elf"
runtime = "micropython"
script = "b.py"
flash_size = "4MB"
mac = "24:0a:c4:12:34:56"
```

`[[board]]` fields: `id` (required, the instance id), `firmware` (required in normal use), and the same optional inputs as `[sim]`: `bootloader`, `partition_table`, `rom`, `elf`, `runtime`, `script`, `scripts`, `flash_size`, `mac`. A field a board leaves out falls back to `[sim]`. A board whose `[board.simulator]` carries its own program may omit `firmware`. Every development board in the diagram must be named exactly once and no other id may be listed; the runner refuses a missing or duplicate entry rather than guessing which firmware goes where. `[sim] firmware` and `[[board]]` are exclusive. With no `[[board]]`, the project has one board and `[sim]` describes it, exactly as before.

The consoles of all boards are merged in board order at each scheduling batch, and an `expect` or `fail` entry matches the merged text. A leading `<board>@` narrows one entry to that board's console (`expect = ["a@litz: holding GPIO8 low", "b@litz: press the button"]`) and is read as a board only when it names one, so any other text (an `@` included) stays a plain match. Part-state assertions read the one shared board. `[[test.input]]` takes a `board` field: required when the diagram has more than one development board, omitted for a single-board project. Time advanced in the run loop is the frontier every running board has reached, so a board that halted does not hold the others back. `--gdb [<board>@]<port>` serves one board; without a board it picks the first one whose backend has a debug target, because a session owns its chip's clock until the client disconnects.

`[[test]]`: `name`, `timeout`, `expect`, `fail`, `expect_state`, `state_at`, `state_stays`, and repeatable `[[test.input]]` steps with `at`, `board`, and `serial` or `pin`/`level`.

`[[test.input]]` schedules host input at `at` (simulated time) on the board `board` names (the only board unless the diagram has more than one). `serial` feeds a line into that board's UART0. `pin` with `level` names either a GPIO number (the level is asserted onto the chip pin) or a part id, in which case the part is pressed: `level = 0` holds a button down and `1` releases it, and any circuit behind the switch reacts as it would to a person.

`[[decode]]` is repeatable, one entry per protocol stream: `kind` (`uart`, `i2c` or `spi`), optional `name` (the report label, default `<kind> <first channel>`), the channels that protocol reads (`rx` for UART, `sda` and `scl` for I2C, `sck`, `mosi` and `cs` with an optional `miso` for SPI), and optional `baud` (UART) or `mode` (SPI, 0–3). Every channel is a probe name, not a point: each one must already be named by a `[[probe]]` (or `--probe`) channel, because a decoder reads the probe record and nothing else, and a name that is not a probe channel is refused before the firmware boots.

`expect_state` asserts on the circuit rather than on text: `"<part>:<state>"`, one string or a list, where the state is `on`/`off` for an LED and `pressed`/`released` (`down`/`up` for short) for a button. Each entry has to be true at some point before the test ends, the same "at some point" semantics as `expect`, so a blinking LED is asserted with `led1:on` alone. `state_at = "1s"` changes that to a sample at one simulated instant: a state that was true earlier and false at 1 s does not pass. `state_stays = "300ms"` extends a match into an interval, starting at `state_at` when both are given and at the first match otherwise; one false observation breaks it. A part name that is not in the board is an error before the firmware even boots; an onboard part is addressed with its instance prefix (`esp/led_pwr`).

A test passes when every `expect` string appeared, no `fail` string appeared, and the simulation did not stop on a trap before `timeout` of simulated time.

The commands and their fixed exit codes:

| Command | Does | Exit |
|---|---|---|
| `litz run [dir]` | boots the firmware, streams serial to stdout | 0 when every board halts, 42 at the time limit, 1 on a fault |
| `litz test [dir]` | runs the `[[test]]` entries | 0 all passed, 1 any failed |
| `litz check [dir]` | validates the diagram without booting firmware | 0 valid, 1 errors |
| `litz serve [dir]` | serves the directory as static files over HTTP on loopback | 0 when stopped |

`litz serve` defaults to `.` and port 8000, serves `index.html` for a bare path, and refuses a request that escapes the directory. It is a plain static file server: it has no simulator behind it.

`litz lint` is an alias for `check`. `--strict` (also spelled `--warnings-as-errors`) promotes validation warnings to errors; `--coverage` asks the backend for an instruction-coverage report and prints it after the run without changing the exit code; `--interactive[=BOARD]` forwards lines typed on stdin to that board's console, the first board when none is named. `--screenshot [<board>@]<file>` writes the board's display or panel memory as a PNG at the end of a `run` and when a test fails; without a board the first board that has a framebuffer is captured, and a board with none says so on stderr while the run's exit code stays what it was. A board name that is not in the diagram is refused before the firmware boots. `--probe POINT` watches a point for one run and may be repeated; `--scope FILE` writes every probe's record as a CSV when the run ends. `--decode SPEC` adds a protocol decoder for one run and may be repeated; a spec is `uart:rx=tx[,baud=N]`, `i2c:sda=a,scl=b` or `spi:sck=c,mosi=d,cs=e[,miso=f][,mode=N]`, each optionally with `name=`, and channel names cannot contain `,` or `=` because those are the separators. Decoding reads the probe record and never changes the run. `--pcap FILE`, `--pcap-air FILE` and `--pcap-eth FILE` write the network, air and Ethernet captures described in §15. `--heap` samples the firmware's own allocator at chunk boundaries using `esp_get_free_heap_size`, `heap_caps_get_free_size` or `xPortGetFreeHeapSize`; `--heap-interval MS`, `--heap-min-free BYTES` and `--heap-csv FILE` tune that sampling, and a firmware without one of those symbols fails the run with that explanation. `--gdb [<board>@]<port>` serves the GDB remote protocol on 127.0.0.1 once the chip is booted and returns when the client disconnects, after which the run continues; the RISC-V ESP adapters have a target, while the Xtensa, AVR, RP2040 and RP2350 ones refuse rather than advertising a layout they do not have. With several boards the board name picks the chip; without one the first board that has a target is served, and naming a board without one is an error that says so.

Electrical faults are reported as `litz: electrical fault on net N: <detail>` after the serial output, and they fail the run whether or not a test was asserted.

For a CI consumer there are two machine-readable forms, both derived from the same result the exit code comes from: `--json` prints one record (`status`, `reason`, `exit_code`, `sim_time_ms`, and one entry per test with its transcript) instead of the human output, and `--junit FILE` writes a JUnit XML report with each test as a `testcase` and the serial log as `system-out`.

### 4.1 Probes and the scope

A probe names one point in the circuit and records what happens there. The point is `<board>:<pin>`, where `<pin>` is any header pin (a GPIO such as `esp:GPIO8` or `b:4`, or a supply pin such as `esp:3V3`, `esp:VSYS` or `esp:GND`), or `<part>:<pin>` with a part id and a catalog pin name (`led1:A`, `esp/led_pwr:A`). A pin nothing is wired to is still a point and reads high impedance; a part that is not in the diagram and a pin the part does not have are refused before the firmware boots. `[[probe]]` in `litz.toml` names the channel with `name` (default: the point text), and `--probe` adds one for a single run.

A channel is a step waveform, not a fixed-rate sampling grid: the digital part is every net transition since recording started, and the analog part is the solved voltage at every settle. A value therefore holds between changes and no sample falls between two states the circuit was never in. Volts only appear when analog co-simulation is on (`--analog`); the level channel is recorded either way.

The report prints one line per probe after the run: frequency, duty, edge count, pulse range and the voltage range when there is one (`litz: pwm: 1.000 kHz, duty 50.0%, 20 edges, pulse 500us..750us, 0.000..3.300 V`). Frequency comes from the rising edges, a pulse is a complete high or low run between two transitions, and a release to high impedance is not an edge. `--scope FILE` writes the same record as a CSV: `time_ns` then one column per channel (plus `<name>_volts` when that channel has analog samples), one row per time any channel changes, values held between changes, levels written `1`, `0` or `z`.

**Protocol decoding.** A decoder reads the same record a probe already holds. `[[decode]]` in `litz.toml`, or `--decode` for one run, names a protocol and the channels it reads: UART takes `rx` and an optional `baud`, I2C takes `sda` and `scl`, SPI takes `sck`, `mosi` and `cs` plus an optional `miso` and a `mode` from 0 to 3. Every channel is a probe name, so each line a decoder reads needs a `[[probe]]` (or `--probe`) already watching it; a name that is not a probe channel is refused before the firmware boots. Decoding is a reading of the record, not an instrument connected to the circuit: it adds no load and does not change the simulation.

A byte-level peripheral is observable too. When an ESP32 or AVR adapter moves a UART byte, an I2C transaction or an SPI frame through the board's bus layer, the runtime reconstructs the edges a probe on the wired pins would have seen (`crates/litz-board/src/waveform.rs`) and merges them into the record in time order. The transaction is still the byte transfer that reached the device; the waveform is an observation and drives nothing. The reconstruction uses the rates the observation record declares (115 200 baud for UART, 100 kHz for I2C, 1 MHz SPI mode 0 for SPI, `litz_board::runtime::OBSERVED_*`), because the byte layer does not carry a peripheral's configured divisor. That is the right shape for decoding and measurement; a firmware that bit-bangs a pin is recorded from its real edges instead. Idiomatic I2C, SPI and UART firmware on the built-in backends therefore decodes from a probe on SDA/SCL, SCK/MOSI or TX, and the bus device still answers exactly once.

UART is 8N1, LSB first, with the line idle high; when `baud` is absent it is inferred from the shortest run between changes. I2C is 7-bit, with START and STOP framed by ACK/NACK, MSB first. SPI is MSB first with chip select active low, and `mode` 0–3 samples on the rising edge for 0 and 3 and on the falling edge for 1 and 2.

After the run each decoder prints one line per frame:

```text
litz: uart tx: "hello"
litz: uart tx: 0x00 (stop bit was low)
litz: i2c bus: start 0x3c write, 0x00 ack, 0xaf nack, stop
litz: spi flash: 0x9f 0x00 0x00 -> 0x12 0x34 0x56
```

A decoder only sees the channels the project probes, and its output is a report rather than an assertion: a decoded frame never changes the exit code. A decoder that finds nothing prints one `<label>: no frames` line, so silence always means the decoder was not configured.

## 5. Lock file: `litz.lock`

Written by the runner, committed by the project. It records the exact catalog entries and firmware hashes a result was produced with, so a green CI run can be reproduced after the catalog moves. A merged image is hashed as `[firmware]` like any other: the lock records bytes, and whether the runner writes them at the bootloader or application offset does not change them.

```toml
version = 1

[[entry]]
type = "litz-led"
version = "1.0.0"
sha256 = "…"

[[entry]]
type = "board-esp32-c3-devkitm-1"
version = "1.0.0"
sha256 = "…"

[firmware]
sha256 = "…"
# Present only when those images were part of the run.
# rom_sha256 = "…"
# bootloader_sha256 = "…"
# partition_table_sha256 = "…"
```

`[[entry]]` hashes the manifest text of each catalog entry the diagram actually expands, sorted by id. `[firmware]` hashes the application image; the three optional hashes are written when a mask ROM, bootloader or partition table was also loaded. With several boards the images are folded into the one `[firmware]` hash in board order, each board's id followed by the length and bytes of its application image and mask ROM, and the three separate hashes are omitted.

The runner refuses to start when the lock and the catalog disagree unless `--update-lock` is passed. A missing lock is written rather than treated as a mismatch.

## 6. Electrical rules

Nets are the transitive closure of connections. There are no junction objects.

Every pin has a `kind`, and validation rejects a wire between incompatible kinds:

| Kind | Connects to |
|---|---|
| `nc` | nothing |
| `power` | anything but `ground` |
| `ground` | anything but `power` |
| anything else | anything |

A GPIO wired to ground is therefore legal in the file and a question for the electrical layer: while the pin is an input nothing is wrong, and the moment it drives high the run stops with a fault. That is the behaviour a breadboard has.

Two different fixed rails on one wire are a `rail-short`, and that one is rejected before anything runs.

Drive resolution on a net, in order:

| Situation | Result |
|---|---|
| one or more strong drivers agree | that level |
| strong drivers disagree | electrical fault, the run stops |
| no strong driver, weak drivers agree | that level |
| no strong driver, weak drivers disagree | floating |
| nothing drives | floating; a receiving pin's pull applies |

Weak drivers pulling opposite ways describe a resistor divider: legal hardware holding a level between the rails. Two states cannot say "half way", so the net reads as floating rather than as a fault.

Each time a chip output or a part changes, every net is recomputed and every part notified, until nothing moves. Eight passes bound that; a board that has not settled by then is reported as a fault instead of looping.

Wires propagate in zero time within a tick. A part that needs a delay declares it in its model; there is no wire delay in the format.

Without analog co-simulation (§6.1), a net is a single resolved level. A part that needs analog behaviour samples or drives a voltage and the runner maps it, but nothing solves the circuit. With the solver on, DC and a caller-driven backward-Euler transient are in scope; transmission lines, distributed parasitics, automatic step control and small-signal AC analysis are not.

### 6.1 Analog co-simulation

An optional DC solve, or a backward-Euler transient, turns the same flat nets into a netlist, so a chip's ADC can read a real node voltage. It is off by default; when it is off the digital results above are unchanged. The diagram needs no new syntax: the analog values already in a part's attributes are what the solve reads.

| Part (builtin engine) | Attribute | Analog meaning |
|---|---|---|
| `litz-resistor` (`resistor`) | `value` | resistance in ohms, in electronics notation: `220`, `10k`, `4k7`, `2.2k`, `1M`, `4R7`. Default `220`. |
| `litz-multimeter` (`multimeter`) | `mode` | `voltage` stands the meter across pins `+`/`-` behind 10 MΩ; `current` puts it in series behind a 0.01 Ω shunt. The reading is the solution's voltage across those pins or current through that element: `partVoltage(id, pin)` / `partCurrent(id)` from a host. |
| `litz-led` (`led`) | `color` | LED forward voltage: red 1.8 V, green/yellow/orange 2.0 V, blue 3.0 V, white 3.2 V. The junction is a Shockley diode rated for that drop at 20 mA, in series with a small internal resistance. |
| `litz-potentiometer` (`potentiometer`) | `value` | initial position, 0–100 percent of travel from pin 1 to pin 3. It is an initial value, not a resistance. Track resistance is 10 kΩ unless the part also carries `resistance` (or its `max` alias). |
| `litz-capacitor` (`capacitor`) | `value` or `capacitance` | capacitance in farads with an SI prefix: `100p`, `100n`, `100nF`, `4.7u`, `2.2µF`, `1mF`. Default `100n`. |
| `litz-inductor` (`inductor`) | `value` or `inductance` | inductance in henries: `100n`, `10u`, `10uH`, `4.7mH`. Default `10mH`. |
| `litz-pushbutton` (`pushbutton`) | none | a contact between pins `1.l`/`1.r` and `2.l`/`2.r`: 0.1 Ω pressed, 10 MΩ released. Driven by `press`. |
| `litz-slide-switch` (`slide-switch`) | none | common pin `2`: 0.1 Ω to the resting throw `1` or `3`, 10 MΩ to the other. Driven by `press` (it latches). |
| `litz-ntc-temperature-sensor` (`ntc-temperature-sensor`) | `temperature` | initial °C from −20 to 100. A 10 kΩ divider from VCC to ground whose ratio follows the part's control; the solved `AO` voltage is the temperature as a fraction of the reference. |
| `litz-photoresistor-sensor` (`photoresistor-sensor`) | `light` | initial light 0–1000. The same divider model; a control moves the light level. |
| generic transistor (`bjt`) | `beta`, `vbe`, `early_voltage`, `polarity` | NPN or PNP Ebers-Moll: current gain (default 100), base-emitter turn-on at 1 mA (default 0.7 V), Early voltage (default 100 V). Pins `C`, `B`, `E`. |
| generic transistor (`mosfet`) | `vth`, `k`, `lambda` | enhancement NMOS level 1: threshold (default 2 V), transconductance parameter in A/V² (default 10 mA/V²; `beta` is accepted as another name), channel-length modulation (default 0). Pins `D`, `G`, `S`. |
| generic op-amp (`opamp`) | `gain`, `rail_low`, `rail_high` | finite-gain voltage-mode amplifier (default gain 1e5) clamping to its rails; rails default to 0 V and `$v33`. Pins `+`, `-`, `OUT`, `V+`, `V-`. |
| `litz-mcp6001`/`litz-mcp6002`/`litz-mcp6004` (`mcp6001`, `mcp6002`, `mcp6004`) | `gain`, `rail_low`, `rail_high`, `supply` | one, two or four independent rail-to-rail channels, each a finite-gain amplifier (default gain 316000) between its `VDD` and `VSS` rails. Channel pins are `VIN±`/`VOUT`, or `VIN{A}±`/`VOUT{A}` through `VIN{D}±`/`VOUT{D}` on the multi-channel packages. |
| generic diode (`diode`) | `vf` | forward voltage used to derive the diode model. Omit it for a small-signal silicon diode. |
| `litz-zener` (`diode`) | `vz` | reverse breakdown voltage at a 5 mA test current; the diode conducts in reverse there instead of blocking, and forward it drops a silicon knee. |
| `litz-voltage-regulator` (`voltage-regulator`) | `variant`, `voltage` | a source from `VO` to `GND`: 7805 at 5 V, 7812 at 12 V, 7905 at −5 V, LM317 at `voltage`. A setpoint within the dropout of `VI` folds to `VI` minus 2 V (fixed) or 1.5 V (LM317). An LM317 with `ADJ` wired holds 1.25 V across the divider on that pin, so the divider sets the output. |
| `litz-dc-dc` (`dc-dc`) | `topology` (buck/boost), `voltage`, `max_amps` | a source at `voltage` from `VO` to `GND`, capped at `VI` for a buck and floored at `VI` for a boost; `max_amps` folds the output current like a supply's limit. `voltage` is live under `set_named_control`. |
| `litz-mcp4725` (`mcp4725`) | `value`, `vref` | the output pin is a source at `value/4095 × vref`, with `vref` taken from the rail on `VCC` when there is one. Firmware writes over I2C move it. |
| `litz-ads1115`, `litz-ads1015` (`ads111x`), `litz-mcp3008` (`mcp3008`) | `a0..a3`, `v0..v7` | the channel voltage, used when the matching analog input pin (`A0..A3`, `CH0..CH7`) is unwired; a wired pin is read from the solve instead. |
| generic voltage source (`voltage-source`, `battery`) | `voltage` or `value` | ideal voltage from the positive pin to the negative pin. |

Mapping rules:

- One net is one node. The net carrying `$gnd` is ground (node 0). `$v33`, `$v5` and `$vin` are ideal sources to ground at 3.3 V, 5 V and 5 V unless the runtime configures them otherwise.
- A chip pin that is a strong output is a Thevenin source at 3.3 V or 0 V behind a 50 Ω driver resistance. A high-impedance input contributes nothing.
- A chip pad the backend reports as a DAC output is a source at its programmed voltage behind the same 50 Ω driver, in place of its digital level. The classic ESP32's DAC1 and DAC2 (GPIO25 and GPIO26) report this way while their power bits are set, so a firmware write moves the solved node.
- A potentiometer's wiper is the junction between two resistors; its solved voltage is what the chip's ADC reads, replacing the static `analog()` value for that pin.
- A net no element and no active driver reaches is floating. Its voltage is `None` (high impedance), not 0 V. An LED is lit when its solved forward current is above a small threshold.
- A capacitor is an open circuit and an inductor a short at DC. In a transient an inductor is a real node connection from `t = 0` while a capacitor is one only as its voltage builds, which is why a net reached solely through a capacitor is floating in DC mode and solved in transient mode.
- The solver models NPN and PNP bipolar devices plus N-channel MOSFETs. A `mosfet` with `channel = "p"` is skipped rather than solved with the wrong sign convention, so its pins stay digital endpoints.
- A part with no electrical model (buzzer, servo, display, bus device) is skipped; its pins remain digital endpoints.

The solve is deterministic. In DC mode it is a cached operating point, recomputed when a chip drive, a press, a control change or a configuration change invalidates it. In transient mode `Board::analog_transient(dt_ns)` steps one interval and `Board::analog_advance(to_ns)` steps to the chip's time; the run starts from a zero state, keeps its state across calls, and is discarded by the same invalidation rule. `Board::analog_solve` stays the DC solve; `analog_inputs()` and the node-voltage accessors read the transient solution while one is live.

**AC sweep.** `Netlist::ac_sweep` evaluates the small-signal response of the same netlist over an explicit list of frequencies (`AcRequest::Frequencies`) or a log-spaced sweep (`AcRequest::Decades { start_hz, stop_hz, points_per_decade }`). It first solves the DC operating point and linearises every nonlinear device there: a diode becomes its junction conductance `(Id + Is)/(n·Vt)`, a BJT and a MOSFET use the `gm`/`gds` derivatives the Newton solve already computed, and an op-amp becomes its finite gain, or zero gain when its DC output rests on a rail, because a saturated amplifier does not answer a small input change. Resistors are `1/R`, capacitors `jωC`, inductors `1/(jωL)` written as the branch constraint `Vp − Vq = jωL·I` (a short at 0 Hz). Frequency dependence lives only in those impedances: the device models carry no junction capacitance, no transistor charge storage and no op-amp gain-bandwidth product, and there are no transmission lines or parasitics. An `AcVoltageSource` is the stimulus (a phasor with amplitude in volts and phase in degrees; exactly 0 V at DC and in transient). A plain DC `VoltageSource` is a zero AC source, an AC source used in DC or transient is a 0 V source, and a `CurrentSource` drives its `amps` as a zero-phase AC current. Frequencies are in hertz, node voltages are complex phasors in volts, and branch currents are complex phasors in amperes. The sweep is deterministic: points are evaluated in request order, elements are assembled in insertion order, and repeated runs are bit-identical. `AcSweep::to_csv` writes a header `frequency_hz,node_1_db,node_1_phase_deg,...` followed by one row per frequency; magnitudes are `20·log10|V|` in dB relative to 1 V, phases are in degrees, every field has six decimals, and ground (node 0) has no column. The crate performs no file I/O.

## 7. Validation

Every diagnostic carries a stable code.

| Code | Severity | Meaning |
|---|---|---|
| `duplicate-id` | error | two parts share an id |
| `reserved-id` | error | a part id starts with `$` |
| `unknown-part` | error | `type` is not in the catalog |
| `unknown-part-ref` | error | a wire names a part that is not placed |
| `unknown-pin` | error | the part has no such pin |
| `pin-index` | error | `GND.3` on a part with two contacts |
| `pin-kind` | error | incompatible pin kinds |
| `rail-short` | error | two different fixed rails on one wire |
| `board-simulator` | error | a board names both `chip` and `[board.simulator]`, neither, or a module path that escapes its directory |
| `unknown-host-device` | error | `$foo` is not a host device or rail |
| `attr-type` | error | attribute value does not match its declared type |
| `unknown-attr` | warning | attribute is not declared by the catalog |
| `duplicate-wire` | warning | the same pair appears twice |

Errors block the run. Warnings do not; `--strict` turns warnings into failures, which is what a project should use in CI.

## 8. Versioning

`diagram.json` has an integer `version`, defaulting to 1. Readers do not gate on it: they preserve every unknown key in `extra`, so a file written by a newer editor loads without losing what this build does not understand.

Catalog entries follow semver: patch for fixes, minor for additive changes (new pins, new attributes with defaults), major for anything that changes behaviour. An id may gain features in a new version, but the id itself never changes.

The lock file is the reproducibility boundary. A diagram plus a lock plus a firmware hash is a complete description of a run.

## 9. Security

A diagram can arrive from a pull request, so it is untrusted input.

- Catalogs and diagrams are data: parsing never executes code.
- `wasm` parts run in a sandbox with no filesystem, network, clock or randomness. They receive pin levels and time; everything else is denied.
- The runner meters fuel and memory per wasm part on a native run, so a malicious part cannot hang CI; in a wasm host the component runs inside the host engine's sandbox.
- A manifest's wasm module path is rejected when it is absolute or contains `..`, so a catalog entry cannot reach outside its directory.

## 10. MCU simulator ABI

A board may name a WebAssembly component instead of a builtin chip. Two contracts are current: `litz:mcu@0.1.0` (`abi = "litz-mcu-1"`, the default) in `crates/litz-mcu-wit/wit/`, and `litz:mcu@0.2.0` (`abi = "litz-mcu-2"`) in `crates/litz-mcu-wit/wit-v2/`. Both use world `simulator`, and the manifest's `abi` selects which one: `litz-mcu-wasm` links both sets of bindings and loads the version the field names. The version is not inferred from the component's exported interfaces; that detection belongs to the part contract (§11).

The exported `chip` interface is the same in both versions:

| Side | Item | Meaning |
|---|---|---|
| export `chip` | `info()` | name, `cpu-hz`, memory windows, flash layout |
| export `chip` | `load-image(kind, offset, bytes)` | place a ROM, bootloader, partition table or firmware |
| export `chip` | `reset(mac)`, `boot()` | start the firmware; `boot` returns its entry address |
| export `chip` | `set-inputs(pins)` / `take-outputs()` | pad levels in before a run, drives out after it |
| export `chip` | `run(budget-cycles)` | execute up to a budget, then return |
| export `chip` | `write-console(bytes)` | bytes from a host terminal into the chip's receive path |
| export `chip` | `read(addr, len)` | debug peek at the address space |

Version 0.1 imports only `host.console` and `host.fault`. Version 0.2 adds the imports a real peripheral block needs:

| Group | Host calls |
|---|---|
| analog | `analog-read(pin)`: the solved millivolts, or none |
| buses | `i2c-transfer`, `spi-transfer`, `uart-write`, `uart-read`: transactions on the board's controllers and ports |
| Wi-Fi | `wifi-scan`, `wifi-join`, `wifi-leave`, `wifi-resolve` |
| sockets | `tcp-connect`, `tcp-write`, `tcp-read`, `tcp-close`, `udp-open`, `udp-send`, `udp-read`, `udp-close` |
| BLE | `ble-scan`, `ble-advertise`, `ble-stop-advertising` |
| GATT | `ble-set-gatt`, `ble-connect`, `ble-disconnect`, `ble-discover`, `ble-read`, `ble-write`, `ble-subscribe`, `ble-notifications`, `ble-take-writes`, `ble-notify` |
| raw radio | `radio-configure`, `radio-send`, `radio-receive`: the shared nRF24/SX1276/AT86RF233 medium, with the guest supplying its own airtime |

A runtime advertisement is heard by every other 0.2 station on the board and by no one else; the native esp32sim peer list is fixed when its board boots, so a native station hears the circuit's beacon parts but not a later wasm advertisement. Making the air shared across backend families would need esp32sim to accept new peers at run time. The same limit applies to GATT: `ble-connect` reaches circuit beacons and the tables other 0.2 stations register, not an esp32sim peer. A GATT link is simulated state with no timing: connect, discover, read, write and notify answer immediately, and the peripheral side reads centrals' writes with `ble-take-writes`.

One invariant survives both versions: **one call runs a budget**. `run` is called once per few million instructions, not once per instruction, because a per-instruction boundary would cost more than the simulation. The 0.1 rule that only pins and console bytes cross is relaxed in 0.2 (a chip can start a bus transaction and join a network), but everything it reaches is still the circuit the diagram describes: bus devices are the parts the manifest attached, and every network answer comes from the deterministic router the circuit places.

Under wasmtime on a native run, the host loads the module with no WASI, no filesystem, no clock and no randomness, caps its memory, and meters it with fuel, so a chip module from a pull request cannot hang a run or reach outside its sandbox. In the wasm build the component is transpiled with `jco` and instantiated by the JavaScript host (§12); it sees only the `litz:mcu/host` imports and runs inside the host engine's sandbox. A board whose guest carries its own program may omit `firmware` in `litz.toml`; the guest's `boot` starts whatever it has in flash.

`litz catalog new board <id>` writes a complete 0.2 guest, manifest, schematic and template README into `boards/<id>/`, and `boards/<id>/simulator/build.sh` builds the component. A guest built from that template is checked in as a test fixture, and `cargo test -p litz-mcu-wasm` exercises it against analog reads, I2C, UART writes, Wi-Fi scan and join, TCP, BLE scan/advertise/GATT and the raw radio medium.

Nothing about the contract is Rust-specific: a guest can be produced by any toolchain that emits a component carrying the world's interface metadata, and a core module can be wrapped with `litz-componentize` or `wasm-tools component new`. The manifest only names the `.wasm` file and the ABI it speaks.

## 11. Part simulator ABI

A `part.toml` with `backend = "wasm"` names a WebAssembly component instead of a builtin engine. The current contract is WIT package `litz:part@0.2.0`, world `component`, in `crates/litz-part-wit/wit/litz-part.wit`; `abi = "litz-part-2"` names it and is the default. `abi = "litz-part-1"` is still accepted for the 0.1.0 package kept in `crates/litz-part-wit/wit-legacy`. Unlike the MCU contract, the manifest's `abi` does not choose the guest's world: `WasmPart` reads the component's exported interface and selects the 0.1 or 0.2 bindings from it, so a module built before 0.2 keeps running even when a later manifest named the other version. A 0.1 module has no bus, attribute or framebuffer calls, and the host answers those with empty defaults.

Pins are indices into the part's own pin table, assigned in catalog order. The world imports two host calls and exports one `part` interface.

| Side | Item | Meaning |
|---|---|---|
| import `host` | `log(message)` | one diagnostic line, kept by the host for the run |
| import `host` | `rom()` | the image the host attached at load; empty when there is none |
| export `part` | `info()` | name, description and pin table; called once at load |
| export `part` | `set-pin(pin, level, at-ns)` | a net on this pin resolved a level at a simulated time |
| export `part` | `advance(to-ns)` / `next-event()` | the part's own timers; `next-event` returns the next tick it wants |
| export `part` | `drive(pin)` | what the pin drives now: level and strength |
| export `part` | `state()` | the `PartState` a UI or test reads back |
| export `part` | `press(pressed)` / `set-control(permille)` | host interaction, returning whether the part has that input |
| export `part` | `analog(pin)` | volts on a pin that sources one; `none` for a digital pin |
| export `part` | `attributes()` / `set-attribute(name, value)` | the part's own property table; values are `number(f64)`, `text(string)` or `flag(bool)` |
| export `part` | `i2c-connect(addr, read)` / `i2c-read()` / `i2c-write(byte)` / `i2c-stop()` | I2C target transactions |
| export `part` | `spi-select(selected)` / `spi-transfer(tx, rx-len)` | full-duplex SPI, bracketed by chip select |
| export `part` | `uart-receive(bytes, at-ns)` / `uart-poll()` | bytes from and to the chip on a UART |
| export `part` | `framebuffer()` / `draw(offset, pixels)` / `damage()` | RGBA8888 framebuffer geometry, uploads and pending damage |

Levels are `low`, `high` and `floating`; strength is `strong` or `weak`. There is no time base inside the module: `at-ns` and `to-ns` are the only clock it sees. On a native run the host loads it with no WASI, caps its memory and meters every call with fuel, so a part module from a pull request cannot hang a run or reach outside its sandbox. In the wasm build the component is instantiated by the JavaScript host and reached through `litz_host` (§12); its host imports are the two `litz:part/host` calls.

**ROM.** A component gets read-only load-time contents only through `host.rom()`; the host supplies them with `WasmPart::from_bytes_with_rom`, before instantiation. The 24C02 guest reads them from `info()` and seeds its array. There is no separate `load-rom` call, so a guest cannot rewrite the image at run time.

**Buses.** When a manifest declares `[buses.i2c0]` (or `spi`/`uart`), a wasm part is built by `devices::build` rather than as a pin-level part; its power and ground pins remain passive endpoints. The I2C write/read split follows the host controller: `i2c-connect(addr, read)` opens a phase, every byte is one call, and `i2c-stop` ends the transaction, including before a repeated start. `i2c-write` returning `false` nacks the byte. `spi-transfer` must return exactly `rx-len` bytes; the host pads a short answer with `0xff`, the level a floating MISO line reads.

**Framebuffer.** `framebuffer()` returns `none` for anything that is not a display, otherwise `{ width, height }` in pixels. `draw(offset, pixels)` uploads RGBA8888 bytes at a byte offset. Each upload widens a pending damage rectangle; `damage()` returns that rectangle and clears it, so a front end can transfer only the changed region. A display that is also an I2C device is attached like any other target.

**Attributes.** `attributes()` enumerates `{ name, description, value }`; `set-attribute` writes one. The host does not invent names, and a part ignores a name it does not know, because the contract has no error channel for that.

The reference guests are `crates/litz-part-74hc595` (the original 0.1.0 shift register, which is also the compatibility proof), `crates/litz-part-eeprom` (`litz-24c02`, a 256-byte I2C EEPROM at 0x50) and `crates/litz-part-display` (`litz-rgb-panel`, an 8x8 RGBA framebuffer at 0x3c). Guest sources use `crates/litz-part-sdk`, which generates the bindings and re-exports `Guest`, `export!` and the host helpers. Each guest's `build.sh` compiles for `wasm32-unknown-unknown` and wraps the core module with `litz-componentize`; the resulting components are committed in `crates/litz-catalog/builtin/parts/`.

The reference MCU implementation is `crates/litz-chip-rv32`: RV32IMC plus enough of the ESP32-C3 memory map (GPIO, UART0, IRAM/DRAM) to run the firmware this repository generates. `crates/litz-chip-rv32/build.sh` rebuilds it. A custom chip runs under the native runner and the CLI through `litz-mcu-wasm`, which hosts it with wasmtime; in the wasm build the JavaScript host instantiates the jco-transpiled component and the Rust `HostChip` in `crates/litz-board/src/host.rs` forwards images, pins, console and fault through `litz_host` (§12). Both `litz:mcu@0.1.0` and `litz:mcu@0.2.0` are fully bridged there.

## 12. Runtime host ABI

`crates/litz-wasm` builds a `cdylib` for `wasm32-unknown-unknown` with a plain C ABI over linear memory: a host allocates a buffer with `litz_alloc`, writes bytes, passes `(ptr, len)`, and releases it with `litz_free`. There is no wasm-bindgen layer. The module has no WASI and reaches no filesystem, clock, network or random source on its own; everything it reads is passed in. The `@litz-sim/litz` 0.13.1 package in `js/`, built from `litz-wasm` and the JavaScript sources, wraps this ABI as a headless library and adds the custom-component bridge.

### 12.1 Session options: `litz_new_json`

`litz_new` takes the diagram and four images as separate pointer/length pairs and uses the defaults. `litz_new_json` takes one JSON document so a host can also choose the flash size, the MAC, analog co-simulation and catalog manifests:

```json
{
  "diagram": "{ ... }",
  "app":  { "ptr": 1024, "len": 131072 },
  "rom":  { "ptr": 4096, "len": 65536 },
  "boot": null,
  "ptable": null,
  "flashSize": 4194304,
  "mac": "24:0a:c4:12:34:56",
  "analog": false,
  "manifests": []
}
```

| Key | Required | Meaning |
|---|---|---|
| `diagram` | yes | the `diagram.json` text |
| `app` | yes | application image as `{ ptr, len }` in linear memory |
| `rom` | no | mask ROM as `{ ptr, len }`; omitted or `null` to use the backend's own |
| `boot` | no | second-stage bootloader; must be given with `ptable` |
| `ptable` | no | partition table; must be given with `boot` |
| `flashSize` | no | positive flash size in bytes; the board manifest's, then 4 MiB |
| `mac` | no | six hex octets, `:` or `-` separated; a fixed default keeps runs identical |
| `analog` | no | solve the analog network instead of treating every net as digital; default `false` |
| `manifests` | no | catalog manifests as TOML text, or `{ toml, schematic }` for a board whose internal schematic the host also supplies |

`app` is required; every other key may be omitted. Unknown keys are an error, so a typo is reported rather than ignored. A successful call returns a session handle; a failure returns `0` and leaves the reason for `litz_last_error`.

The backend is chosen from the board the diagram names, through the same `builtin_chip` selection the file-based runner uses. The wasm build carries the RISC-V ESP parts (ESP32-C3, C6, P4 and S31), the AVR parts (ATmega328P, ATmega2560, ATmega32U4 and ATtiny85), the RP2040, the RP2350, the STC89C52RC and the CH32V003. Classic ESP32 and ESP32-S3 are Xtensa, whose esp32sim backend executes guest blocks through host JIT imports; the module has only the `litz_host` namespace, so those two are compiled out and a diagram naming one reports the reason. An in-memory session runs one board; a diagram with several is refused.

### 12.2 `litz_host` imports

The wasm module imports exactly one namespace, `litz_host`. It exists to run custom components. A native run does not use it: there, `litz-part-wasm` and `litz-mcu-wasm` instantiate the component with wasmtime. On wasm32 `litz-part-wasm` is compiled out, and `litz-mcu-wasm` keeps only its wasmtime-free `HostState`, which the bridge dispatches to. In a wasm host the roles split: the JavaScript side instantiates each jco-transpiled component and answers every call below, and the Rust side (`crates/litz-board/src/host.rs`) implements `Part`/`I2cDevice`/`SpiDevice`/`UartPeer` as `HostPart` and `Chip` as `HostChip`.

Part calls:

| Call | Contract |
|---|---|
| `part_create(name_ptr, name_len) -> u32` | instantiate the component registered under the name; `0` on failure |
| `part_drop(id)` | release one instance |
| `part_set_pin(id, pin, level, at_ns)` | a net on a pin resolved a level (`0` low, `1` high, `2` floating) |
| `part_advance(id, to_ns)` / `part_next_event(id) -> i64` | advance the part's timers; `-1` when none is pending |
| `part_drive(id, pin) -> u32` | `level \| strength << 8`; level `2` is floating |
| `part_state(id, dst_ptr, cap) -> u32` | writes `kind` and `value` as two little-endian words; returns the bytes written |
| `part_press(id, pressed) -> u32` / `part_set_control(id, permille) -> u32` | host interaction; `1` when the part has that input |
| `part_analog(id, pin) -> f32` | volts, or NaN when the pin sources none |
| `part_i2c_connect(id, address, read)`, `part_i2c_read(id) -> u32`, `part_i2c_write(id, byte) -> u32`, `part_i2c_stop(id)` | I2C target transaction |
| `part_spi_select(id, selected)`, `part_spi_transfer(id, tx_ptr, tx_len, rx_len, out_ptr, out_cap) -> u32` | bracketed SPI transfer |
| `part_uart_receive(id, bytes_ptr, len, at_ns)`, `part_uart_poll(id, out_ptr, out_cap) -> u32` | bytes from and to the chip |
| `host_error(dst_ptr, cap) -> u32` | the last `part_create` or `chip_create` failure as UTF-8 |

Chip calls:

| Call | Contract |
|---|---|
| `chip_create(name_ptr, name_len) -> u32` | instantiate the component registered as a chip; `0` on failure |
| `chip_drop(id)` | release one instance |
| `chip_info(id, dst_ptr, cap) -> u32` | the guest's `info()` as JSON |
| `chip_load_image(id, kind, offset, ptr, len) -> u32` | place a ROM, bootloader, partition table or firmware; `1` on success |
| `chip_boot(id) -> i64` | start the firmware and return its entry address, or `-1` with the reason in `host_error` |
| `chip_set_inputs(id, ptr, count)` | `count` records of `pin: u32, level: u32` |
| `chip_run(id, budget, out_ptr) -> u32` | run up to `budget` cycles; writes `cycles: u64, stop: u32` |
| `chip_take_outputs(id, out_ptr, cap) -> u32` | records of `pin: u32, level: u32, enabled: u32` |
| `chip_write_console(id, ptr, len)` | bytes from the host terminal into the chip's receive path |

Outputs longer than one word are written into a buffer the Rust side provides; a call returns the number of bytes written. The JavaScript `HostRuntime` in `js/src/host.js` answers these imports from registered factories, and `js/src/jco.js` adapts the object a transpiled module's `instantiate` returns (`partFromJco`, `partImports`, `chipFromJco`, `chipImports`). `createSession({ parts, boards })` maps a module name to a factory.

The 0.2 host calls add no imports. `chipImports` routes each one to the module's `litz_guest_call(chip, op, args, out, cap)` export, where `op` is the contract's camelCase function name, `args` is a JSON object, and the reply is a JSON envelope `{"ok":true,"value":...}` or `{"ok":false,"error":"..."}`. The export returns the full reply length even when it exceeds `cap`, so a host that got a truncated buffer calls again. `HostChip` registers one `GuestHost` per chip instance, built from `litz_mcu_wasm::HostState`, and that host answers the call over the board's buses, network, beacons and radio medium.

A `litz:mcu@0.1.0` chip is fully bridged: images, pin inputs and outputs, console and fault. A `litz:mcu@0.2.0` chip is fully bridged too: its analog, bus, Wi-Fi, socket, BLE and raw-radio calls cross `litz_guest_call` and are answered by the registered `litz_mcu_wasm::HostState`, the same implementation the native wasmtime loader uses. `chipImports` in `js/src/jco.js` builds the transpiled module's import object and the Rust side owns the dispatch, so no 0.2 call falls back to an error. A `litz:part` component of either package is bridged: pins, state, controls, analog and the I2C/SPI/UART calls.

## 13. Build recipe: `litz.build.toml`

Litz does not compile firmware. A project brings an ordered list of shell steps in `litz.build.toml`, shaped like a CI job, and `litz build` runs them with the user's permissions.

```toml
[build]
workdir = "firmware"
firmware = "../build/blink.bin"

[build.env]
FQBN = "esp32:esp32:esp32c3"

[[step]]
name = "compile"
run = "arduino-cli compile --fqbn $FQBN --output-dir build ."
timeout = "5m"

[[step]]
name = "collect"
run = "cp build/*.bin ../build/blink.bin"
env = { STRIP = "1" }
```

| Key | Where | Meaning |
|---|---|---|
| `workdir` | `[build]`, `[[step]]` | directory for the step, relative to the project; a step's value wins. An absolute path or one containing `..` is refused, and the resolved path must stay inside the project. |
| `env` | `[build]`, `[[step]]` | environment variables; `[build.env]` is the base and a step's `env` overrides one key. |
| `firmware` | `[build]` | a file that must exist after the last step, relative to the project rather than to `workdir`. |
| `name` | `[[step]]` | transcript label; defaults to the command. |
| `run` | `[[step]]` | the command, run by `sh -c` on Unix and `cmd /C` on Windows; required and non-empty. |
| `timeout` | `[[step]]` | wall-clock limit using the same duration syntax as `litz.toml`; a step without one has no limit. |

At least one `[[step]]` is required. Steps run in file order and the first failure stops the recipe with its exit code. `litz build [dir]` runs the recipe, `litz build [dir] --dry-run` prints the steps and their commands without running anything, and `litz test --build` or `litz run --build` runs the recipe first. The command exits 0 when every step succeeds and the named `firmware` exists, 1 when a step fails or the recipe is missing or invalid, and 2 for an unknown option.

## 14. Automation scenario: `scenario.yaml`

`litz test [dir] --scenario FILE` runs an ordered YAML scenario instead of the `[[test]]` entries. The document has an optional `name`, an optional integer `version`, and a `steps` list. Each step is a mapping with exactly one key; an unknown key is rejected when the scenario loads. Durations are relative to the previous step, and all timestamps are simulated.

```yaml
name: Blink
version: 1
steps:
  - wait-serial: "Ready"
  - delay: 500ms
  - write-serial: "on\n"
  - wait-serial: { text: "LED on", timeout: 2s }
  - expect-pin: { part-id: led1, value: 1 }
  - set-control: { part-id: pot1, name: value, value: "512" }
```

| Step | Body | Meaning |
|---|---|---|
| `delay` | a duration string | advance simulated time. |
| `wait-serial` | text or `{text, timeout}` | wait for the console to contain the text. |
| `write-serial` | text, a list of byte values, or `{value: ...}` | send bytes to the console. |
| `wait-pin` | `{part-id, name?, value, timeout?}` | wait until the pin reaches the level (`name` selects a pin; without it the level is on the part's chip pin). |
| `expect-pin` | `{part-id, name?, value}` | assert the pin's level; `name` is the pin, `value`/`expected` is `0`, `1`, `low`, `high`, `true` or `false`. |
| `set-control` | `{part-id, name?, control?, value}` | set a named control; `name` and `control` are synonyms. `part-id` names a board to throw its `power` switch. |
| `take-screenshot` | a path, `{path, board, expected}`, or `{part-id, save-to, compare-with, tolerance?}` | write a PNG at this point and optionally compare it pixel by pixel. |
| `touch` | `{x, y, down}` or `{x, y, duration?, wait?, board?, part-id?}` or `"x,y"` | press or release a panel; without `down` it is a tap that releases after `duration` (default 50 ms). |
| `touch-press` | `{x, y, board?, part-id?}` or `"x,y"` | press without releasing. |
| `touch-move` | `{x, y, board?, part-id?}` or `"x,y"` | move the touch point. |
| `touch-release` | optional `{x, y, board?, part-id?}` | release at the current or named point. |

`part-id` accepts `part-id` or, when it is the only identifier, `pin`; the touch steps accept `part-id` or `part`. Coordinates are panel pixels.

## 15. Observation outputs

### 15.1 WAV and VCD

`--wav FILE` writes 16-bit PCM at 48 kHz as a canonical 44-byte-header WAV, stereo when the recorded part has a left and a right output (`OUTL`, `LOUT` or `CH1` with `OUTR`, `ROUT` or `CH2`) and mono otherwise. The samples come from the board's audio graph, which records the voltage across the first speaker, across an amplifier's bridge output, or across a sound chip or DAC output when the circuit has no speaker. A circuit with no audio part falls back to the left-channel PCM the chip's I2S transmitter sent and the rate it programmed, or fails with an explanation when neither produced samples.

Each sample normally averages the analog sources on a net. When the signal path also carries a resistor, potentiometer, capacitor, inductor or op-amp, the graph solves a small `litz-analog` netlist instead: a part's source pin and each chip pad become an ideal source behind 1 Ω, the rails become fixed sources, and the passives and op-amps are their elements. A resistive path is solved as DC; a path with a capacitor or inductor is stepped as a backward-Euler transient at 1/48000 s. This is the path that makes a summing mixer built from an MCP600x and input resistors add its inputs, an audio potentiometer attenuate the signal as its control moves, and a capacitor shape the result over time. If the network cannot be built or solved, the graph falls back to the per-net average.

`--vcd FILE` records every net transition after the trace starts and writes a Value Change Dump. The file begins with `$timescale 1ns $end`, one `$var wire 1 n<id> <name> $end` per net inside `$scope module litz`, and an `$enddefinitions` block. Initial values follow `#0`, then each change follows a `#<time_ns>` marker. A level is `0`, `1` or `z`. Net names are `net<id>_<label>`, where the label is `gpio<n>` for board 0, `b<board>_gpio<n>` for another board, `<part>_<pin>` for a part endpoint, or `gnd`/`v33`/`v5`/`vin` for a rail. A character in a part id or pin name that is not ASCII alphanumeric or `_` is written as `_`.

### 15.2 Scope CSV

`--scope FILE` writes one header row `time_ns` followed by one column per probe, plus `<name>_volts` for a channel with analog samples. There is one row per time any channel changes; levels hold between changes and are written `1`, `0` or `z`; volts are written with six decimals.

### 15.3 Scope JSON

`litz_scope_json` returns one object with `ms` and two arrays. Each `probes` entry is `{name, point, net, edges, high_ns, low_ns, frequency_hz, duty, min_volts, max_volts, digital, volts}`, where `digital` is a list of `[time_ns, code]` pairs with code `0` low, `1` high and `2` floating, and `volts` is a list of `[time_ns, volts]` pairs. Measurements that do not exist are `null`. Each `decodes` entry is `{spec, kind, name, frames}`, and each frame is `{at, end, text, error}` with `error` either `null` or a string.

### 15.4 Sigrok session

`--sr FILE` writes a session archive (`FILE.sr`) that PulseView and `sigrok-cli` open directly. The archive is a stored zip with three entries: `version` holding `2`; `metadata`, an INI file naming the capture and its channels; and `logic-1`, the samples. The metadata has a `[global]` section with `sigrok version=0.5.3` and one `[device 1]` section:

```ini
capturefile=logic-1
total probes=2
samplerate=2000000
probe1=esp:GPIO6
probe2=pico:GPIO4
unitsize=1
```

`unitsize` is one byte per eight probes. `logic-1` holds one little-endian sample per tick of the samplerate, with bit 0 the first probe and bit `n` the `(n+1)`th. The record is edge-timed, so the writer picks a sampling instant and holds each channel at its last transition; a channel that is high impedance has no level and is recorded low. The series starts at the first digital tick of the probe record and ends at the last, so the archive is byte-for-byte deterministic for a given run. `--sr-rate` chooses the samplerate; 2 MHz oversamples a 115 200 baud UART about 17 times per bit.

### 15.5 Packet captures

`--pcap FILE` writes the simulated network's traffic at the end of the run as a nanosecond-resolution pcap (magic `0xa1b23c4d`, version 2.4, snaplen 65535, link type 1). The frames are synthetic Ethernet II carrying IPv4, TCP, UDP and DNS; TLS records appear as ciphertext. `--pcap-air FILE` records every 802.11 frame the radio carries as a link-type-105 pcap, and `--pcap-eth FILE` records the station's Ethernet frames as a link-type-1 pcap; both are written as the run goes and require a backend with that radio.
