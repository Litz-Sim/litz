# Testing a project

`litz test` boots a project and checks what the firmware does against assertions in `litz.toml`. The assertions read the console and the circuit at simulated times, so a test that passes on one machine passes on every machine.

## A first test

A `[[test]]` table sits beside `[sim]`:

```toml
[[test]]
name = "holding the button lights the LED"
timeout = "1s"
expect = "litz: press the button"
expect_state = "led1:on"

[[test.input]]
at = "100ms"
pin = "btn1"
level = 0
```

This is `examples/button`. The press is host input at 100 ms of simulated time, the console has to say `litz: press the button`, and `led1` has to be on before the timeout. Run it:

```sh
litz test examples/button
```

`timeout` is simulated time, not wall clock. Its default is ten seconds. When a project has no `[[test]]` entry, `litz test` runs one implicit test named `run` with that default, which still catches a trap or an electrical fault.

## What a test asserts

| Field | Meaning |
|---|---|
| `expect` | Text that must appear on the console. One string or a list. |
| `fail` | Text that must not appear. One string or a list. |
| `expect_state` | `"<part>:<state>"` that the circuit must reach. One string or a list. |
| `state_at` | Samples `expect_state` at one simulated instant instead of any time. |
| `state_stays` | Requires the state to hold for an interval. Starts at `state_at` when both are given. |

`expect` and `fail` match substrings of the merged console, tested after each scheduling batch, so the assertion fires at the tick the text arrives rather than at the end of the run. `expect_state` uses the same "at some point" rule: a blinking LED passes `led1:on` without naming when it turned on. `state_at = "450ms"` narrows that to one sample, and `state_stays = "300ms"` extends a match into an interval where one false observation breaks it.

A state string is a part id and a state. The builtin states are `on`/`off` for an LED, `pressed`/`released` for a button (`down`/`up` are accepted), and `on`/`off` for a switch. An onboard part carries its board prefix, for example `esp/led_pwr`. A part the board does not have is an error before the firmware boots.

A test passes when every `expect` string appeared, no `fail` string appeared, every `expect_state` was reached, and the run did not stop on a trap before the timeout. It exits 0 on a pass and 1 on a failure; `litz run` uses 42 for its simulated time limit and 1 for a fault.

## Host input

`[[test.input]]` schedules one host action at a simulated time.

| Field | Meaning |
|---|---|
| `at` | When the action happens. `100ms`, `1.5s`, or a bare number of seconds. |
| `serial` | A line written to the board's UART0 receiver. |
| `pin` | A GPIO number or a part id. |
| `level` | With a GPIO `pin`, the level to assert. With a part id, `0` presses and `1` releases. |
| `board` | Which board, required when the diagram has more than one. |

Inputs can repeat in any order. `examples/echo` writes a line at 50 ms and expects the firmware to send it back; `examples/button` presses a part and leaves it pressed.

## Several boards

Every board's console is merged in board order, and `expect` matches the merged text. A leading `<board>@` reads one board's console instead:

```toml
expect = ["a@litz: holding GPIO8 low", "b@litz: press the button"]
```

The prefix is read as a board only when it names one in the diagram; any other text with an `@` stays a plain match. `expect_state` reads the one shared circuit, so it does not need a board. `[[test.input]]` needs `board` whenever the diagram has more than one development board, because there is no sensible default.

## Timeouts and failure

Time is always simulated. A test that times out fails with the board's last console line and the simulated time it reached. A trap stops the test at the instruction that faulted, so a firmware that jumps off its map fails in milliseconds rather than at the timeout. An electrical fault fails the run after the serial output, whether or not the test asserted anything:

```
litz: electrical fault on net 3: two strong drivers disagree on the net
```

`--strict` promotes diagram validation warnings to errors. `--update-lock` rewrites `litz.lock` instead of refusing a stale one. `--build` runs the project's `litz.build.toml` first, which is how a firmware built from source reaches `litz test` in one command.

## Machine-readable output

`--json` prints one record instead of the transcript. It carries `status`, `reason`, `exit_code`, `sim_time_ms`, and one entry per test with its transcript. `--junit FILE` writes the same result as JUnit XML, one `testcase` per test with the serial log as `system-out`, for a CI runner that reads that format.

Both forms are derived from the same result the exit code comes from, so a job that parses either one and a job that reads the exit code agree.

## Scripted runs

Some behaviour is easier to express as a sequence than as a set of assertions. `--scenario FILE` replaces the `[[test]]` entries with a YAML script:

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

`examples/pot/scenario.yaml` is a working example. Steps run in order, durations are relative to the previous step and counted in simulated time, and a wait without a `timeout` uses ten seconds. The vocabulary covers `delay`, `wait-serial`, `write-serial`, `wait-pin`, `expect-pin`, `set-control`, `take-screenshot`, `touch`, `touch-press`, `touch-move` and `touch-release`. The full field list is in [File formats](formats.md) §14.

A scenario produces its own 0 or 1 result and does not run the `[[test]]` entries. It can be given to `litz run` as well, where a failure is still a 1.

## Determinism

The same firmware and the same `litz.toml` produce the same console bytes, pin transitions and part states on every host. There is no wall clock, no unseeded randomness and no floating point in the scheduler. A host input lands at the tick it names, so a press is part of the input rather than a race.

Two runs of the same test are byte-identical, which is what makes a checked-in transcript or a JSON report usable in CI. The exceptions are the options that deliberately leave the model, `--net` and `--host-network`; neither is off by default in a way that affects a test, and neither belongs in CI.

A CI job needs one line per example project:

```sh
litz test examples/blinky
litz test examples/button
litz test examples/pico-c-systick
```

The example projects under `examples/` are the tests a user reproduces. A named unit test in a crate is the one that explains a failure in the backend itself; the two layers are described in [Writing an ISA core](cores.md#testing).
