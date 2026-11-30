# Troubleshooting

Most failures in Litz name the file, board or line to change. This page collects the messages that stop a run before the firmware starts, the diagnostics a diagram produces, the notes a failing test prints, and the options the command line refuses.

## Before the firmware starts

### The lock file disagrees

The first successful run of a project writes `litz.lock` and prints `litz: wrote /path/to/litz.lock`. Every later run compares the catalog manifests the diagram uses and the images it boots by SHA-256. A mismatch stops the run:

```text
litz: litz.lock does not match this run:
  changed: firmware (lock 9f2c..., run 41ab...)
run with --update-lock to rewrite litz.lock
```

The note says `changed:`, `added:` or `removed:` for each key that differs. The usual causes are a rebuilt firmware image, an edited builtin or project part, a different mask ROM, and a `litz.toml` that now names another file. Run the command again with `--update-lock` when the change is intended. The lock is what makes a green run repeatable; deleting it by hand has the same effect but leaves no record of why it changed.

A multi-board project folds every board's firmware and ROM into one `firmware` hash, in board order, so the same message covers all of them.

### A board has no image

| Message | What to change |
|---|---|
| `board "esp" has no firmware; give it firmware = "..."` | Add `firmware` under `[sim]` for a one-board project. |
| `the diagram has 2 development boards; give each one a [[board]] entry with its id and firmware` | A diagram with two or more boards needs one `[[board]]` per board. |
| `a project with [[board]] entries names firmware per board; remove [sim] firmware` | The two forms do not mix. Move the image into each `[[board]]`. |
| `board "mcu" in diagram.json has no [[board]] entry; add id = "mcu" to one` | A `[[board]]` entry is missing, or spells the id differently. |
| `[[board]] id "mcu2" is not a development board in diagram.json` | An entry names a board that is not placed. |
| `[[board]] names "mcu" more than once` | Two entries claim one board. |

A missing file is reported with its path, for example `firmware/blink.bin: No such file or directory`. Paths in the manifest are relative to the project directory, not to the manifest or to a build `workdir`.

### The image does not match its chip

| Message | Meaning |
|---|---|
| `board "esp": the firmware is a merged image (bootloader at 0x0, partition table at 0x8000, application at 0x10000); remove bootloader and partition_table` | The file already carries both, so naming them again would write them twice. |
| `board "esp": a merged image runs from the mask ROM; set rom in its [[board]] entry or in [sim], or LITZ_ROM_DIR` | A merged image starts with the bootloader, and only the mask ROM can start that. |
| `board "esp": a bootloader needs the mask ROM` | Separate `bootloader` and `partition_table` files need the ROM for the same reason. |
| `board "esp": bootloader and partition_table go together; give both or neither` | One without the other cannot boot. |
| `board "x": chip "6502" is not built in; name a wasm component under [board.simulator] instead` | The board manifest names a chip no adapter carries. |

The mask ROM is looked up in the board's `[[board]]` entry, then `[sim] rom`, then `$LITZ_ROM_DIR` joined with the chip's file name. The names are listed in [Building firmware](build.md#firmware-images).

An RP2040 or RP2350 takes a flat flash dump starting at `0x1000_0000`: the first 256 bytes are stage 2 and the application's vector table follows at `0x1000_0100`. A raw application linked for RAM is not a flash image and produces no layout error, so check the first bytes when the console stays empty.

### The Python runtime was asked to do the wrong thing

| Message | Fix |
|---|---|
| `board "esp": script/scripts need runtime = "micropython" or "circuitpython"; a native firmware has no REPL to paste them into` | Set `runtime` or remove `script` and `scripts`. |
| `board "x": MicroPython REPL prompt never appeared within 10000000000 ns of simulated time; check that its firmware is a MicroPython or CircuitPython build` | The firmware never reached its prompt, usually because it is not an interpreter build. |
| `board "esp": CircuitPython needs code.py or main.py among its scripts` | The entry file must be one of those two names. |
| `board "esp": two scripts would be staged as "lib/util.py"` | Two entries resolve to the same device path. |
| `board "esp": the staged scripts total 70000 bytes; a Python raw paste is limited to 65536 bytes` | Stage fewer or smaller files. |
| `staged script ".." must be a relative path inside the project, like "main.py" or "lib/util.py"` | Staged names may not be empty, absolute or contain `..`. |

A single staged file is also limited to 64 KiB. The runner waits for `>>> `, bounded by the test's timeout, so a firmware that is not an interpreter fails with the prompt message above rather than a missing assertion.

### The circuit is electrically impossible

The diagram is checked before anything boots. These errors need a wiring change:

| Message | Meaning |
|---|---|
| `VCC is wired to GND` | Two supply rails on one net. |
| `esp:GPIO8 (DigitalOut) cannot be wired to esp:GND.1 (Ground)` | A pin kind cannot meet the other end. |
| `part id "led1" is used more than once` | Two parts share an id. |
| `part id "$led" starts with '$', which is reserved for host devices` | `$` ids belong to pseudo-parts such as `$serialMonitor`. |

Two active outputs that meet during a run are reported as a runtime fault instead:

```text
litz: electrical fault on net 3: led1:A and chip GPIO8 drive the net to opposite levels
```

A net whose passive parts feed each other without settling is reported as `the board did not settle; a passive loop is feeding itself`. Two resistors pulling opposite ways are a divider, not a fault; the net reads as floating, because a digital level cannot say "half way".

## Diagram diagnostics

`litz check` reports catalog problems without booting:

| Message | Severity |
|---|---|
| `part "led1" has type "litz-lad", which is not in the catalog; did you mean "litz-led"?` | error |
| `part "led1" sets unknown attribute "colour"` | warning |
| `part "led1" attribute "color" is a string, expected one of "red", "green", ...` | error |
| `led1:A refers to "led2", which is not placed in the diagram` | error |
| `esp:GPIO9: "board-esp32-c3-devkitm-1" has no pin "GPIO9"` | error |
| `mcu:GND.3: pin "GND" exists 2 times` | error |
| `r1:2 -> led1:A appears more than once` | warning |

Each diagnostic carries a `code` such as `unknown-part`, `unknown-attr` or `rail-short` in `--json` output. A warning fails the run only with `--strict`; `litz check` exits 0 when every diagnostic is a warning.

A part inside a board is not a top-level part. Tests and probes reach it as `<board>/<id>`, and a name that is not placed produces `no part named "led9" in diagram.json (esp, r1, led1); a part inside a board is reached as <board>/<id>`.

## When a test fails

A failing `[[test]]` prints its transcript, then one note per unmet assertion, then the summary:

```text
== the LED comes on ==
litz: never saw "ready" on board "esp"
litz: led1 was not on at 1.5s
0/1 tests passed
```

| Note | Meaning |
|---|---|
| `never saw "text" on board "esp"` | An `expect` string never appeared in that board's console. |
| `found failure text "panic"` | A `fail` string appeared, which fails the test wherever it is. |
| `the core trapped: <detail>` | The backend faulted: an undefined opcode, an unmapped access or a halted core. |
| `never saw led1 on` | The state never held at any sampled moment. |
| `led1 was not on at 1.5s` | `state_at` sampled the part at that time and found another state. |
| `led1 on did not hold for 2s` | `state_stays` saw the state change inside the interval. |
| `timed out after 10000000000 ns of simulated time` | The clock reached the timeout before the assertions were met. |
| `electrical fault on net 3: ...` | A short during the run, as above. |

Assertions are checked after each one-million-step chunk of simulated time, and host input lands at those boundaries. A test that sets a pin at `100ms` may therefore be observed a little after that, never before. The default timeout is ten seconds of simulated time; a scenario wait has the same default. Neither is a wall-clock limit, so a slow machine does not turn a passing test into a timeout.

Exit codes separate the three outcomes: 0 when every test passed, 1 when one failed, 42 when a plain `run` reached its time limit without finishing. `--json` and `--junit` carry the same per-test status and simulated time for a CI job.

If the firmware itself never runs, look at [Debugging a run](debugging.md) before changing assertions: an empty console with no timeout note usually means the image booted into nothing, and `--break` or the disassembly view shows where the pc stopped.

## Command-line refusals

A malformed option exits 2 and names the shape it wanted:

| Message | Option |
|---|---|
| `litz: --pcap needs a file to write` | `--pcap FILE` |
| `litz: --pcap-air needs a file to write` | `--pcap-air FILE` |
| `litz: --pcap-eth needs a file to write` | `--pcap-eth FILE` |
| `litz: --hostfwd needs tcp:[host:]port-[guest:]port` | `--hostfwd` |
| `litz: --gdb needs a port, or <board>@<port> to pick the board` | `--gdb` |
| `litz: --trigger needs CHANNEL=high\|low[,pre=...,post=...]` | `--trigger` |
| `litz: unknown option --fast` | any |

An option that is well formed but unavailable later is an error from the runner, not the parser. `--gdb` on a board whose backend has no GDB target reports `--gdb: board "pico" has no GDB target; a wasm MCU and the AVR core have none`. The RISC-V ESP adapters are the backends that serve GDB; the [debugging guide](debugging.md#attach-a-debugger) lists the others that keep a debug surface without GDB.

A `--build` recipe failure stops `run` or `test` before it starts and exits 1; the failing step and its command are named in the transcript. The recipe's own rules are in [Build recipes](build.md).

## Where to look next

[Testing a project](testing.md) explains the assertion fields and the scenario steps. [Debugging a run](debugging.md) covers breakpoints, probes and the console. [File formats](formats.md) gives the field-by-field meaning of `diagram.json`, `litz.toml` and the lock file. [Wireless and networks](wireless.md) covers the network and radio options whose failures show up as a missing packet rather than a message.
