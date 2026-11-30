# Litz documentation

Litz is a deterministic electronics and firmware simulator. A `diagram.json` describes the parts and wiring, a project file names the firmware image, and Litz boots that image on an emulated microcontroller while resolving pins, buses and analog nets against the circuit. Time is simulated nanoseconds, so the same project produces the same console, pin levels and timing on every machine.

```sh
cargo install litz-cli
litz test examples/blinky
```

## Where to go

| Page | What it covers |
|---|---|
| [Getting started](getting-started.md) | A first project, from a diagram to a passing test |
| [CLI reference](cli.md) | Every subcommand and flag of the `litz` binary |
| [Rust reference](rust.md) | The crates, `Part` and `Chip` traits, and the runner |
| [JavaScript reference](javascript.md) | `@litz-sim/litz` in the browser and under Node |
| [Litz Asm](asm.md) | The 8051 source language, instruction set, expressions and diagnostics |
| [Building firmware](build.md) | Toolchains, recipes and staging MicroPython or CircuitPython |
| [Testing a project](testing.md) | `[[test]]` assertions, host input, multi-board runs, JSON and JUnit output, scenarios |
| [Debugging a run](debugging.md) | Breakpoints, GDB and the editor, probes and decoders, coverage, heap and screenshots |
| [Troubleshooting](troubleshooting.md) | Lock, image, staging and wiring errors, failing-test notes and refused options |
| [Parts and boards](parts.md) | The catalog, part manifests, buses and analog parts |
| [Wireless and networks](wireless.md) | The Wi-Fi access point, TLS and MQTT, Bluetooth beacons, packet radios and captures |
| [Writing a chip](chips.md) | A wasm MCU: the board bundle, both ABIs, the host calls, and a chip built from Verilog |
| [Writing an ISA core](cores.md) | A native backend: the bus, decoder, machine and `Chip` adapter, the conformance suite, and how to teach `litz-asm` a new instruction set |
| [MCP server](mcp.md) | Driving a simulation from an editor over the Model Context Protocol |
| [Architecture](architecture.md) | How the crates fit together |
| [File formats](formats.md) | `diagram.json`, `litz.toml`, `litz.lock`, probes, decoders and outputs |

## Source and releases

- [Homepage](https://litzsim.top/)
- [GitHub](https://github.com/Litz-Sim/litz)
- [crates.io](https://crates.io/crates/litz)
- [npm](https://www.npmjs.com/package/@litz-sim/litz)