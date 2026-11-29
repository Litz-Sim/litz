//! The 8051's encodings: one arm per mnemonic with the operand shapes it
//! accepts, and the parsing that turns an operand's text into one of them.
//!
//! The first pass runs the same code as the second with `strict` off: a
//! forward reference reads as zero and a value that does not fit is truncated
//! rather than refused. No 8051 encoding changes length with its operand, so
//! the sizes the first pass gets are the sizes the second pass writes.

use crate::expr::{self, Env};
use crate::symbols::bit_of;

/// One operand after any expression in it has been evaluated.
pub(crate) enum Op {
    Acc,
    Carry,
    /// `AB`, which the two multiply and divide forms spell out.
    Ab,
    Dptr,
    /// R0 to R7, as the register bank index.
    Reg(u8),
    /// `@R0` and `@R1`.
    Indirect(u8),
    IndirectDptr,
    AplusDptr,
    AplusPc,
    Immediate(i64),
    /// `/bit`, as `ANL C, /P1.0` writes it.
    Negated(Box<Op>),
    /// `byte.bit`, which is a bit address once the byte is known.
    Field(i64, u8),
    Value(i64),
}

pub(crate) fn operand(text: &str, env: &Env) -> Result<Op, String> {
    let text = text.trim();
    if text.is_empty() {
        return Err("an operand is missing".into());
    }
    // Indirect forms are short and fixed, so they are matched with the spaces
    // taken out: `@A + DPTR` and `@A+DPTR` are the same operand.
    let squeezed: String = text.chars().filter(|c| !c.is_whitespace()).collect();
    if squeezed.eq_ignore_ascii_case("A") {
        return Ok(Op::Acc);
    }
    if squeezed.eq_ignore_ascii_case("C") {
        return Ok(Op::Carry);
    }
    if squeezed.eq_ignore_ascii_case("AB") {
        return Ok(Op::Ab);
    }
    if squeezed.eq_ignore_ascii_case("DPTR") {
        return Ok(Op::Dptr);
    }
    if let Some(rest) = squeezed.strip_prefix('@') {
        let upper = rest.to_ascii_uppercase();
        return match upper.as_str() {
            "DPTR" => Ok(Op::IndirectDptr),
            "A+DPTR" => Ok(Op::AplusDptr),
            "A+PC" => Ok(Op::AplusPc),
            _ => match upper.strip_prefix('R') {
                Some(digit) if digit.len() == 1 => match digit.parse::<u8>() {
                    Ok(index) if index < 8 => Ok(Op::Indirect(index)),
                    _ => Err(format!("{text:?} is not an indirect operand")),
                },
                _ => Err(format!("{text:?} is not an indirect operand")),
            },
        };
    }
    if let Some(rest) = text.strip_prefix('#') {
        return Ok(Op::Immediate(expr::evaluate(rest, env)?));
    }
    if let Some(rest) = text.strip_prefix('/') {
        return Ok(Op::Negated(Box::new(operand(rest, env)?)));
    }
    if squeezed.len() == 2 {
        let mut chars = squeezed.chars();
        if let (Some(first), Some(digit)) = (chars.next(), chars.next())
            && (first == 'R' || first == 'r')
            && let Some(index) = digit.to_digit(10)
            && index < 8
        {
            return Ok(Op::Reg(index as u8));
        }
    }
    if let Some((base, bit)) = split_field(text) {
        return Ok(Op::Field(expr::evaluate(base, env)?, bit));
    }
    Ok(Op::Value(expr::evaluate(text, env)?))
}

/// `P1.0` and `0x20.3` split at the last dot; the tail must be one digit in
/// range, so `TABLE.end` and decimal fractions are left alone.
fn split_field(text: &str) -> Option<(&str, u8)> {
    let (base, field) = text.rsplit_once('.')?;
    if base.trim().is_empty() || field.len() != 1 {
        return None;
    }
    let bit = field.chars().next()?.to_digit(10)?;
    if bit > 7 {
        return None;
    }
    Some((base.trim(), bit as u8))
}

/// Encode one instruction at address `at`.
pub(crate) fn encode(mnemonic: &str, ops: &[Op], at: u16, strict: bool) -> Result<Vec<u8>, String> {
    let bytes = match mnemonic {
        "NOP" => {
            arity(ops, 0, mnemonic)?;
            vec![0x00]
        }
        "AJMP" | "ACALL" => {
            arity(ops, 1, mnemonic)?;
            let (page, low) = addr11(&ops[0], at, strict)?;
            let base = if mnemonic == "AJMP" { 0x01 } else { 0x11 };
            vec![base | (page << 5), low]
        }
        "LJMP" | "LCALL" => {
            arity(ops, 1, mnemonic)?;
            let (high, low) = addr16(&ops[0], strict)?;
            vec![if mnemonic == "LJMP" { 0x02 } else { 0x12 }, high, low]
        }
        "RR" | "RRC" | "RL" | "RLC" => {
            arity(ops, 1, mnemonic)?;
            is_acc(&ops[0], mnemonic)?;
            vec![match mnemonic {
                "RR" => 0x03,
                "RRC" => 0x13,
                "RL" => 0x23,
                _ => 0x33,
            }]
        }
        "INC" => {
            arity(ops, 1, mnemonic)?;
            match &ops[0] {
                Op::Acc => vec![0x04],
                Op::Dptr => vec![0xA3],
                Op::Indirect(n) => vec![0x06 | n],
                Op::Reg(n) => vec![0x08 | n],
                other => vec![0x05, direct(other, strict)?],
            }
        }
        "DEC" => {
            arity(ops, 1, mnemonic)?;
            match &ops[0] {
                Op::Acc => vec![0x14],
                Op::Indirect(n) => vec![0x16 | n],
                Op::Reg(n) => vec![0x18 | n],
                other => vec![0x15, direct(other, strict)?],
            }
        }
        "ADD" | "ADDC" | "SUBB" | "ORL" | "ANL" | "XRL" => {
            arity(ops, 2, mnemonic)?;
            // The forms with A first share a base that steps by four per
            // addressing mode; ORL, ANL and XRL also have forms with the
            // direct address first, at their own opcodes.
            let a_base = match mnemonic {
                "ADD" => 0x24,
                "ADDC" => 0x34,
                "SUBB" => 0x94,
                "ORL" => 0x44,
                "ANL" => 0x54,
                _ => 0x64,
            };
            let direct_first = match mnemonic {
                "ORL" => Some(0x42),
                "ANL" => Some(0x52),
                "XRL" => Some(0x62),
                _ => None,
            };
            match (&ops[0], &ops[1]) {
                // `ANL C, bit`, `ANL C, /bit`, and the same pair for ORL.
                (Op::Carry, second) if mnemonic == "ANL" || mnemonic == "ORL" => {
                    let (value, inverted) = match second {
                        Op::Negated(inner) => (bit(inner, strict)?, true),
                        other => (bit(other, strict)?, false),
                    };
                    let opcode = match (mnemonic, inverted) {
                        ("ANL", false) => 0x82,
                        ("ANL", true) => 0xB0,
                        ("ORL", false) => 0x72,
                        _ => 0xA0,
                    };
                    vec![opcode, value]
                }
                (Op::Acc, second) => match second {
                    Op::Immediate(value) => {
                        vec![a_base, value8(*value, strict, "the immediate")?]
                    }
                    Op::Indirect(n) => vec![(a_base + 0x02) | n],
                    Op::Reg(n) => vec![(a_base + 0x04) | n],
                    other => vec![a_base + 0x01, direct(other, strict)?],
                },
                (first, Op::Acc) => match direct_first {
                    Some(base) => vec![base, direct(first, strict)?],
                    None => return Err(format!("{mnemonic} has no form with A second")),
                },
                (first, Op::Immediate(value)) => match direct_first {
                    Some(base) => vec![
                        base + 1,
                        direct(first, strict)?,
                        value8(*value, strict, "the immediate")?,
                    ],
                    None => return Err(format!("{mnemonic} has no form with a direct address")),
                },
                _ => return Err(format!("{mnemonic} needs `A` and one operand")),
            }
        }
        "MUL" | "DIV" => {
            arity(ops, 1, mnemonic)?;
            match &ops[0] {
                Op::Ab => vec![if mnemonic == "MUL" { 0xA4 } else { 0x84 }],
                _ => return Err(format!("{mnemonic} needs `AB`")),
            }
        }
        "DA" | "SWAP" => {
            arity(ops, 1, mnemonic)?;
            is_acc(&ops[0], mnemonic)?;
            vec![if mnemonic == "DA" { 0xD4 } else { 0xC4 }]
        }
        "MOV" => {
            arity(ops, 2, mnemonic)?;
            match (&ops[0], &ops[1]) {
                (Op::Dptr, Op::Immediate(value)) => {
                    let (high, low) = value16(*value, strict)?;
                    vec![0x90, high, low]
                }
                (Op::Carry, other) => vec![0xA2, bit(other, strict)?],
                (other, Op::Carry) => vec![0x92, bit(other, strict)?],
                (Op::Acc, Op::Immediate(value)) => {
                    vec![0x74, value8(*value, strict, "the immediate")?]
                }
                (Op::Acc, Op::Indirect(n)) => vec![0xE6 | n],
                (Op::Acc, Op::Reg(n)) => vec![0xE8 | n],
                (Op::Acc, other) => vec![0xE5, direct(other, strict)?],
                (Op::Indirect(n), Op::Acc) => vec![0xF6 | n],
                (Op::Indirect(n), Op::Immediate(value)) => {
                    vec![0x76 | n, value8(*value, strict, "the immediate")?]
                }
                (Op::Indirect(n), other) => vec![0xA6 | n, direct(other, strict)?],
                (Op::Reg(n), Op::Acc) => vec![0xF8 | n],
                (Op::Reg(n), Op::Immediate(value)) => {
                    vec![0x78 | n, value8(*value, strict, "the immediate")?]
                }
                (Op::Reg(n), other) => vec![0xA8 | n, direct(other, strict)?],
                (other, Op::Acc) => vec![0xF5, direct(other, strict)?],
                (other, Op::Indirect(n)) => vec![0x86 | n, direct(other, strict)?],
                (other, Op::Reg(n)) => vec![0x88 | n, direct(other, strict)?],
                (other, Op::Immediate(value)) => vec![
                    0x75,
                    direct(other, strict)?,
                    value8(*value, strict, "the immediate")?,
                ],
                // `MOV dst, src` is the one form whose bytes run the other
                // way round: the source is encoded first.
                (dst, src) => vec![0x85, direct(src, strict)?, direct(dst, strict)?],
            }
        }
        "MOVX" => {
            arity(ops, 2, mnemonic)?;
            match (&ops[0], &ops[1]) {
                (Op::Acc, Op::IndirectDptr) => vec![0xE0],
                (Op::Acc, Op::Indirect(n)) => vec![0xE2 | n],
                (Op::IndirectDptr, Op::Acc) => vec![0xF0],
                (Op::Indirect(n), Op::Acc) => vec![0xF2 | n],
                _ => return Err("MOVX moves A to or from @DPTR or @R0/@R1".into()),
            }
        }
        "MOVC" => {
            arity(ops, 2, mnemonic)?;
            is_acc(&ops[0], mnemonic)?;
            match &ops[1] {
                Op::AplusDptr => vec![0x93],
                Op::AplusPc => vec![0x83],
                _ => return Err("MOVC reads @A+DPTR or @A+PC".into()),
            }
        }
        "PUSH" | "POP" => {
            arity(ops, 1, mnemonic)?;
            vec![
                if mnemonic == "PUSH" { 0xC0 } else { 0xD0 },
                direct(&ops[0], strict)?,
            ]
        }
        "XCH" => {
            arity(ops, 2, mnemonic)?;
            is_acc(&ops[0], mnemonic)?;
            match &ops[1] {
                Op::Indirect(n) => vec![0xC6 | n],
                Op::Reg(n) => vec![0xC8 | n],
                other => vec![0xC5, direct(other, strict)?],
            }
        }
        "XCHD" => {
            arity(ops, 2, mnemonic)?;
            is_acc(&ops[0], mnemonic)?;
            match &ops[1] {
                Op::Indirect(n) => vec![0xD6 | n],
                _ => return Err("XCHD exchanges with @R0 or @R1".into()),
            }
        }
        "SETB" | "CLR" | "CPL" => set_clear_complement(mnemonic, ops, strict)?,
        "JMP" => {
            arity(ops, 1, mnemonic)?;
            match &ops[0] {
                Op::AplusDptr => vec![0x73],
                _ => return Err("JMP takes @A+DPTR".into()),
            }
        }
        "RET" => {
            arity(ops, 0, mnemonic)?;
            vec![0x22]
        }
        "RETI" => {
            arity(ops, 0, mnemonic)?;
            vec![0x32]
        }
        "JC" | "JNC" | "JZ" | "JNZ" | "SJMP" => {
            arity(ops, 1, mnemonic)?;
            vec![
                match mnemonic {
                    "JC" => 0x40,
                    "JNC" => 0x50,
                    "JZ" => 0x60,
                    "JNZ" => 0x70,
                    _ => 0x80,
                },
                relative(&ops[0], at, 2, strict)?,
            ]
        }
        "JB" | "JNB" | "JBC" => {
            arity(ops, 2, mnemonic)?;
            vec![
                match mnemonic {
                    "JB" => 0x20,
                    "JNB" => 0x30,
                    _ => 0x10,
                },
                bit(&ops[0], strict)?,
                relative(&ops[1], at, 3, strict)?,
            ]
        }
        "CJNE" => {
            arity(ops, 3, mnemonic)?;
            let offset = relative(&ops[2], at, 3, strict)?;
            match &ops[0] {
                Op::Acc => match &ops[1] {
                    Op::Immediate(value) => {
                        vec![0xB4, value8(*value, strict, "the immediate")?, offset]
                    }
                    other => vec![0xB5, direct(other, strict)?, offset],
                },
                Op::Indirect(n) => match &ops[1] {
                    Op::Immediate(value) => {
                        vec![0xB6 | n, value8(*value, strict, "the immediate")?, offset]
                    }
                    _ => return Err("CJNE compares @R0/@R1 with an immediate".into()),
                },
                Op::Reg(n) => match &ops[1] {
                    Op::Immediate(value) => {
                        vec![0xB8 | n, value8(*value, strict, "the immediate")?, offset]
                    }
                    _ => return Err("CJNE compares Rn with an immediate".into()),
                },
                _ => return Err("CJNE compares A, @R0/@R1 or Rn".into()),
            }
        }
        "DJNZ" => {
            arity(ops, 2, mnemonic)?;
            let offset = relative(&ops[1], at, if regish(&ops[0]) { 2 } else { 3 }, strict)?;
            match &ops[0] {
                Op::Reg(n) => vec![0xD8 | n, offset],
                other => vec![0xD5, direct(other, strict)?, offset],
            }
        }
        "DB" => {
            let mut out = Vec::new();
            for op in ops {
                out.push(value8(value_of(op)?, strict, "the data byte")?);
            }
            out
        }
        _ => return Err(format!("{mnemonic} is not an instruction this chip has")),
    };
    Ok(bytes)
}

/// `SETB`, `CLR` and `CPL` take the carry bit or a bit, and `CLR` and `CPL`
/// also take `A`.
fn set_clear_complement(mnemonic: &str, ops: &[Op], strict: bool) -> Result<Vec<u8>, String> {
    arity(ops, 1, mnemonic)?;
    let bytes = match (&ops[0], mnemonic) {
        (Op::Acc, "CLR") => vec![0xE4],
        (Op::Acc, "CPL") => vec![0xF4],
        (Op::Carry, "SETB") => vec![0xD3],
        (Op::Carry, "CLR") => vec![0xC3],
        (Op::Carry, "CPL") => vec![0xB3],
        (other, "SETB") => vec![0xD2, bit(other, strict)?],
        (other, "CLR") => vec![0xC2, bit(other, strict)?],
        (other, _) => vec![0xB2, bit(other, strict)?],
    };
    Ok(bytes)
}

fn arity(ops: &[Op], want: usize, mnemonic: &str) -> Result<(), String> {
    if ops.len() == want {
        Ok(())
    } else {
        Err(format!(
            "{mnemonic} takes {want} operand{}, not {}",
            if want == 1 { "" } else { "s" },
            ops.len()
        ))
    }
}

fn is_acc(op: &Op, mnemonic: &str) -> Result<(), String> {
    match op {
        Op::Acc => Ok(()),
        _ => Err(format!("{mnemonic} works on A")),
    }
}

fn value_of(op: &Op) -> Result<i64, String> {
    match op {
        Op::Value(value) => Ok(*value),
        _ => Err("a value is expected".into()),
    }
}

fn regish(op: &Op) -> bool {
    matches!(op, Op::Reg(_))
}

fn value8(value: i64, strict: bool, what: &str) -> Result<u8, String> {
    if !strict {
        return Ok(value as u8);
    }
    if (-128..=255).contains(&value) {
        Ok(value as u8)
    } else {
        Err(format!("{what} {value} does not fit in a byte"))
    }
}

fn value16(value: i64, strict: bool) -> Result<(u8, u8), String> {
    if strict && !(-32768..=65535).contains(&value) {
        return Err(format!("{value} does not fit in two bytes"));
    }
    let value = value as u16;
    Ok(((value >> 8) as u8, value as u8))
}

fn direct(op: &Op, strict: bool) -> Result<u8, String> {
    match op {
        Op::Value(value) => value8(*value, strict, "the direct address"),
        Op::Field(..) => Err("a bit cannot be used as a direct address".into()),
        _ => Err("a direct address is expected".into()),
    }
}

fn bit(op: &Op, strict: bool) -> Result<u8, String> {
    match op {
        Op::Field(byte, bit) => {
            let value = bit_of(*byte, *bit);
            match (strict, value) {
                (true, value) => value,
                // The first pass has no labels yet, so `FLAG.0` reads as
                // `0x00.0`; the shape is all it needs.
                (false, _) => Ok(0),
            }
        }
        Op::Value(value) => value8(*value, strict, "the bit address"),
        _ => Err("a bit is expected".into()),
    }
}

fn relative(op: &Op, at: u16, len: u16, strict: bool) -> Result<u8, String> {
    let Op::Value(target) = op else {
        return Err("a target address is expected".into());
    };
    let next = i64::from(at) + i64::from(len);
    let offset = target - next;
    if !strict {
        return Ok(offset as u8);
    }
    if (-128..=127).contains(&offset) {
        Ok(offset as u8)
    } else {
        let distance = *target as u16;
        Err(format!(
            "{distance:#06x} is {offset} bytes from here, past the -128 to 127 a relative jump reaches"
        ))
    }
}

/// `AJMP` and `ACALL` carry eleven bits and stay inside the 2 KiB page the
/// instruction after them is in; they return the page bits and the low byte.
fn addr11(op: &Op, at: u16, strict: bool) -> Result<(u8, u8), String> {
    let Op::Value(target) = op else {
        return Err("a target address is expected".into());
    };
    let target = *target;
    let next = u32::from(at) + 2;
    if strict && ((target as u32) & !0x7FF) != (next & !0x7FF) {
        return Err(format!(
            "{:#06x} is on another 2 KiB page than the instruction after this one",
            target as u32
        ));
    }
    let value = target as u16;
    Ok((((value >> 8) & 0x07) as u8, value as u8))
}

fn addr16(op: &Op, strict: bool) -> Result<(u8, u8), String> {
    let Op::Value(value) = op else {
        return Err("a target address is expected".into());
    };
    value16(*value, strict)
}
