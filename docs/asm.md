# Litz Asm

`litz-asm` turns one hand-written source file into the flat image a board boots. It is a workspace crate with no dependencies, and the same code is compiled into the Rust library and into the WebAssembly module behind `@litz-sim/litz`, so a source assembles to the same bytes in a test, in Node and in a browser.

The instruction set it knows is the 8051's, for the STC89C52RC. One file is one program: labels, equates, five directives and the chip's own instructions, with the part's special function registers and bit names already defined. There is no linker, no macro processor and no include path, and that is deliberate: an image that a test commits is the image the assembler printed.

## What it produces

`assemble` returns an `Image`:

```rust
pub struct Image {
    pub bytes: Vec<u8>,
    pub symbols: Vec<(String, u32)>,
}
```

`bytes` starts at address zero and ends at the last byte the program wrote. A gap left by `.org` is filled with `0xFF`, which is what erased flash reads as. A reservation made by `.ds` is filled with zeroes, because it is part of the image rather than a hole before it. The image may not exceed the chip's code size, 8192 bytes on the STC89C52RC, and a program that would is refused instead of truncated.

`symbols` carries every label and equate, in name order, with the value each stands for.

The bytes are a raw binary. The 8051 backend accepts either a raw binary or Intel HEX text (it detects HEX from a leading `:`), so `Image::bytes` can be written to disk and named by `firmware` with no conversion step. The assembler does not emit Intel HEX itself.

The instruction tables are checked in both directions: a test in `crates/litz-asm/tests/assemble.rs` runs every one of the 256 opcode bytes through the 8051 disassembler and back through the assembler, and requires the same bytes out.

## A first program

```asm
; Hold P1.0 high, so the LED on it stays lit.
start:
    SETB P1.0
here:
    SJMP here
```

For the STC89C52RC this assembles to four bytes:

| Address | Bytes | Instruction |
|---|---|---|
| `0x0000` | `D2 90` | `SETB P1.0`, bit 0 of port 1 |
| `0x0002` | `80 FE` | `SJMP here`, a jump to itself |

The symbols are `start = 0x0000` and `here = 0x0002`. A project that boots those bytes needs a board, an LED on P1.0, and a manifest naming the image:

```json
{
  "version": 1,
  "parts": [
    { "id": "mcu", "type": "board-stc89c52", "attrs": {} },
    { "id": "r1", "type": "litz-resistor", "attrs": { "value": "220" } },
    { "id": "led1", "type": "litz-led", "attrs": { "color": "red" } }
  ],
  "connections": [
    ["mcu:P1.0", "r1:1", "red", []],
    ["r1:2", "led1:A", "red", []],
    ["led1:C", "mcu:GND.1", "black", []]
  ]
}
```

```toml
[project]
diagram = "diagram.json"

[sim]
firmware = "firmware/blink.bin"

[[test]]
name = "P1.0 lights the LED"
timeout = "1s"
expect_state = "led1:on"
```

With `firmware/blink.bin` holding `D2 90 80 FE`, `litz test blink` prints one passing test. The board's header names P0.0 through P3.7, and the manifest maps P1.0 to GPIO 8, which is the number a probe or a test state uses.

## Two more programs

A loop with a counter, which toggles the pin each time the counter runs out:

```asm
start:
    CPL P1.0
    MOV R7, #0
delay:
    DJNZ R7, delay
    SJMP start
```

| Address | Bytes | Instruction |
|---|---|---|
| `0x0000` | `B2 90` | `CPL P1.0` |
| `0x0002` | `7F 00` | `MOV R7, #0`, which makes the loop run 256 times |
| `0x0004` | `DF FE` | `DJNZ R7, delay`, back to `0x0004` |
| `0x0006` | `80 F8` | `SJMP start`, back to `0x0000` |

The two negative offsets are what a label behind the branch costs: `0x0004` minus the address after the two-byte instruction is -2, and `0x0000` minus `0x0008` is -8.

A table read, using the data pointer and a label as its address:

```asm
    MOV DPTR, #table
    CLR A
    MOVC A, @A+DPTR
table:
    .db 'A', 'B', 0
```

| Address | Bytes | Instruction |
|---|---|---|
| `0x0000` | `90 00 05` | `MOV DPTR, #table` |
| `0x0003` | `E4` | `CLR A` |
| `0x0004` | `93` | `MOVC A, @A+DPTR`, loading `'A'` |
| `0x0005` | `41 42 00` | `.db 'A', 'B', 0` |

The `.db` line is data rather than code, but it occupies addresses like anything else, which is why the label lands at `0x0005`.

## The shape of a line

A line is a label, an equate, a directive or an instruction, followed by an optional comment.

| Part | Written as | Notes |
|---|---|---|
| Label | `name:` | The colon must follow the name with no space. A line may hold a label and a body, or a label alone. |
| Equate | `NAME EQU expression` or `NAME = expression` | Resolved where it is written. |
| Comment | `; ...` | A `;` inside a character literal is part of the literal. |
| Directive | `.org`, `.db`, `.byte`, `.dw`, `.word`, `.ds`, `.end` | The bare spellings `ORG`, `DB`, `DW`, `DS` and `END` work too. `.BYTE` and `.WORD` need the dot. |
| Instruction | `mnemonic operands` | Mnemonics and directives are case-insensitive. |

Label names start with an ASCII letter or `_` and continue with letters, digits or `_`. Label and equate names are case-sensitive, so `count` and `COUNT` are two names. The part's built-in names are matched without regard to case, which is why `mov a, p1` works as well as `MOV A, P1`.

A label marks the address the line assembles at. It may be the only thing on its line, and any number of labels may share an address. An equate is a name for a number and takes no space in the image; it is evaluated at the point it is written, so it may use names defined above it and not below it.

### Directives

| Directive | Effect |
|---|---|
| `.org expression` | Moves the assembly address. The value must be between 0 and the code size. Moving forward leaves an unprogrammed gap; moving backward is allowed only into that gap, because writing over bytes already emitted is refused on the line that would do it. |
| `.db expression, ...` | Emits one byte per expression, each in the range -128 to 255. A negative value is the same byte as its two's complement. |
| `.dw expression, ...` | Emits two bytes per expression, high byte first, each in the range -32768 to 65535. |
| `.ds expression` | Reserves that many zeroed bytes in the image. The length must be known when the line is read (no forward labels) and is capped at 65536. |
| `.end` | Stops assembly. Lines after it are ignored, and a file with no code before it is still refused. |

## Expressions

An operand or directive argument is an expression of 64-bit signed integers, evaluated with wrapping arithmetic and then range-checked by whatever consumes it. That is how `MOV A, #-1` and `MOV A, #0xFF` produce the same byte.

A term is a decimal number, a hexadecimal number such as `0xFF`, a binary number such as `0b1010`, a character literal, `$` for the address the line starts at, or a name. Parentheses group.

| Operator | Precedence | Meaning |
|---|---|---|
| `\|` | 1 | bitwise or |
| `^` | 2 | bitwise exclusive or |
| `&` | 3 | bitwise and |
| `<<`, `>>` | 4 | shift left, shift right |
| `+`, `-` | 5 | add, subtract |
| `*`, `/`, `%` | 6 | multiply, divide, remainder |

Unary `-`, `+` and `~` bind tighter than any binary operator. Division is integer division that truncates toward zero, and a division or remainder by zero is an error on the line. There are no comparison or logical operators, no floating point, and no suffixes such as `h` or `b`.

A character literal is a single byte: `'A'`, `'0'`, `'\n'`, `'\r'`, `'\t'`, `'\0'`, `'\\'` and `'\''`. Backslash followed by any other character stands for that character, so `'\z'` is the byte for `z`.

## The names the part defines

The STC89C52RC's special function registers are available by name without declaring anything, and each resolves to its direct address.

| Name | Address | Name | Address | Name | Address |
|---|---|---|---|---|---|
| `P0` | `0x80` | `SP` | `0x81` | `DPL` | `0x82` |
| `DPH` | `0x83` | `DPL1` | `0x84` | `DPH1` | `0x85` |
| `PCON` | `0x87` | `TCON` | `0x88` | `TMOD` | `0x89` |
| `TL0` | `0x8A` | `TL1` | `0x8B` | `TH0` | `0x8C` |
| `TH1` | `0x8D` | `AUXR` | `0x8E` | `P1` | `0x90` |
| `SCON` | `0x98` | `SBUF` | `0x99` | `P2` | `0xA0` |
| `AUXR1` | `0xA2` | `IE` | `0xA8` | `P3` | `0xB0` |
| `IPH` | `0xB7` | `IP` | `0xB8` | `XICON` | `0xC0` |
| `WDT_CONTR` | `0xC1` | `T2CON` | `0xC8` | `T2MOD` | `0xC9` |
| `RCAP2L` | `0xCA` | `RCAP2H` | `0xCB` | `TL2` | `0xCC` |
| `TH2` | `0xCD` | `PSW` | `0xD0` | `ACC` | `0xE0` |
| `P4` | `0xE8` | `B` | `0xF0` | | |

The bit names resolve to bit addresses, which are a separate space from the byte addresses even when the numbers coincide.

| Register | Bits |
|---|---|
| `TCON` | `IT0` `0x88`, `IE0` `0x89`, `IT1` `0x8A`, `IE1` `0x8B`, `TR0` `0x8C`, `TF0` `0x8D`, `TR1` `0x8E`, `TF1` `0x8F` |
| `SCON` | `RI` `0x98`, `TI` `0x99`, `RB8` `0x9A`, `TB8` `0x9B`, `REN` `0x9C`, `SM2` `0x9D`, `SM1` `0x9E`, `SM0` `0x9F` |
| `IE` | `EX0` `0xA8`, `ET0` `0xA9`, `EX1` `0xAA`, `ET1` `0xAB`, `ES` `0xAC`, `EA` `0xAF` |
| `IP` | `PX0` `0xB8`, `PT0` `0xB9`, `PX1` `0xBA`, `PT1` `0xBB`, `PS` `0xBC` |
| `T2CON` | `CP_RL2` `0xC8`, `C_T2` `0xC9`, `TR2` `0xCA`, `EXEN2` `0xCB`, `TCLK` `0xCC`, `RCLK` `0xCD`, `EXF2` `0xCE`, `TF2` `0xCF` |
| `PSW` | `P` `0xD0` (parity), `OV` `0xD2`, `RS0` `0xD3`, `RS1` `0xD4`, `F0` `0xD5`, `AC` `0xD6`, `CY` `0xD7` |

A label or equate with the same spelling shadows the built-in name, so a program may call its own table `P1` if it means to. The name `P` in `PSW` is the parity bit; port 0 is spelled `P0`.

A bit is written `byte.bit`, for example `P1.0` or `0x20.3`. Only two ranges are bit addressable: the 16 bytes at `0x20` to `0x2F`, whose bits address from 0, and a special function register at `0x80` or above whose address is a multiple of 8, whose bits address from the byte's own address. `0x30.0` is refused with `0x30.0 is not bit addressable; only 0x20 to 0x2f and the SFRs at 0x80 and up are`. The bit after the dot must be a single digit from 0 to 7, so `TABLE.end` is not mistaken for a field.

## Operand forms

| Form | Examples |
|---|---|
| Accumulator | `A` |
| Carry | `C` |
| Multiply/divide pair | `AB` |
| Data pointer | `DPTR` |
| Register | `R0` to `R7` |
| Indirect register | `@R0`, `@R1` |
| Indirect data pointer | `@DPTR` |
| Table reads | `@A+DPTR`, `@A+PC` |
| Immediate | `#3`, `#0xFF`, `#COUNT`, `#-1` |
| Direct address | `0x30`, `P1`, `TABLE` |
| Bit | `P1.0`, `TR0`, `0x20.3`, `/P1.0` (in `ANL C` and `ORL C`) |

Whitespace inside `@A + DPTR` is ignored, so both spellings are one operand. A direct address must be a plain expression; a bit cannot be used where a byte address is expected, and the error says so.

## The instruction set

The assembler accepts exactly the mnemonics below. Anything else, including a spelling from another 8051 family member or another ISA, is refused with `<NAME> is not an instruction this chip has`.

### Data transfer

| Mnemonic | Forms |
|---|---|
| `MOV` | `A, #imm`, `A, direct`, `A, @Ri`, `A, Rn`, `Rn, #imm`, `Rn, A`, `Rn, direct`, `@Ri, #imm`, `@Ri, A`, `@Ri, direct`, `direct, #imm`, `direct, A`, `direct, @Ri`, `direct, Rn`, `direct, direct`, `DPTR, #imm16`, `C, bit`, `bit, C` |
| `MOVX` | `A, @DPTR`, `A, @Ri`, `@DPTR, A`, `@Ri, A` |
| `MOVC` | `A, @A+DPTR`, `A, @A+PC` |
| `PUSH`, `POP` | `direct` |
| `XCH` | `A, @Ri`, `A, Rn`, `A, direct` |
| `XCHD` | `A, @Ri` |

`MOV direct, direct` is the one form whose two operand bytes run the other way round: the source is encoded first. `MOV 0x30, 0x40` writes `85 40 30`.

### Arithmetic and logic

| Mnemonic | Forms |
|---|---|
| `ADD`, `ADDC`, `SUBB` | `A, #imm`, `A, direct`, `A, @Ri`, `A, Rn` |
| `INC` | `A`, `direct`, `@Ri`, `Rn`, `DPTR` |
| `DEC` | `A`, `direct`, `@Ri`, `Rn` |
| `MUL`, `DIV` | `AB` |
| `DA`, `SWAP`, `RR`, `RRC`, `RL`, `RLC` | `A` |
| `ANL`, `ORL`, `XRL` | `A, #imm`, `A, direct`, `A, @Ri`, `A, Rn`, `direct, A`, `direct, #imm` |
| `ANL`, `ORL` | `C, bit`, `C, /bit` |

`XRL` has no carry form. `ADDC` and `SUBB` have no form with the direct address first.

### Bits

| Mnemonic | Forms |
|---|---|
| `SETB` | `C`, `bit` |
| `CLR` | `A`, `C`, `bit` |
| `CPL` | `A`, `C`, `bit` |

### Control transfer

| Mnemonic | Forms | Reach |
|---|---|---|
| `AJMP`, `ACALL` | `target` | The same 2 KiB page as the instruction after it |
| `LJMP`, `LCALL` | `target` | Anywhere in the 8 KiB code |
| `SJMP`, `JC`, `JNC`, `JZ`, `JNZ` | `target` | -128 to 127 bytes from the next instruction |
| `JB`, `JNB`, `JBC` | `bit, target` | -128 to 127 bytes from the next instruction |
| `CJNE` | `A, #imm, target`, `A, direct, target`, `@Ri, #imm, target`, `Rn, #imm, target` | -128 to 127 bytes from the next instruction |
| `DJNZ` | `Rn, target`, `direct, target` | -128 to 127 bytes from the next instruction |
| `JMP` | `@A+DPTR` | The address in the data pointer plus the accumulator |
| `RET`, `RETI`, `NOP` | none | |

A relative branch whose target is out of reach is refused rather than wrapped:

```text
line 2: 0x0300 is 510 bytes from here, past the -128 to 127 a relative jump reaches
```

`AJMP` and `ACALL` carry eleven address bits and must stay on the 2 KiB page that contains the instruction after them; a target elsewhere is refused with `0x0000 is on another 2 KiB page than the instruction after this one`. `SJMP $` is the shortest endless loop, and `SJMP $+2` jumps to the instruction after it.

## How the two passes work

Assembly runs the source twice.

The first pass walks every line, defines each label at the address reached so far, evaluates each equate against the names already known, and encodes every instruction only to learn its length. A forward reference reads as zero there, which is safe because no 8051 encoding changes length with the value of its operand. Directives that change the layout, `.org` and `.ds`, must have a value the first pass can compute; a forward label in either is an error.

If the first pass found any problem, the source is reported and nothing is written. Otherwise the second pass runs with every label known, writes the bytes, and is where range checks, relative reach, page reach and overlap are enforced. The errors from a pass are returned together, each with the line it belongs to; a first-pass error ends assembly before the second pass begins.

## Errors

A source that does not assemble returns `Vec<Diagnostic>`; no partial image is returned. A diagnostic prints as `line N: message`, and line 0 means the problem belongs to the file rather than one line.

| Message | Cause |
|---|---|
| `"NOWHERE" is not defined` | A name no label or equate defines. |
| `FROB is not an instruction this chip has` | A mnemonic the encoder does not carry. |
| `NOP takes 0 operands, not 1` | Wrong operand count for the mnemonic. |
| `the immediate 256 does not fit in a byte` | An immediate outside -128 to 255. |
| `0x0000 is on another 2 KiB page than the instruction after this one` | `AJMP` or `ACALL` out of page. |
| `0x0300 is 510 bytes from here, past the -128 to 127 a relative jump reaches` | A relative branch out of reach. |
| `"here" is defined twice` | Two labels or equates with the same name. |
| `the code here overlaps what 0x0101 already holds` | `.org` moved back over bytes already written. |
| `.org` is past the end of the code | An address past 8192. |
| `the program does not fit in the code` | The last byte would pass 8192. |
| `0x30.0 is not bit addressable; only 0x20 to 0x2f and the SFRs at 0x80 and up are` | A bit field on a byte with no bit space. |
| `a division by zero` | The expression divides by zero. |
| `the source has no code in it` | Nothing emitted a byte; reported on line 0. |

The messages are the whole interface: there is no error code and no severity, because assembly either produces an image or does not. A host that wants to place them in an editor reads `line` and `message`.

## From Rust

```rust
use litz_asm::{assemble, Chip};

let source = "\
start:
    SETB P1.0
here:
    SJMP here
";
let image = assemble(Chip::parse("stc89c52").unwrap(), source)
    .map_err(|errors| errors.iter().map(ToString::to_string).collect::<Vec<_>>().join("\n"))?;
std::fs::write("blink/firmware/blink.bin", &image.bytes)?;
for (name, value) in &image.symbols {
    println!("{name} = {value:#06x}");
}
```

`Chip::parse` accepts `stc89c52` and `stc89c52rc` in any case and returns `None` for any other name. `Chip::code_size` returns 8192. `assemble` takes the parsed chip, not a board manifest or a module, because the instruction set belongs to the chip.

## From JavaScript

`@litz-sim/litz` exposes the same assembler as a synchronous method:

```js
const report = litz.assemble("stc89c52", source);
if (report.diagnostics.length > 0) {
  for (const { line, message } of report.diagnostics) {
    console.error(`line ${line}: ${message}`);
  }
} else {
  const session = litz.createSession({ diagram, app: report.bytes });
}
```

The report is `{ bytes, symbols, diagnostics }`, where `bytes` is a `Uint8Array`, `symbols` is `{ name, value }[]` in name order and `diagnostics` is `{ line, message }[]` with the same counting from 1 and 0 for the whole file. A source that does not assemble is a report with diagnostics, not an exception; only an unknown chip name throws `LitzError`. The bytes can be handed straight to `createSession` as `app` (see the [JavaScript reference](javascript.md)).

## What it does not do

`litz-asm` assembles one file for one chip family. It has no linker and no relocation, and no object file or symbol table beyond the returned `symbols` list; no macros, includes, conditional assembly or local labels; no expression operators beyond the table above; and no floating-point or string directives beyond single-character literals. It emits raw bytes, not Intel HEX, ELF or a bootable ESP image.

The language is shaped so that the first pass can size every line without knowing forward labels. Adding an ISA whose encoding length depends on its operand, such as a compressed/wide pair or an immediate whose width follows its value, needs more than a new encoder table: either a first pass that resolves widths without writing bytes, or a relaxation loop. [Writing an ISA core](cores.md#teaching-the-assembler-your-isa) covers adding a chip to the crate; this page describes the language a source is written in.
