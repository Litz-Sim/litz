import test from "node:test";
import assert from "node:assert/strict";
import { loadLitz } from "../index.js";

test("boardless 0-MCU analog session oscillates a 3.7V Li-ion NE555 circuit", async () => {
  const litz = await loadLitz();
  const diagram = JSON.stringify({
    version: 1,
    parts: [
      { id: "bat", type: "litz-battery", attrs: { voltage: 3.7 } },
      { id: "ic", type: "litz-ne555" },
      { id: "ra", type: "litz-resistor", attrs: { value: "1000" } },
      { id: "rb", type: "litz-resistor", attrs: { value: "10000" } },
      { id: "c1", type: "litz-capacitor", attrs: { value: "100n" } },
      { id: "rled", type: "litz-resistor", attrs: { value: "220" } },
      { id: "led", type: "litz-led", attrs: { color: "green" } },
    ],
    connections: [
      ["bat:+", "ic:VCC", "red", []],
      ["bat:+", "ic:RESET", "red", []],
      ["bat:-", "ic:GND", "black", []],
      ["bat:+", "ra:1", "red", []],
      ["ra:2", "ic:DISCH", "green", []],
      ["ic:DISCH", "rb:1", "green", []],
      ["rb:2", "ic:THRES", "green", []],
      ["ic:THRES", "ic:TRIG", "green", []],
      ["ic:TRIG", "c1:1", "green", []],
      ["c1:2", "bat:-", "black", []],
      ["ic:OUT", "rled:1", "green", []],
      ["rled:2", "led:A", "green", []],
      ["led:C", "bat:-", "black", []],
    ],
  });

  const session = litz.createSession({ diagram, analog: true });
  assert.equal(session.chip().name, "boardless");
  assert.equal(session.boards.length, 0);

  session.probe.add("out", "ic:OUT");
  session.trace.start();
  session.advance(6);

  const scope = session.scope();
  const probe = scope.probes.find((p) => p.name === "out");
  assert.ok(probe, "expected out probe in scope");
  assert.ok(probe.max_volts > 2.5, `expected high output > 2.5V, got ${probe.max_volts}`);
  assert.ok(probe.min_volts < 0.5, `expected low output < 0.5V, got ${probe.min_volts}`);

  session.close();
  litz.close();
});
