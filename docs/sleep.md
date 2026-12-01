# Deep sleep and wake

Deep sleep is modelled as part of the chip, not the board: firmware writes the same sleep-enable register it writes on silicon, the HP domain stops, a wake source fires, and the chip reboots in the same run. The firmware's boot code then reads the wake cause and carries on, which is what makes `machine.deepsleep()` in MicroPython and `esp_deep_sleep_start()` in ESP-IDF observable end to end.

Entry is synchronous at the register write. The PMU state machine, regulator ramps and the delay between the request and the power-down are not simulated; what is simulated is the effect: the core is parked, the digital peripherals stop, the always-on domain keeps time and memory, and the wake path produces the reset the boot code expects.

## Per-chip support

| Chip | Entered at | Timer wake | GPIO wake | EXT0 | EXT1 | Touch | Kept across the wake |
|---|---|---|---|---|---|---|---|
| ESP32 | `RTC_CNTL_STATE0.SLEEP_EN` with `DIG_PWC` | RTC timer | covered by EXT1 | one pad, level | 18-bit pad mask | level, no FSM | RTC RAM unless `PWC` powers it down, RTC_CNTL, `WAKEUP_CAUSE` |
| ESP32-C3 | `RTC_CNTL_STATE0.SLEEP_EN` with `DIG_PWC` | RTC timer | LP GPIO pin registers | no | no | no | RTC_CNTL registers, RTC slow memory, slow clock, `SLP_WAKEUP_CAUSE` |
| ESP32-S3 | `RTC_CNTL_STATE0.SLEEP_EN` with `DIG_PWC` | RTC timer | RTC IO pin registers | one pad, level | 22-bit pad mask | pad level | RTC_CNTL registers, RTC RAM, slow clock, `SLP_WAKEUP_CAUSE` |
| ESP32-C6 | `PMU_SLP_WAKEUP_CNTL0.SLEEP_REQ` | LP timer `TAR0` | LP GPIO pin registers | no | same LP pins, `EXT1` cause | no | LP SRAM, LP registers, LP timer, PMU wake cause |
| ESP32-P4 | `PMU_SLP_WAKEUP_CNTL0.SLEEP_REQ` with `HP_SLEEP_DIG_POWER.PD_TOP` | LP timer `TAR0` | LP GPIO pin registers | no | 32-bit `EXT_WAKEUP_SEL` | no | LP RAM, LP registers, LP timer, PMU wake cause |
| ESP32-S31 | `PMU_SLP_WAKEUP_CNTL0.SLEEP_REQ` with `HP_SLEEP_DIG_POWER.PD_TOP` | RTC timer alarm | not modelled | no | 21-bit `EXT_WAKEUP_SEL` | not modelled | LP SRAM, LP scratch, RTC timer, PMU wake cause |

The wake cause lands where the boot code looks for it: `RTC_CNTL_WAKEUP_CAUSE` on the classic, `RTC_CNTL_SLP_WAKEUP_CAUSE` on the C3 and S3, and `PMU_SLP_WAKEUP_STATUS0.WAKEUP_CAUSE` on the C6, P4 and S31. The reset is the deep-sleep reset the ROM decodes as `RESET_REASON_CORE_PMU_PWR_DOWN`, cause 5. MicroPython maps that to `machine.DEEPSLEEP_RESET`, which it numbers 4.

On a wake the digital peripherals are rebuilt, as after any reset. The always-on domain is not: the C3 and S3 keep their RTC registers and slow memory, the C6 keeps its LP blocks and PMU, the P4 keeps the LP AON block and PMU, and the S31 keeps LP SRAM, the LP scratch registers, the RTC timer and the PMU. That is what lets `boot.py`, an RTC-data read or a `esp_sleep_get_wakeup_cause()` call see the previous boot.

## Limits

Light sleep is not modelled. On the classic, C3 and S3 the power-down bit in `DIG_PWC` is the gate, so a light-sleep request leaves the run in its current state; on the P4 and S31 the gate is `HP_SLEEP_DIG_POWER.PD_TOP_EN`; the C6 has no separate light-sleep bit in this model and treats every `SLEEP_REQ` as a deep sleep. A firmware that depends on light sleep's retained CPU state will not see it here.

Touch wake is a level, not a touch controller. On the classic and S3 the touch input is a pad-level event and the FSM, calibration and debounce are absent; the C6 and P4 do not model touch sensing, and the S31 does not model the LP GPIO block, so its GPIO and touch wake sources are absent as well.

The wake stub is not implemented. A `RTC_SLEEP_WAKE_STUB` runs from the always-on domain on silicon, before the full reset; here the wake always goes through the reset and the normal boot path.

## Testing a wake

`crates/litz-cli/tests/sleep_wake.rs` runs the official MicroPython images through the ROM for the classic ESP32, C3, S3 and C6: `main.py` prints a line, calls `machine.deepsleep(1000)`, and the project asserts that `boot.py` ran again and that `machine.reset_cause()` reports the deep-sleep reset. The images are downloads, so the test is ignored by default:

```sh
tools/fetch-micropython.sh
LITZ_MICROPYTHON=build/micropython \
  cargo test -p litz-cli --test sleep_wake -- --ignored
```

The P4 and S31 have no MicroPython image in the fetch script, so their sleep models are covered by unit tests in `vendor/esp32p4/src/sleep.rs` and `vendor/esp32s31/src/sleep.rs`: entry, timer alarm, EXT1 level, the wake cause and the reset cause. A project on those chips still gets the same boot path and wake register, but there is no end-to-end image to prove it.