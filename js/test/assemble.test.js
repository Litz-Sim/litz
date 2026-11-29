// The assembler through the shipped module: the same source the editor sends,
// read back as the bytes a board runs.

import assert from "node:assert/strict";
import { after, before, describe, test } from "node:test";

import { LitzError, loadLitz } from "../index.js";

let litz;

before(async () => {
  litz = await loadLitz();
});

after(() => {
  litz?.close();
});

describe("assembling", () => {
  test("a source comes back as the image the chip runs", () => {
    const report = litz.assemble("stc89c52", "start:\n  MOV A, #1\n  SJMP start\n");
    assert.deepEqual([...report.bytes], [0x74, 0x01, 0x80, 0xfc]);
    assert.deepEqual(report.symbols, [{ name: "start", value: 0 }]);
    assert.deepEqual(report.diagnostics, []);
  });

  test("a source that does not assemble says where", () => {
    const report = litz.assemble("stc89c52rc", "NOP\nMOV A, #NOWHERE\n");
    assert.equal(report.bytes.length, 0);
    assert.deepEqual(report.symbols, []);
    assert.deepEqual(report.diagnostics, [
      { line: 2, message: '"NOWHERE" is not defined' },
    ]);
  });

  test("a report larger than the first buffer comes back whole", () => {
    const report = litz.assemble("stc89c52", `start:\n${"NOP\n".repeat(1200)}`);
    assert.equal(report.bytes.length, 1200);
    assert.deepEqual(report.symbols, [{ name: "start", value: 0 }]);
    assert.deepEqual(report.diagnostics, []);
  });

  test("a chip this assembler does not know is refused", () => {
    assert.throws(() => litz.assemble("generic-6502", "NOP\n"), LitzError);
  });
});