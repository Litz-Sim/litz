# Writing an ISA core

A chip in Litz is anything that implements `litz_board::chip::Chip`. There are two ways to get there, and this page is about the second one:

- a **WebAssembly component**, which a project installs as a board bundle and which needs no rebuild of Litz. [Writing a chip](chips.md) covers it, including the Verilog route.
- a **native Rust backend**, a workspace crate whose decoder, machine and adapter are compiled into `litz-engine`. Every builtin family takes this route: `litz-avr`, `litz-rp`, `litz-rp2350`, `litz-8051` and `litz-ch32v003` are in-house cores, and `litz-esp` wraps the esp32sim fork.

Pick the native route when the instruction set is new, when the core has to be fast enough for a browser build, when you want the debugger and the GDB stub, or when the chip is one the repository should ship. Pick the component route when the chip is meant to be installed beside a project without touching the workspace: a native backend is a change to Litz, not a bundle under `boards/`.

A working backend is a bus, a decoder, a machine and an adapter, the peripherals behind them, and the one-line registration that makes the engine find it. The rest of this page takes them one at a time, then covers the assembler, the tests, and the places that have to learn a new chip name.

## What a backend is made of

| Piece | Lives in | Knows about |
|---|---|---|
| Bus | `src/bus.rs` | Address decode, memory, peripheral register files. Nothing about instructions. |
| Core | `src/cpu.rs` | Registers, flags, fetch/decode/execute. Reaches memory only through the bus. |
| Machine | `src/machine.rs` | Reset and boot, the step loop, cycle accounting, interrupt delivery, console and pin publication. |
| Adapter | `src/chip.rs` | `Chip`: images in, cycles out, console and pin levels back. Board state for onboard parts. |
| Peripherals | `src/peripherals/` | Register behaviour, timers, serial, bus controllers, the pin mux. |

`litz-mcu` is a small crate of pieces a backend may reuse instead of writing again: `MemoryMap` and `MemoryRegion` for a sorted linear-scan address map, `Clock` for a core whose period is not a whole nanosecond (160 MHz is 6.25 ns per cycle, and the fixed-point remainder is carried so a long run does not drift), and the `Core` and `InterruptController` traits if you want that seam. The ESP adapter uses `MemoryRegion`; the RP cores carry their own maps, so reusing this crate is a convenience, not a requirement.

`litz-core` is the vocabulary: `Bus`, `Level`, `Drive`, `PartState`, `Tick` in nanoseconds, and `TICKS_PER_SEC`.

## The crate skeleton

```
crates/litz-myisa/
  Cargo.toml
  src/
    lib.rs          re-exports the adapter and the part name
    bus.rs          address decode and memory
    cpu.rs          decoder and registers
    machine.rs      step loop, boot, interrupts
    chip.rs         impl Chip
    peripherals/
      mod.rs
      ...
  tests/
    conformance.rs  the suite below
```

The manifest depends on `litz-core` and `litz-board`, and nothing else below the board; `litz-mcu` joins them only if you reuse its building blocks:

```toml
[package]
name = "litz-myisa"
version.workspace = true

[dependencies]
litz-core = { workspace = true }
litz-board = { workspace = true }
# litz-mcu = { workspace = true }   # only if you reuse MemoryMap/Clock
```

Add the crate to the workspace members in the root `Cargo.toml`. Nothing in `litz-board` may learn about it: the board drives whatever `Chip` it is handed and has no list of backends.

## Step 1: the bus

The core only sees a `Bus` from `litz-core`. Each backend defines its own `Fault` (the RP cores' four variants are a good template: undefined, unimplemented, bus, halted). Implement the word accessors the core uses and let narrow accesses reuse them, so a halfword read cannot disagree with the word that contains it:

```rust
impl Bus for Memory {
    fn read32(&mut self, addr: u32) -> Result<u32, Fault> {
        if addr & 3 != 0 {
            return Err(Fault::Bus { addr, write: false });
        }
        self.read_word(addr)
    }

    fn write32(&mut self, addr: u32, value: u32) -> Result<(), Fault> {
        if addr & 3 != 0 {
            return Err(Fault::Bus { addr, write: true });
        }
        self.write_word(addr, value)
    }
}
```

Decode in one place and report what failed to decode: an address that matches no region is a `Fault::Bus` carrying the address and the direction. The runner prints it, and a firmware that wanders off its map stops with an explanation instead of a wrong value.

Give every peripheral a register file with the access kind written down, not inferred: read/write, read-only, write-one-to-clear, and the registers with a side effect on write. A store to `SET`/`CLR`/`XOR` aliases is computed from the same field the plain register uses, which is why `block_write` reads first and then applies the mode.

## Step 2: the decoder

One function, one instruction, a cycle count or a fault:

```rust
fn execute32<B: Bus>(
    &mut self,
    pc: u32,
    hw1: u16,
    hw2: u16,
    bus: &mut B,
) -> Result<u32, Fault> {
    // ... match on the encoding ...
    Err(Fault::Undefined { pc, opcode: hw1 })
}
```

Rules that keep a core honest:

- **Every instruction reports its cycles.** The machine advances time by that number, so timers, serial and pin edges see the same order the silicon would. A decoder that returns 1 for everything makes every wait loop run too fast and every delay too short.
- **An unknown encoding is a fault with the pc and the opcode**, not a no-op. The message is the first thing a new firmware's author needs.
- **Flags are the subtle part.** Sample them at the right moment: on the ARMv8-M, ADC and SBC read C before the shifted operand runs, and a shifted operand only writes C in the S forms, while every other arithmetic instruction restores the flags. Getting this wrong shows up as a program that computes one wrong value every few thousand instructions.
- **No host time, no randomness, no hash iteration.** `BTreeMap`/`BTreeSet` or sorted `Vec` wherever order could leak into a result. The run is the same on every machine, and a test can name the byte it expected.

Keep the decoder and the register file free of board types. A core that reads `Board` directly cannot be tested against a bare bus.

## Step 3: the machine

The machine owns memory, peripherals, the core and the cycle counter. `step` runs one instruction and then services the chip:

```rust
pub fn step(&mut self) -> Result<(), Fault> {
    let cycles = self.cpu.step(&mut self.mem)?;
    self.advance(u64::from(cycles));
    Ok(())
}
```

`advance` is where time passes for everything except the core: tick each block by the same count, let the DMA engine run now that the blocks released the bus, latch interrupt lines, drain the serial transmitter, and publish the pads. Doing all of it once per instruction, in one function, is what keeps the peripheral models from disagreeing about what happened first.

`boot` is the chip's reset story. A part that runs from flash either starts at a vector table or gets there through a ROM handoff: the RP2040 copies its stage 2 into SRAM, calls it with a defined return address, and the stage-2 code takes the application's stack and entry from the table after it (`crates/litz-rp/src/machine.rs::boot`). A stock RP2350 image carries that vector table at the base of flash, so nothing is copied first. A core that starts at address zero with a stack pointer from the first vector word is the same contract without the handoff. Report the entry address; a host prints it and a test can assert it.

Two details every idle firmware depends on:

- **`Stop::Idle` means "nothing will happen until the host changes an input"**, and the run may jump to the next scheduled event. If a timer alarm is pending, jump to it and wake the core instead of stepping an idle loop a million times. Reporting `Idle` while an alarm is pending makes a delay take the whole budget.
- **Reset keeps memory.** Power coming back boots the reset vector; flash keeps what the firmware wrote. That is what makes `--flash-export` and a power cycle meaningful; `crates/litz-rp/tests/power.rs` and the ESP backend's `tests/power.rs` are the tests that pin it down.

## Step 4: peripherals, pads and the mux

A peripheral model is a register file plus the behaviour behind the registers. Two lessons from the builtin backends are worth copying:

**The mux decides who owns a pad.** A pad is driven only when its function select names the block that wants it (SIO, PWM, PIO, UART, I2C). On its reset function it drives nothing, which is `HIGH_Z` on the net and what real silicon does. Firmware that skips the mux write — the `gpio_set_function` call the SDK would make for it — must not appear to work in simulation: a board whose LED lights without the mux set is a board that will fail on hardware. `crates/litz-rp/src/machine.rs::pin_drive` is the reference implementation, and `only_a_pin_the_mux_gives_to_sio_is_driven` is the test that pins it down.

**A pad's level is the first thing that drives it.** What the chip reads back on a pin is, in order: the block's drive if the mux gives the pin to one, else the level the board holds on the net, else the pad's own pull. `INOVER` (inversion, forced low, forced high) applies last, and an output-disable bit cuts the drive instead of inverting it.

Peripherals do not call the board. They expose a level, a pending byte or an IRQ line, and the machine publishes it in `advance`; that one direction is why adding a peripheral cannot change the order of events in another.

## Step 5: the adapter

`Chip` is what the runner, the wasm session and the debugger hold. The required methods are the contract; the rest have defaults that report "this backend has none", which is better than pretending.

```rust
impl Chip for MyIsa {
    fn info(&self) -> ChipInfo { /* name, cpu_hz, flash layout */ }
    fn load_image(&mut self, kind: ImageKind, offset: u64, bytes: &[u8]) -> Result<(), String>;
    fn boot(&mut self) -> Result<u32, String>;
    fn schedule(&mut self, inputs: Vec<Input>) -> Result<(), String>;
    fn run(&mut self, budget_cycles: u64) -> RunResult;
    fn seconds(&self) -> f64;
    fn write_console(&mut self, bytes: &[u8]);
    fn take_console(&mut self) -> Vec<u8>;
    fn state(&self, part: &str) -> Option<PartState>;
    fn press(&mut self, part: &str, pressed: bool) -> bool;
    fn set_control(&mut self, part: &str, value: u16) -> bool;
    fn part_pin_level(&self, part: &str, pin: Option<&str>) -> Option<Level>;
    fn conflicts(&self) -> Vec<Conflict>;
}
```

What each one owes the runner:

- `load_image` accepts the image kinds the chip has. A part with one flat flash image refuses a partition table by name instead of writing it somewhere plausible.
- `run(budget)` steps until the budget is gone or something happens. Return the cycles actually consumed and one of `Stop::Budget`, `Idle`, `Halted`, `Trap`, `Reset` or `Breakpoint(pc)`.
- `seconds` is the cycle count over `info().cpu_hz`. `--vcd`, probes and scenario times are all in the same clock.
- `take_console` drains what the serial model produced since the last call. `write_console` feeds the receive path.
- `state`, `press`, `set_control` and `part_pin_level` forward to the board for the onboard parts a diagram can address (`led1`, a button, a display).
- `conflicts` is the board's answer, unchanged: `self.board.as_ref().map(|board| board.borrow().conflicts().to_vec()).unwrap_or_default()`. A backend does not invent electrical faults.

The optional surface is where a backend becomes pleasant to use: `registers()` for a register dump, `enable_coverage` plus `report()` for the pc histogram, `flash_image()` so the host can keep what the firmware wrote, `vcd()` for a trace, `display()` and `save_display()`, `sample_heap()`, and `debug()` + the `debug_*` calls for the browser debugger. A GDB stub is a `ChipDebug`: the protocol lives in the CLI, the register and memory access stays on the backend that owns them.

The adapter is also where the board comes in. A chip is built with `with_shared_board(board, index)` and every adapter follows the same rule: push the pad levels in at the top of a step, publish the drive out at the bottom, never call back into the board from a peripheral.

## Step 6: register the chip

A native backend is reachable once four places know its name:

1. `crates/litz-engine/Cargo.toml` gains the dependency.
2. `crates/litz-engine/src/machine.rs::builtin_chip` gains a match arm. Refuse `network` and `bluetooth` by name for a part that has neither: a diagram with `[sim] wifi` on an ATmega is a wiring mistake, and the message says which line to remove.
3. The browser build compiles the engine and every backend for `wasm32-unknown-unknown`, so the same list applies there. A backend that needs a host JIT — the Xtensa parts — has to be gated out of that target.
4. The board manifest names it: `chip = "myisa"` under `[board]`, with `flash_size`, `psram` and `schematic`. The schematic's single `$chip` entry is the MCU; the header pins are the ones a diagram sees.

A board with `[board.simulator] kind = "wasm"` never reaches `builtin_chip`; that is the component route and the manifest's `abi` selects the contract.

## Testing

`litz-chip-conformance` is the floor every builtin passes and the first test a new backend should adopt. It boots a real diagram with your board, runs a firmware, and checks the console text, a GPIO level, a part state, and that two identical instances produce the same result:

```rust
use litz_chip_conformance::{check, Fixture};

let firmware = std::fs::read("bm.bin").unwrap();
let fixture = Fixture::new("myisa", DIAGRAM, &firmware)
    .console("litz: myisa")
    .gpio(13);
let report = check(
    |board| Ok(Box::new(MyIsa::new().with_shared_board(board, 0)) as Box<dyn litz_board::Chip>),
    &fixture,
);
assert!(report.is_ok(), "{report}");
```

Above that floor, test the things a conformance check cannot see, each as a named test with the register or the waveform it cares about: the reset vector and stack pointer, a timer alarm delivered once, a serial byte at the programmed baud, a pin that stays `HIGH_Z` until the mux names its block, flash surviving a power cycle, and a fault that names the opcode and the pc. `crates/litz-rp/tests/`, `crates/litz-8051/tests/` and `crates/litz-ch32v003/tests/` are the models; each keeps the instruction tests apart from the board and peripheral ones.

End to end, add an example project under `examples/` and a `litz test` line to `.github/workflows/ci.yml`. The example is the test a user reproduces; the named unit tests are the ones that explain a failure.

## Teaching the assembler your ISA

`litz-asm` turns one source file into the flat image a board boots, and the `@litz-sim/litz` module object exposes it as `assemble(chip, source)`. A new ISA is a new module plus a name:

```rust
// src/lib.rs
pub enum Chip {
    Stc89c52,
    MyIsa,
}

impl Chip {
    pub fn parse(name: &str) -> Option<Chip> {
        match name.trim().to_ascii_lowercase().as_str() {
            "stc89c52" | "stc89c52rc" => Some(Chip::Stc89c52),
            "myisa" => Some(Chip::MyIsa),
            _ => None,
        }
    }

    pub fn code_size(self) -> u32 {
        match self {
            Chip::Stc89c52 => 8192,
            Chip::MyIsa => 0x4000,
        }
    }
}
```

The encoder has one entry point per ISA module:

```rust
pub(crate) fn encode(mnemonic: &str, ops: &[Op], at: u16, strict: bool) -> Result<Vec<u8>, String>
```

`ops` are the parsed operands (register, immediate, indirect form, condition code — whatever the ISA has), `at` is the address the line assembles to, and `strict` is false during the first pass, when a forward label reads as zero and a range check would be premature.

The assembler runs two passes and uses the same encoder for both. The first pass fixes every label's address from the sizes it gets with forward references reading as zero; the second writes bytes and reports the operand that does not fit. That contract holds only while **an encoding's length does not depend on its operand**. The 8051 satisfies it. An ISA with variable-length forms — a compressed/wide choice, or an immediate whose width follows its value — needs a first pass that resolves widths without bytes, or a relaxation loop. Say which one you did in the module comment.

Diagnostics carry the source line, counted from 1, with 0 for the whole file. Symbols come back in name order. The image starts at address zero, a `.org` gap reads `0xFF` (what erased flash reads as), and the file ends at the last byte the program wrote.

## Choosing between the routes

| | Native backend | WebAssembly chip |
|---|---|---|
| Ships as | a workspace crate and a `builtin_chip` arm | a board bundle under `boards/`, installable with `litz catalog add` |
| Rebuilds Litz | yes | no |
| Speed in the browser | compiled into the module; a board call stays in Rust | compiled wasm, but every board call crosses the component boundary |
| Debugger and GDB | the debug surface on every backend; the RISC-V ESP adapters also serve GDB | the debug calls exist, `ChipDebug` does not |
| Best for | a new ISA, a part the repository should own, a backend that must be fast | a third-party or experimental chip, a Verilog design, a teaching example |

The two routes meet at `Chip`. A component that passes `litz-chip-conformance` is a peer of the builtin ones, and moving a chip from one route to the other changes its packaging, not its behaviour.
