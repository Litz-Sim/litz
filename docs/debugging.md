# Debugging a run

A run can be inspected at four levels: the console, the instruction stream, the wires and the network. Each is available from the command line, and the first three are also on the host API.

## Start with the console

`litz run` streams the merged serial output as it arrives. A trap, an electrical fault or a bad diagram is reported after that output and changes the exit code to 1:

```sh
litz run examples/blinky
```

A firmware that prints nothing has three common causes: the console is on a pin the mux does not own, the firmware never reaches its first `write`, or the board is off. `litz check` validates the diagram without booting, which separates a wiring mistake from a firmware one.

`--interactive` forwards lines typed on stdin to the first board, or to the board named with `--interactive=BOARD`. That is enough for a firmware that reads commands from its UART.

## Stop at an instruction

`--break ADDR` stops the first run at a program counter, written in hexadecimal (`0x40380000`) or decimal:

```sh
litz run examples/blinky --break 0x40380000 --vcd blink.vcd
```

The run reports the stop as `breakpoint` with the pc of the instruction that has not run yet. Pair it with `--vcd` to see the nets just before the stop. A trap stops the same way and carries the fault text; `Chip::fault()` and the `--json` record expose it to a host.

The browser debugger calls the same surface through `session.debug`:

| Call | What it returns |
|---|---|
| `available(board)` | Whether the board has a register file and single step. |
| `pc(board)` | The program counter of a stopped core. |
| `registers(board)` | 32 words in the core's own order, plus the pc. |
| `memory(board, addr, length)` | A byte range, short when the bus refuses part of it. |
| `disassemble(board, addr, count)` | That many instructions in the backend's own syntax. |
| `setBreakpoints(board, pcs)` | Replaces the armed instruction addresses. |
| `step(board)` / `run(board, steps)` | One step, or until a breakpoint, halt or budget. |

The ESP32 RISC-V parts, the RP2040, the RP2350, the STC89C52RC, the CH32V003 and a custom `litz:mcu` component report `available() === true`; a backend without a register file, such as the AVR parts or an Xtensa ESP32, reports `false`. A breakpoint stops before the instruction runs. On the RP2040 and RP2350 the next `run` continues past it; on the ESP32 family the run stops on it again until the breakpoint is cleared or the core is single-stepped.

## Attach a debugger

`--gdb [BOARD@]PORT` serves the GDB remote protocol on `127.0.0.1:PORT` once the chip is booted, and returns when the client disconnects; the run then continues. A board name selects the chip. Without one, the first board whose backend has a target is served.

The RISC-V ESP adapters implement the target. The Xtensa, AVR, RP2040 and RP2350 adapters and a WebAssembly MCU refuse with a message instead of advertising a register layout they do not have. In a multi-board circuit, naming a board without a target is an error that says so.

VS Code needs two files and one command:

```sh
litz editor --vscode --gdb-port 3333
```

That writes `.vscode/launch.json` with a `cppdbg` session pointed at the port, and `.vscode/tasks.json` with a task that runs `litz run . --gdb 3333` in the background, so the firmware boots and its serial output stays in the task terminal. `--force` merges the entries into existing files instead of refusing them.

## Watch the wires

A probe records the settled level of one net. The point is a header pin (`esp:GPIO8`, `esp:3V3`) or a part pin (`led1:A`), and an unwired pad is accepted and reads high impedance.

```sh
litz run examples/blinky \
  --probe led1:A \
  --scope blink.csv \
  --vcd blink.vcd
```

The instruments that read the probe record:

| Option | Output |
|---|---|
| `--scope FILE` | CSV with `time_ns`, one column per channel, and `<name>_volts` where analog is on. |
| `--sr FILE` | A sigrok session archive for PulseView and `sigrok-cli`, sampled at `--sr-rate`. |
| `--vcd FILE` | Every net transition as a Value Change Dump. |
| `--trigger SPEC` | Starts the scope window at a channel edge. `pre` and `post` keep a span either side of it; see [the CLI reference](cli.md). |
| `--decode SPEC` | A UART, I2C or SPI stream read off probe channels. |

A decoder reads the probe record and nothing else, so every channel it names must already be a probe channel:

```sh
litz run examples/pico-c-i2c \
  --probe sda=pico:GPIO4 --probe scl=pico:GPIO5 \
  --decode i2c:sda=sda,scl=scl
```

The decoded frames are appended to the transcript with a `litz:` prefix. Bus peripherals are visible without pin-level probing too: when an adapter moves a UART byte, an I2C transaction or an SPI frame, the runtime reconstructs the edges a probe on the wired pins would have seen and merges them into the record at the declared rates. Firmware that bit-bangs a pin is recorded from its real edges instead.

The same records are available to a host: `Board::add_probe`, `Board::start_trace`, `Board::scope`, `probe::measure`, and the JavaScript `probe` and `trace` objects.

## Coverage and heap

`--coverage` asks the backend for an instruction-coverage report and prints it after the run. It is a report, not an assertion: the exit code does not change, and a backend without coverage ignores the flag. The report is a pc histogram collected while the run executes.

Heap sampling asks the firmware's own allocator for its free heap at chunk boundaries:

| Option | Meaning |
|---|---|
| `--heap` | Print the free heap at the end of the run. |
| `--heap-interval MS` | Sample every `MS` of simulated time, default 1000. |
| `--heap-min-free N` | Fail the run when the free heap drops below `N` bytes. |
| `--heap-csv FILE` | Append `part,time_s,free,min_free` rows. |

Sampling needs one of `esp_get_free_heap_size`, `heap_caps_get_free_size` or `xPortGetFreeHeapSize` in the image. A bare `--heap` on a firmware without one is a note on stderr and the run keeps its exit code. `--heap-min-free` is a gate, so a firmware that cannot answer fails.

## Look at the display

`--screenshot [BOARD@]FILE` writes a board's panel as a PNG at the end of a `run` and when a test fails. Without a board it captures the first board that has a framebuffer; a circuit with none prints a note and leaves the exit code alone. The same pixels are on the host API as `Board::part_framebuffer`, `Chip::display` and the JavaScript `displayOn(board).pixels()`. A scenario step `take-screenshot` writes one at a point in the run and can compare it against a reference image, which is how a display test catches a one-pixel change.

## What the options share

Every instrument reads the run without changing it. A probe or decoder cannot drive a net, a screenshot is taken from the panel model, and coverage is collected by the backend as it executes. Inputs are the only thing that changes a run, and they land at simulated ticks, so a debug session can be replayed exactly.
