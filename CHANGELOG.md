# Changelog

All notable changes to Litz. The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and the project follows [semantic versioning](https://semver.org/spec/v2.0.0.html) with the `0.x` caveat that a minor release may break compatibility.

Every crate in the workspace and the npm package carry the same version. Releases before `0.2.0` were published to crates.io as `0.1.x` without tags or notes.

## [Unreleased]

## [0.16.0] - 2026-12-07

### Changed

- `litz-spice` builds Dune with its `xingo-sparse` LU backend instead of the default dense faer backend. The sparsity pattern is analysed once and reused across Newton iterations and transient steps, so large decks factor in sparse time: a 10,000-node RC ladder operating point drops from 38 s and 3.85 GB to 0.5 s and 41 MB. `tests/large.rs` covers 2,000-node linear and 1,000-node nonlinear operating points, plus 500-node transient and AC runs.
- `litz-board` solves a board past `litz-analog`'s 1,024-node dense cap through the fidelity engine instead of failing. `Board::analog_solve`, `node_voltage` and `node_current` build the same circuit, run it as a SPICE deck, and map the operating point back onto nets, pins and GPIOs. The source-limit and regulator-dropout folds run against that solve, so a large board's supply sags exactly as a small one's; part currents come from the engine's branch currents and the solved node voltages, and an LED's lit state from its solved junction. Transient runs stay with the dense solver. `tests/analog.rs` covers a 1,200-node ladder and a 1,100-node board whose 10 mA-limited supply feeds a 100 Ω load.

## [0.15.0] - 2026-12-07

### Added

- `litz-ay-3-8910`, `litz-ay-3-8912` and `litz-ym2149`, the General Instrument and Yamaha PSG family. The MIT `psg` core's three tone dividers, 17-bit noise generator and envelope generator sit behind the `BDIR`/`BC1`/`BC2` bus decode, the two 8-bit I/O ports, reset and the analog pin; the YM2149 adds its finer envelope DAC and the `SEL` clock halver.
- `litz-sid-6581` and `litz-sid-8580`, the MOS SID pair. The MIT `sidera` core runs behind five address lines, `/CS`, `R/W` and `PHI2`, with reset, both supply rails, the 6 V biased output and the external-input pin. The core decimates at the audio rate, so the part does not count bus cycles to make sound.
- `litz-ym2413`, OPLL: nine two-operator channels, the instrument ROM and the rhythm mode on the 8-bit bus, with the melody and rhythm converters on separate analog pins.
- `litz-pokey`, the Atari C012294. Four divider channels with polynomial noise and the shared mixer from the BSD-licensed `chipstream` core, behind the bus, the chip selects and the single `AUD` pin.
- `litz-saa1099`: six tone channels in two banks, two noise generators, two envelope generators, stereo current-sink outputs and the `IREF` reference pin. The core decimates internally and the adapter resamples it to 48 kHz.
- `litz-ymf262` and `litz-yac512`, the OPL3 pair. The YMF262 is two OPL2 register arrays with eighteen two-operator channels, four-operator linking, eight waveforms, stereo panning and five rhythm voices. It has no DAC: four offset-binary words per native sample leave on `DOAB` and `DOCD`, framed by `SMPAC` and `SMPBD`, and the YAC512 latches them into two stereo channels with its own floating-point output stage.
- `litz-ym2612` and `litz-ym3438`, OPN2 and its CMOS twin OPN2C: six four-operator channels, eight algorithms, a sine LFO, noise, two timers and an on-chip stereo DAC. The YM2612's mixer truncates each channel to nine bits and keeps the sign-change discontinuity its resistor string adds; the YM3438 uses the same core with its cleaner DAC.
- `litz-ym2151` and `litz-ym3012`, OPM and its stereo DAC. Eight four-operator channels with a sine LFO and noise put right then left on the `SO`/`PHI1`/`SH1`/`SH2` serial port, and the YM3012 decodes each sixteen-bit word into its latched channel around `MP`.
- `litz-scc` and `litz-scc-plus` (Konami K051649 and K052539): five wavetable channels behind the MSX memory window, with channels 4 and 5 sharing one waveform on the SCC and every channel on the SCC+ having its own plus a second bank selected by `A8`.
- `litz-wonderswan-wsg`: four wavetable channels, a sweep unit, noise, direct voice and stereo outputs, with the register file and the 16 KiB waveform RAM separated by the `IO` strobe the console uses.
- `litz-okim6295`: four OKI ADPCM voices reading an external sample ROM, given inline as `rom-hex` or as a file named by `rom`, with the command and status interface on its four-bit register port.
- `litz-ym3014b`, the serial-input floating-point DAC that completes the OPL2 pair. It shifts `SD` on each `CLOCK` rising edge, latches the 16-bit word on the trailing edge of `LOAD`, and drives `OUT` around `MP` with the datasheet's quarter-supply transfer function: a 10-bit offset-binary mantissa, a 3-bit exponent and a half-LSB offset, with exponent 0 holding the previous value. `RB` reports the internal half-supply reference. The part joins the audio graph, so a speaker on `OUT` sees the decoded waveform and reports its real coil power.
- `litz-mcp6001`, `litz-mcp6002` and `litz-mcp6004`, the Microchip rail-to-rail op-amp family in its one, two and four channel packages. Every channel is an independent finite-gain amplifier (316 000 by default, the datasheet's 110 dB) between its `VDD` and `VSS` rails, and the same model serves the analog view and the 48 kHz audio graph, so a dual or quad package can hold a summing mixer, a follower and a gain stage at once.
- `litz-audio-potentiometer`, a panel volume control whose end-to-end track is set by `resistance` (1 kΩ through 1 MΩ, 10 kΩ by default), and the same `resistance` attribute on the existing potentiometer, slide and trimmer parts, so their maximum is no longer fixed.
- `litz-spice`, the fidelity engine. A pure-Rust SPICE front end on Dune (`dune-core`, `dune-netlist`) with the analyses the fast solver does not implement, plus the vendor layers: `SpiceDeck` runs a deck's `op`, `ac`, `tran`, `dc`, `pz`, `noise`, `sens` and `disto`; `ModelLibrary` parses a vendor `.lib` and inventories its sections, subcircuits and models; `pspice::normalize` lowers PSpice's `E/G VALUE`, `E/G TABLE`, `E/G POLY`, `AKO:` models, `VSWITCH`/`ISWITCH` thresholds, `^`, `&` and `|` into the SPICE3 grammar and reports `LAPLACE`, `ddt` and `idt` with their line instead of dropping them; `VendorModel` and `VendorRegistry` bind a subcircuit's pins to a board part. Encrypted PSpice blocks are refused with the line, because no open simulator can read them. Included files are normalized in the loader, so a vendor library reached through `.include` is translated too.
- `litz-board` gains a fidelity deck over the same circuit the fast solver builds. `Board::fidelity_deck` translates the existing `analog::Circuit` into SPICE, reusing every sensor position, regulator fold, PWM average and chip drive instead of recomputing the mapping; `fidelity_op` runs the operating point, `fidelity_node_voltage` reads a pin, and `FidelityDeck::ac_at` sweeps one board net with a 1 V stimulus. `set_vendor_model` replaces a part's built-in elements with one `X` card. The deck keeps node names (`n<node>`, ground `0`) and maps them back to flat nets.
- `litz spice DECK.cir` and `litz model LIBRARY.lib`, with `--json` on both. The first runs a deck's operating point and prints its saved voltages and currents; the second lists a vendor library's subcircuits, pins, parameters and models, and refuses an encrypted block with its line.
- The npm package reaches the fidelity engine, not just its deck: `Session#fidelityOp()` returns the solved pin and node volts, `Session#fidelityAc({ drive, probe, ... })` sweeps with the stimulus on one pin's net and the probe on another, and `Session#bindVendorModel` / `#unbindVendorModel` load a vendor subcircuit from text and map its pins to a part. The wasm exports are `litz_fidelity_op`, `litz_fidelity_ac`, `litz_vendor_bind` and `litz_vendor_unbind`.
- The browser can record the audio graph: `Session#startAudioCapture(part?)`, `#takeAudio()` and `#audioChannels()` / `#audioRate()` / `#audioSamples()` expose the same 48 kHz PCM the CLI writes with `--wav`, including interleaved stereo from a chip with two outputs. The wasm exports are `litz_audio_start`, `litz_audio_take`, `litz_audio_channels`, `litz_audio_rate` and `litz_audio_samples`. Every builtin clock and chiptune part, including the C++ cores, is compiled into the browser build and boots in it.

### Changed

- The audio graph solves the passive and op-amp network in the signal path instead of only averaging each net's sources. When a resistor, potentiometer, capacitor, inductor or op-amp is present, the board builds a small `litz-analog` netlist once and solves it every sample: sources and chip pads sit behind 1 Ω, rails are fixed sources, and the parts are their elements. A resistive path is solved as DC and a reactive one is stepped as a backward-Euler transient at 1/48000 s; a path of only sources keeps the old average, so simple boards cost nothing extra. A summing mixer built from an MCP600x and input resistors adds its inputs, an audio potentiometer attenuates as its control moves, and a coupling capacitor shapes the result over time, all in the captured WAV rather than only in the DC analog view. `litz-analog` gains `Netlist::set_resistance` and `Transient::set_resistance` so a potentiometer's two halves can move without rebuilding the netlist, and a transient keeps its capacitor state across the change.
- Audio capture is stereo when the recorded part names two outputs (`OUTL`, `LOUT`, `CH1` or `MOL` with `OUTR`, `ROUT`, `CH2` or `MOR`) and mono otherwise, so the OPN2, OPM with a YM3012, OPL3 with a YAC512, SAA1099 and WonderSwan WSG land in two channels instead of one. `litz run --wav FILE` writes the channel count the capture reports. With no part named, the recorder picks the first speaker, then the first part with a named audio output, so a chip wired straight to a probe records without an amplifier in between.
- The browser build now carries every builtin sound engine, including the C++ cores behind `chipstream` and `ymfm`. wasm32 has no libc++, so `ymfm-sys` supplies a sysroot and `.cargo/config.toml` routes wasm C++ compiles through the wrappers in `tools/wasm`, which also archive with LLVM's tool. POKEY, SAA1099, SCC and SCC+, WonderSwan WSG, OKI MSM6295, YM2413, YMF262, YM2612/YM3438 and YM2151 are no longer native-only, and a browser board builds them like any other part.
- `litz-ym3812` no longer pretends to have a DAC. Its `AUDIO` pin is gone; the mixed sample leaves as a 16-bit LSB-first frame on `MO`, clocked by `SY` at a quarter of the master clock and framed by `SH`. A diagram that wants analog output wires those three pins to a `litz-ym3014b`, as the hardware does. This breaks any diagram that wired `AUDIO`; the fix is one more part and three short wires.

## [0.14.0] - 2026-12-06

### Added

- The board's 48 kHz audio graph. A part declares the voltage it sources on a pin, the board resolves each net once per sample with the rails held stiff, and the part advances its own filters between samples. The graph runs only when a part asks for it, and it interleaves with the digital events `advance_to` already processes rather than waking the chip. `Part::audio_source`, `audio_sample`, `audio_advance` and `audio_active` are the seam; `Board::start_audio_capture` records one speaker or output pair, and `litz run --wav FILE` writes it as 16-bit mono PCM at 48 kHz, falling back to the chip's own I2S PCM when the circuit has no audio part.
- Audio input and output parts. `litz-speaker` takes its rated `power` and voice-coil `resistance`, and `PartState::Speaker` reports the milliwatts the solved circuit actually delivers into the coil plus the tone over a 100 ms zero-crossing window; with the analog view off it behaves like a buzzer. `litz-microphone` runs a sine, square, triangle or sawtooth around a bias and sources it on `OUT` without ever driving the pad digitally, so an ADC reads the wave through the solve. `litz-i2s-dac` decodes 16-bit I2S to two line outputs.
- The amplifier parts. `litz-lm386`, `litz-tda2822m`, `litz-lm4871` and `litz-lm1875` build a small class-AB netlist and solve it once per sample: a finite-gain error amplifier, a Vbe-spread bias between the driver bases, a complementary output pair with emitter degeneration, and the feedback, compensation, coupling and load an application circuit fits. Quiescent current, gain error, clipping, crossover and harmonic distortion, and supply rejection versus frequency come from the solve, not from a curve fit. The LM4871 is two such stages in opposition and the LM1875 runs on mirrored rails. `litz-pam8403`, `litz-pam8302`, `litz-tpa2016` and `litz-max98357a` keep an averaged class-D model: a 48 kHz clock cannot resolve edges tens of nanoseconds wide, so gain, rail clipping and output-filter roll-off are modelled without dead-time harmonics. The TPA2016 decodes its I2C register map at `0x58`: register 5's 6-bit gain in 1 dB steps applies to the next sample and register 1's speaker-enable bits mute it, and every register reads back.
- The SN76489 and YM3812 sound chips as builtin engines. A diagram gets either from the catalog with no component to build. The SN76489 is the register, counter and mixer code the example carried, with three tone dividers, a 15-bit noise shift register and a 2 dB-step attenuator. The YM3812 is a bus, timer and status layer over the MIT-licensed `oplon` OPL2 core, with nine two-operator channels, the OPL2 waveforms, rhythm mode, both timers and the native `clock / 72` rate. Both drive `AUDIO` as a thresholded digital level and report the mix around 1.65 V through `Part::analog`, so a buzzer, a probe and a coupling capacitor see the same signal.
- `litz-oscillator`, a powered oscillator can. `OUT` is high-Z until `VCC` is high, the first edge waits for the `startup` delay, `EN` stops it in either polarity, and `duty` sets the high time. Frequencies run from 1 Hz to 100 MHz; the edges are scheduled from a fractional-tick phase, so a 16 MHz period of 62.5 ns does not accumulate rounding error.
- `litz-crystal`, a two-terminal quartz resonator for the analog view. It solves the Butterworth-Van Dyke model, with the `ESR`-`Lm`-`Cm` motional branch in parallel with the package capacitance `C0`; `frequency` is the load resonance and `load_capacitance` places the series resonance. A crystal alone does not oscillate, so the part has no digital behaviour.
- The classic ESP32's remaining peripherals: I2S transmission with its DMA descriptors, RMT receive with the half-duration decoder, glitch filter and memory-full stop, the RMT carrier, MCPWM's generators and routed outputs, the TIMG main watchdog with its interrupt and reset, TWAI (CAN) transmit and receive, PCNT matrix-routed counting, DAC1 and DAC2 voltage through the analog solve, and continuous ADC through I2S0's built-in SAR mode, which walks the pattern table at the bit clock and feeds `(channel << 12) | data` into the receive DMA chain.
- TWAI and PCNT on the C3 and C6, each controller on its own board channel.
- BLE LE Extended Advertising and Extended Scanning, including reports longer than the legacy 31 bytes; LE Encryption with Just Works pairing and the SMP confirm exchange; and 128-bit UUIDs in the guest's GATT table.
- The ESP32-P4's rev-3 wafer as `esp32p4rev3`, with its own mask ROM name and chip id. A board manifest can name the chip crate's model of physical hardware (`model`), which supplies the board's own panel, touch controller, codec, IMU and other devices beside the diagram's wires; `board-waveshare-p4-lcd35` and `board-esp32-s31-mosaico` are the first two. `psram_size` tells the adapter how much external PSRAM to expose, and the S3 and P4 boards now state theirs.
- `--sd IMAGE` puts a card image in the chip's SD socket before boot, and `--usb-host FILE` runs a USB-host command file against the chip's USB-OTG device port after boot.

### Changed

- `litz-analog`'s op-amp rests its output at the midpoint of its rails at zero differential, as a real single-supply output stage does, instead of at the lower rail. `out = clamp(mid + gain × (plus − minus), rails)`, and the AC solver's rail detection uses the same target, so a transient and a sweep agree on where the part sits.
- `litz-analog` gains a PNP element. It is the mirror of the NPN's Ebers-Moll model with its own terminal currents, not an NPN with two nodes swapped, and it reports in the NPN sign convention the MNA stamps expect. A voltage source can also be re-set in place (`set_source_voltage`), and a transient keeps its reactive state across the change.

### Fixed

- A BLE characteristic discovery lists the declarations the peer's GATT table holds, not the value handles, so a guest that walks the table finds every service and characteristic once.
- The S3's PCNT and TWAI models come from `esp-periph` instead of the chip crate's own copies, so the shared controllers cannot drift apart.

## [0.13.3] - 2026-12-01

### Fixed

- `cargo install litz-cli --locked --version 0.13.2` fails to compile: the published tarball's lockfile pins the vendored ESP crates that predate the sleep and guest-access-point work (`litz-esp-soc 0.1.2`, `litz-esp-periph 0.1.0` and the chip forks `0.1.1`), which lack `SocBus::woke_from_deep_sleep`, `SystemRegs::with_mem_crc` and the per-chip sleep models. The forks now have registry versions of their own (`litz-esp-soc 0.1.3`, `litz-esp-periph 0.1.1` and the six chips `0.1.2`), and this release's lockfile pins them. `0.13.2` stays on crates.io and npm without a release page; its crates build when the resolver is allowed to pick newer compatible versions.

## [0.13.2] - 2026-12-01

### Added

- Deep sleep on the whole ESP32 family. Firmware writes the chip's own sleep-enable register, the digital domain stops, a wake source fires, and the chip reboots in the same run, so `machine.deepsleep()` in MicroPython and `esp_deep_sleep_start()` in ESP-IDF are observable end to end. Entry is `RTC_CNTL_STATE0.SLEEP_EN` with `DIG_PWC` on the classic ESP32, C3 and S3, and `PMU_SLP_WAKEUP_CNTL0.SLEEP_REQ` on the C6, P4 and S31. The wake sources are the RTC or LP timer, GPIO and LP GPIO, EXT0, EXT1 and touch-pad levels where the chip has them; the wake cause lands in `RTC_CNTL_WAKEUP_CAUSE`, `RTC_CNTL_SLP_WAKEUP_CAUSE` or `PMU_SLP_WAKEUP_STATUS0`, and the reset decodes as a core power-down, which MicroPython reports as `machine.DEEPSLEEP_RESET`. RTC memory, the LP blocks and the PMU survive the wake while the digital peripherals are rebuilt, so the boot code sees the previous boot. A run that wakes continues instead of ending at the reset.
- The guest as a Wi-Fi access point. The firmware under test runs in AP mode and supplies the beacons, management replies and DHCP answers; a virtual station follows its beacons, completes open-system authentication and association, takes the supplicant's side of the WPA2-PSK four-way handshake and takes a lease from the guest's own DHCP server. `[sim] wifi_sta = "ssid=NAME[,psk=PASS][,mac=..]"`, or `--wifi-sta SPEC` for one run, configures it. It replaces the access point, because AP+STA is not modelled, and `--pcap-eth` and `--pcap-air` record what the guest carries and emits. `examples/micropython-softap` runs it on the classic ESP32; `crates/litz-cli/tests/softap.rs` covers the C3, S3 and C6 as well.

### Fixed

- The C3, S3, C6 and S31 advance the air when only a virtual station is attached. The step was gated on a virtual access point, so a guest in AP mode never saw its client answer.
- Those chips deliver a frame addressed to the guest's access point on the AP interface, marked by bit 29 alone, instead of the station interface. A guest in AP mode no longer drops the station's authentication request.

## [0.13.1] - 2026-11-30

### Fixed

- An SSD1306 or SH1106 keeps a command's parameters across the transaction that carried the command. The stock MicroPython `ssd1306.py` spells `0x20`, `0x21` and `0x22` and their operands as separate transfers, and the model dropped the half-collected command at every STOP, so the column window and start line were never set: `show()`'s 1024 bytes all landed on page 0, and the other seven pages stayed dark.
- An ILI9341, ST7735 or e-paper panel latches a command's parameters whichever transfer they arrive in. The models cleared the collection at every chip-select edge and painted a later transfer's parameter bytes as pixels, so a driver that writes a command and its operands separately lost the window and corrupted the frame it then drew.
- `board-esp32-c3-devkitm-1` declares the pads its header carries: two `3V3`, two `5V` and ten `GND`, as J1 and J3 number them. A diagram that reached `GND.10` failed to check against the board.

## [0.13.0] - 2026-11-29

### Added

- `litz-asm`, an assembler for the parts that have no C compiler in the simulator, starting with the STC89C52RC. One source file is one program: labels, `EQU` and `=`, `.org`, `.db`, `.dw`, `.ds`, `.end`, the part's own SFR and bit names (`P1`, `TR0`, `P1.0`, `P3.2`) and expressions over `$` with `+ - * / % & | ^ << >>`, assembled into the flat image a board runs: code from address zero, `.org` gaps left as erased flash (`0xFF`), and a diagnostic with the line number for anything the source gets wrong. Every form of the instruction set is covered and checked by a round-trip against the chip's own disassembler: all 256 opcodes are disassembled, reassembled and compared byte for byte.
- `litz.assemble(chip, source)` in the npm package, over a new `litz_assemble` wasm export: one call returns `{ bytes, symbols, diagnostics }`, with the image in hex so a host cannot mismatch it with the names from a different run.

### Fixed

- The 8051's disassembler prints the immediate of `CJNE @R0`/`@R1`/`Rn, #data` from the right byte; it was reading the branch offset.
- The Cortex-M33 keeps the flags a comparison sets inside an `IT` block: `CMP`, `CMN` and `TST` have no flag-preserving form, so the block's suppression now leaves them alone. `CMN`'s opcode was not in the exemption list at all.
- A 32-bit data-processing instruction with a shifted register only writes the shifter's carry into `C` when it sets flags, and `ADC`/`SBC` read the flag from before their own operand was shifted. MicroPython's `mp_setup_code_state_helper` branches on a `CMP` right after a flag-preserving `ADD.W rD, rN, rM, lsl #n`, so the borrowed carry turned every function call into a `TypeError`.
- The RP2350's GPIO coprocessor on CP0 executes: `mcr`/`mcrr`/`mrc`/`mrrc` with the 64-pin put, toggle, set and clear, the single-bit and indexed forms, and the `GPIO32`-`GPIO47` bank. The SDK lowers `gpio_put` to these transfers, so the core stopped at the first `machine.Pin(...).value()` with an undefined instruction.
- A stock RP2350 image boots on its own vector table. The backend now recognises an image built the way the SDK builds one (the stack and entry at the base of flash plus an `IMAGE_DEF` block) and enters it directly instead of copying the RP2040's 256-byte second stage. The bootrom's function table follows the RP2350's shape (a code, a flavour mask and one slot per flavour, with `rom_table_lookup` at `0x16`), and its data table reports a W25Q32JV: MicroPython looks up `ROM_DATA_FLASH_DEVINFO16_PTR` before it touches the QSPI and dereferenced the zero the table used to answer. `BOOTRAM`'s write-once words and eight boot locks behave as the hardware's read-to-acquire, and the core executes one more round of Thumb-2 the ROM uses: modified-immediate data processing with `Rn = 15` as `MOV`, post-indexed `LDR`/`STR`, and `TT` as the table-lookup hint it is rather than a `STREX`.
- The XIP cache-maintenance window absorbs writes. Firmware flushes the 16 KiB cache one address per line after it programs flash, and the model faulted on the first line instead of swallowing the flush.
- `tools/fetch-micropython.sh` also fetches the RPI_PICO2 UF2 and stops a flat image at the first gap, so the filler block some builds append at the top of the flash does not stretch the image to the whole part.

## [0.11.0] - 2026-11-29

### Added

- The RP2350 backend, `litz-rp2350`, with the `board-raspberry-pi-pico-2` board: an ARMv8-M Cortex-M33 core executing the ARMv6-M set plus the Thumb-2 encodings firmware emits (wide moves, loads and stores, data processing and branches, `IT`, `MUL`/`MLA`/`SDIV`/`UDIV`, bitfields and `LDM`/`STM`), and the FPv5 single-precision FPU with its thirty-two `S` registers: `VLDR`/`VSTR`, `VLDM`/`VSTM`, `VPUSH`/`VPOP`, the two-word `D`-register transfers, `VMOV` (immediate, register and core transfer), `VADD`/`VSUB`/`VMUL`/`VNMUL`/`VDIV`/`VMLA`/`VMLS`/`VFMA`/`VFMS`, `VABS`/`VNEG`/`VSQRT`, `VCMP`/`VCMPE`, `VCVT` (integer, fixed-point and rounded), the `VRINT` family, `VMAXNM`/`VMINNM` and `VMRS`/`VMSR`. `FPSCR` carries the comparison flags, rounding mode, default-NaN and flush-to-zero modes and the cumulative exception flags, and an exception taken with `CONTROL.FPCA` set stacks `S0`-`S15` and `FPSCR` in the 0x68-byte extended frame. The core runs over the RP2350's address map, with 520 KiB of SRAM, 4 MiB of QSPI flash and its uncached alias, the boot ROM's code table, and both cores behind the 52-input NVIC (with the non-secure aliases). The peripheral set reuses the RP2040's UART, SPI, I²C, PIO and USB blocks at this chip's counts (three PIO blocks, twelve PWM slices with two interrupt lines, eight ADC channels, sixteen DMA channels behind four lines, two timers and two PWMs' worth of wrap lines), and adds the RP2350's own blocks: the clock tree (REF, SYS, PERI, HSTX, USB and ADC, settling through the glitchless mux), TRNG, SHA-256, the OTP array, BOOTRAM, HSTX, POWMAN, ROSC, TBMAN and the XIP QMI. SIO follows the RP2350's interleaved register map, with the GPIO32–47 bank and the inter-core doorbells, and the DMA engine uses this chip's four adjacent interrupt banks and 16-channel `N_CHANNELS`. `litz_fixture::pico2_blink` assembles a Pico 2 image that prints over UART0 and blinks a pin, and the crate runs the chip contract, fault-path and power-cycle tests against it.
- The RP2350's second processor choice: a Hazard3 RV32IMAC interpreter (`hazard3`) with Zba/Zbb/Zbs, machine mode, Zicsr, traps and `mret`, `WFI`, `lr.w`/`sc.w`, the compressed encodings and the Xh3irq external-interrupt CSRs (`MEIEA`/`MEIPA`/`MEIFA`/`MEIPRA`/`MEINEXT`/`MEICONTEXT`, with the priority stack and read-to-claim force bits). `OTP.ARCHSEL` selects which pair the sockets hold; it lives in OTP, so a firmware write to the register is sampled again by the next reset and `Machine::set_architecture` writes the same bits. A loaded flat image picks its architecture from the vector table's entry word (the Cortex-M33's Thumb bit is set, a Hazard3 address is even and aligned), so the engine and CLI boot either architecture with no configuration. Both the ROM's stage-2 handoff and the application vector table carry over, with the RISC-V CLINT in SIO space (`RISCV_SOFTIRQ`, `MTIME_CTRL`, `MTIME` and per-hart `MTIMECMP`) driving `mip.mtip` and interrupt input 29. The 52-input matrix reaches both harts, the FIFO launch starts the second hart in either architecture, and the chip's debug surface reports `x0`–`x31` and disassembles RV32. `litz_fixture::pico2_blink_riscv` assembles the same UART-and-blink program in RV32IMAC, and `litz-rp2350`'s `tests/riscv.rs` boots it end to end.

### Changed

- Lint-only cleanups across the AVR, CH32V003, RP2040 and RP2350 sources so `cargo clippy --workspace --all-targets -- -D warnings` is clean on the current toolchain, with no change to behaviour.

## [0.10.1] - 2026-11-29

### Added

- The AVR parts model self-programming (`SPM` page erase, buffer fill and write, `RWWSRE`/`RWWSB`), the ATmega32U4's USB device controller with a CDC console bridge, `CLKPR` and the `PRR` gate registers, the five sleep modes with their wake latencies, the watchdog's interrupt/reset modes with `WDR`, cycle-level TWI and USART timing, the Timer4 dead-time generator, and the differential ADC channels with their gains. The STC89C52RC gains INT2/INT3 with `XICON` and a fourth priority level, the 256-byte auxiliary RAM behind `AUXR.EXTRAM`, `WDT_CONTR` with its warm reset, the Timer 2 `DCEN`/`T2OE` modes, pin wake from idle and power-down, and the UART's ninth bit with the `SM2` filter. The CH32V003 charges each bus access the latency of its region, reports clock-ready flags after their startup time, and models ADC scan, continuous and injected groups with the analog watchdog, SPI `LSBFIRST` and CRC-16, the WWDG on `PCLK1` with its early-wakeup window, `IACTR`, and USART parity, 9-bit frames, stop bits and error flags.

### Fixed

- The RP2040's blocks run at the hardware's timing granularity. An ADC conversion takes 96 ADC clocks, `CS.READY` reads low until the result lands and `START_MANY` paces conversions by it. SPI has a real 8-entry transmit FIFO and a shifter clocked at `CPSDVSR × (1 + SCR)`, so `BSY` is high for the frame and a second word waits for the next frame. An I²C phase occupies the SCL periods its `HCNT`/`LCNT` divide out and `ACTIVITY` spans the whole transaction. The UART carries and receives the frame `LCR_H` selects (five to eight data bits, even or odd parity, one or two stop bits, `BRK` holding the line low) at the programmed baud, with `PE`/`FE`/`BE` raised by a frame that is bad and readable through `RSR`. The CLOCKS glitchless mux keeps `SELECTED` on the old source for three clocks after a write, so the SDK's poll loop sees a real handshake. SIO's divider holds `READY` low for eight cycles. A PIO side-set now takes priority over an `OUT` or `SET` on the same pin in the same cycle, as the datasheet requires. The DMA engine wraps a ring channel's address at the size `RING_SIZE` names and applies `CTRL.BSWAP` to each element, with the ring field read from the bits the datasheet puts it in. The RP2040's I2C block serves as a bus target as well as a master: `slave_transaction` acknowledges `IC_SAR` (or an accepted general call), fills the RX FIFO, drains the TX FIFO and raises `RD_REQ`/`RX_DONE`/`GEN_CALL`/`START_DET`/`STOP_DET`.

The CH32V003 boots and traps the way WCH's startup lays it out: the core starts at address 0 on `j handle_reset`, the vector table is one 32-bit slot per vector number at `mtvec + 4 * n`, peripheral sources run from WWDG (16) to TIM2 (38), and SysTick is core exception 12 rather than a PFIC line. PFIC `ISR`/`IPR`/`IENR`/`IRER`/`IPSR`/`IPRR` are the eight-word arrays the header declares and `IPRIOR` is one byte per source, so `NVIC_EnableIRQ` and `NVIC_SetPriority` take the numbers their headers use. The 8051 gains `IPH` as a fourth priority level, `SUBB` takes the borrow in, `XCH A,direct` reads the pin, Timer 2's baud mode ignores T2EX reloads, and `AUXR1.GF2` is writable. The AVR one-operand decoder covers every opcode in the group, indirect `LD`/`ST` cost two cycles, the three-byte-PC parts time `RCALL`/`ICALL`/`EICALL` at four, the ATmega32U4 pushes a three-byte return frame, `SEI` delays the next interrupt by one instruction, and TWI/ADC/HEX handling no longer hangs or truncates (TWSTO clears, multi-byte reads stay in order, repeated starts deliver the register pointer, ADIF is write-one-to-clear, 256 KiB images load with erased gaps).

## [0.10.0] - 2026-11-28

### Added

- The RP2040 backend covers the rest of the silicon: PIO0 and PIO1 run four state machines each with the clock divider, delays, side-set, autopush/autopull and all nine instructions, and their pins reach the pads through IO_BANK0; SIO's two interpolators run the lane shift/mask/sign, base stepping, crossover, blend and clamp modes; core 1 is a second core with its own NVIC, SysTick and VTOR, released by the launch message core 0 writes to the SIO FIFO. IO_BANK0 raises its interrupt (one enable mask per core), PIO raises its four lines, SIO raises its per-core FIFO line, and the DMA engine honours a channel's `TREQ_SEL` instead of running every channel flat out. Pin levels follow `GPIOx_CTRL.FUNCSEL` in both directions, a pin that stops being driven is reported as high-impedance, and a UART transmitter's pin carries its frame at the baud its divisor names (start bit, eight data bits, stop bit), so a scope on the pin decodes the bytes the console heard.
- Three more AVR parts in `litz-avr`: the ATmega2560 (`atmega2560`, 256 KiB flash, ports A–L, `JMP`/`CALL`/`ELPM`/`EIND`), the ATmega32U4 (`atmega32u4`, 32 KiB, ports B–F with the USB block's registers) and the ATtiny85 (`attiny85`, 8 KiB, the USI instead of a TWI/SPI pair), each with a board: the Arduino Mega 2560, the Arduino Leonardo and an ATtiny85 DIP-8 breakout.
- Two chip backends: the STC89C52RC (`stc89c52`, `litz-8051`) and the CH32V003 (`ch32v003`, `litz-ch32v003`), each with its own board on the shelf.
- Three boards on the parts shelf: the ESP32-C3 SuperMini, the Seeed XIAO ESP32C6 and the Seeed XIAO RP2040, each with its header pin map, its onboard power LED and, on the SuperMini, the blue user LED on GPIO8.

## [0.9.1] - 2026-11-28

### Fixed

- I2C traffic the chip drives itself keeps the analog view in step. The builtin ESP, RP and AVR controllers write the bus byte by byte, so they never reached `Board::i2c_write_read_at` and the two analog hooks that live there: an ADS1115 or PCF8591 conversion saw 0 V on its channel pins instead of the solved node, and an MCP4725 write left the cached operating point describing the code from before it. `Board::i2c_begin` / `Board::i2c_end` now hold those hooks, and every controller calls them: the ESP around a transaction, the AVR around each write and read callback, and `i2c_write_read_at` for the controllers that hand the board a whole transaction.

## [0.9.0] - 2026-11-28

### Added

- A running PWM output is its duty average in the analog view: the ESP32 LEDC (`SocBus::pwm_output`), the RP2040 PWM block and the ATmega328P compare outputs publish their duty through `Board::set_chip_pwm_on`, and the netlist treats that pad as `duty × 3.3 V` behind the driver instead of sampling one half-cycle. A PWM pin, an inductor and a load solve to `D × Vin`.
- The LM317's `ADJ` pin: wire a divider from `VO` through `ADJ` to ground and the regulator holds 1.25 V across it, so 240 Ω over 720 Ω gives 5 V. The output is an op-amp with the reference on an internal node, so the divider's current passes through R1 and R2 rather than being shorted around by the source; dropout is measured against the output the feedback achieves. An unwired `ADJ` keeps the `voltage` attribute (or a host's dial).
- `litz-dc-dc`, a buck or boost converter module: a source at `voltage` from `VO` to `GND`, capped at `VI` for a buck and floored at `VI` for a boost, with `max_amps` folded like a supply's current limit and `voltage` live under `set_named_control`.
- A PCF8591 on the bus is in the netlist both ways: `AOUT` sources `code/255 × vref` from the register the firmware wrote (written over I2C or not), and `AIN0..AIN3` are read from the solved node before a conversion, falling back to the `ainN` attributes on an unwired pin.

## [0.8.0] - 2026-11-28

### Added

- Zener breakdown in the analog solver: `DiodeModel::breakdown_volts` (and `DiodeModel::zener`) adds a reverse junction whose `Vz` is quoted at a 5 mA test current. `litz-zener` now reaches the netlist with its `vz` instead of blocking like a rectifier, so a zener reference or clamp on a diagram solves to the voltage a hand calculation predicts.
- `litz-voltage-regulator` is modelled in the netlist: a source from `VO` to `GND` at 5 V (7805), 12 V (7812), −5 V (7905) or the `voltage` attribute (LM317, also movable by a host while the board runs). A regulator whose input is within its dropout folds to `VI` minus 2 V (1.5 V for an LM317), so a 7805 on a 6 V supply reports about 4 V rather than an output its pass element cannot make.
- A DAC on the bus drives the analog netlist: `Board::analog_sources` reads the MCP4725's latched code and stamps `code/4095 × vref` on `VOUT`, with `vref` taken from the rail on `VCC` when there is one. An I2C write to the DAC drops the cached operating point.
- An ADC on the bus reads the netlist: ADS1115/ADS1015 (`A0..A3`, newly added pins) and MCP3008 (`CH0..CH7`) conversions take the solved voltage on the channel pin before the transaction; a channel whose pin is unwired keeps its manifest attribute. `Ads111x::set_inputs` and `Mcp3008::set_channels` are the entry points, and both devices now support mutable downcasting.

## [0.6.3] - 2026-11-25

### Added

- `litz-multimeter`: a two-lead meter on the analog shelf. `mode = "voltage"` stands it across pins `+`/`-` behind 10 MΩ, `mode = "current"` puts it in series behind a 0.01 Ω shunt, and the reading is the solve's voltage across those pins or current through that element.
- `Session#partVoltage(id, pin)` and `Session#partCurrent(id)` expose that reading, backed by the new `litz_part_voltage` / `litz_part_current` exports and `Board::node_current`. A floating node returns `null` rather than 0 V.

## [0.6.2] - 2026-11-25

### Added

- A host can put files on a storage part without a project directory: `createSession({ storage })` takes `{ [partId]: [{ path, data }] }`, formats the same deterministic FAT volume the `files` attribute builds, and the new `Session#storageFiles(part)` reads the volume back as the guest left it. This is the browser path for a microSD card or a W25Q flash; the attribute names a host directory, which a wasm build cannot read.
- `Session#flashImage(board?)` returns the MCU's own flash as the run left it, the JavaScript counterpart of `litz run --flash-export`.

### Fixed

- `Session#setNamedControl` accepts a board id. A board is not a leaf part, so the entry refused `setNamedControl("esp", "power", "off")` with `no part "esp" in the diagram` before the board's own power switch could answer. Boards are now tried first, and an unknown id still reports the old message.

## [0.6.1] - 2026-11-24

### Fixed

- `litz-mcu-wasm` and `litz-chip-rv32` bind the contract from a copy inside their own package instead of a path into `litz-mcu-wit`, which does not exist for a crate taken from the registry. `cargo install litz-cli@0.6.0` failed to compile `litz-mcu-wasm`; 0.6.1 installs. `crates/litz-mcu-wit/tests/mirrors.rs` fails when any copy stops being byte-identical to `crates/litz-mcu-wit/wit/litz-mcu.wit`.
- `docs/chips.md` and `docs/architecture.md` describe the one 0.2 contract: the 0.1 ABI is retired and refused by name rather than linked alongside 0.2.

## [0.6.0] - 2026-11-24

### Added

- One chip debug surface, answered by every backend: `debug_pc`, `debug_register_file`, `debug_read_memory`, `debug_disassemble`, `debug_set_breakpoints` and `debug_step` on `litz_board::Chip`, with `ChipDebug` for a backend that keeps debugging state. The ESP32 family, the RP2040 and custom wasm chips answer the same calls, and the JavaScript session reaches them through the same ABI.
- The RP2040 is a full backend: an ARMv6-M core with its clocks, timer, UART and USB peripherals, a `Machine` that owns them, its flash, and a checked-in thumb disassembler behind the debug calls.
- `Chip::flash_image` returns the MCU's own flash as the run left it, and `litz run --flash-export PATH` writes it. The ESP32 backends expose it through the new `SocBus::flash_image` (litz-esp-soc 0.1.2).
- SD cards and W25Q flash take a `size` attribute and model a FAT volume: files the host places are on the card the firmware mounts, and files the firmware writes come back with the image.
- The logic analyzer probes any header pin or part pin with no channel limit, and a probe on an unwired pin reads a flat high-impedance channel. `litz run --sr FILE [--sr-rate HZ]` writes the capture as a sigrok session for PulseView, alongside the existing CSV.
- Boards have a power switch: a `power` boolean attribute (default `true`) sets whether a board starts powered, `Board::set_board_power` flips it during a run, `set_named_control(board, "power", ...)` or a scenario's `set-control: {part-id: bridge, name: power, value: on}` does the same, and a board wired to another board's 5 V header is powered while that supply is on. `Board::board_powered`, `board_power_switch` and `release_chip_outputs` report and act on the state.

### Changed

- Losing power resets a board: its core stops, its pads are released and its rails read 0 V; power coming back boots the firmware from its reset vector with the flash it had, and a board that is off still advances the clock so it does not stall the one that is on. An unpowered chip's pads read a weak low rather than `HIGH_Z`, so a resistor that was mirroring the pad's last level cannot keep a net alive.
- Each board's `3V3`, `5V` and `VIN` are that board's own nets (`Endpoint::BoardRail`) and ground stays shared, so wiring two boards' `3V3` pins together joins their regulators instead of naming one global supply.
- `litz-esp-soc` is 0.1.2 and the SoC crates are 0.1.1; `litz-esp` requires those registry versions.

### Removed

- The extra WIT copies: `crates/litz-mcu-wit/wit/litz-mcu.wit` is the one chip contract, and the scaffolder copies it into a new board's `wit/` instead of shipping its own `wit-v2/`.

## [0.5.1] - 2026-11-23

### Fixed

- `litz-esp-soc` is 0.1.1 and carries the `Machine::set_breakpoints` and `Machine::step_one` methods that `litz-esp` 0.5.0 calls. 0.5.0 shipped those calls while the registry copy of the vendored crate was still the one without them, so `cargo install --locked litz-cli@0.5.0` failed to compile `litz-esp`; `litz-esp` now requires 0.1.1.
- The publish workflow runs `tools/install-smoke.sh` against the version it just published, before the GitHub release is created. A registry graph that disagrees with the path graph now fails the release instead of waiting for the scheduled install smoke.

## [0.5.0] - 2026-11-23

### Added

- Each display part's own framebuffer is reachable from the host: `Session#partDisplay(id)` in the JavaScript binding, backed by `litz_part_display_info`, `litz_part_display_version` and `litz_part_display_rgba`. It covers the SSD1306, SH1106, ILI9341, ST7735, e-paper, MAX7219 chain and Nokia 5110, so a host can show an e-paper panel the board-level `display()` never reported.
- `Board::part_framebuffer_version` reports the panel's change counter, so a host re-reads pixels only when the glass moved.

## [0.4.1] - 2026-11-23

### Added

- Every workspace crate carries the same version as the npm package and the GitHub release, and internal path dependencies moved to `[workspace.dependencies]`, so a release edits one file. `tools/set-version.sh` writes the version to `Cargo.toml` and `js/package.json`.
- The publish workflow releases the crates with crates.io trusted publishing, in dependency order, skipping versions already on the registry. It refuses a tag whose version disagrees with `Cargo.toml` or `js/package.json`.
- `CHANGELOG.md`, `CONTRIBUTING.md` and `SECURITY.md`.

### Changed

- The docs link the homepage and the WIT contracts at their GitHub paths, and state the current npm version.

## [0.4.0] - 2026-11-23

### Added

- CircuitPython boots correctly in a multi-board fleet: the runner reads each board's image before choosing console options, so the interpreter gets the Bluetooth controller it initializes on boot.
- MicroPython can write its filesystem on the RP2040: the bootrom flash range-erase and program helpers drive a model of the control block instead of returning immediately.

### Changed

- The npm package is versioned `0.4.0`, matching the GitHub release.
- The JavaScript reference documents fleet sessions across several boards.

### Fixed

- The debugger reads breakpoint words without assuming a slice length.

## [0.3.0] - 2026-11-23

### Added

- Multi-board sessions in the JavaScript package, and a RISC-V debugger.
- A chip conformance suite and a guide for writing a wasm MCU.
- A docsify documentation site under `docs/`, served on its own origin.

### Changed

- The README lists what the simulator covers as a feature table.
- Every crate that builds against a WIT contract ships that contract.
- The RP2040 documentation states what the core models and what it leaves out.

### Fixed

- Path dependencies carry version requirements, so the published crates resolve from the registry.
- The AVR and RP2040 fault paths have tests.

## [0.2.1] - 2026-11-22

### Added

- Voltage and current control on the bench power supply.
- The Rust reference documents the embedding API.

### Changed

- The project is licensed under Apache-2.0, and every crate and the npm package ship the license text.
- The README describes the editor and project crates.

### Fixed

- The publish workflow skips an npm version that is already on the registry.
- The probe channel description matches the instrument.

## [0.2.0] - 2026-11-22

### Added

- The `@litz-sim/litz` npm package, with the full host bridge for parts, chips, buses, analog and radios.
- A publish workflow that uses npm trusted publishing.

### Fixed

- The RP2040 USB controller completes its control handshake.
- Example firmware is committed, so the CLI tests boot real images.

[Unreleased]: https://github.com/Litz-Sim/litz/compare/v0.10.1...HEAD
[0.10.1]: https://github.com/Litz-Sim/litz/compare/v0.10.0...v0.10.1
[0.10.0]: https://github.com/Litz-Sim/litz/compare/v0.9.1...v0.10.0
[0.4.1]: https://github.com/Litz-Sim/litz/compare/v0.4.0...v0.4.1
[0.4.0]: https://github.com/Litz-Sim/litz/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/Litz-Sim/litz/compare/v0.2.1...v0.3.0
[0.2.1]: https://github.com/Litz-Sim/litz/compare/v0.2.0...v0.2.1
[0.2.0]: https://github.com/Litz-Sim/litz/releases/tag/v0.2.0
