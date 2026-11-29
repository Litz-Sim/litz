//! Assemble hand-written machine code into the flat image a board runs.
//!
//! One source file is one program: labels, `EQU`, `.org`, `.db`, `.dw`,
//! `.ds`, and the chip's own instruction set. The image starts at address
//! zero, the gap `.org` leaves is unprogrammed (`0xFF`, what erased flash
//! reads as) and the file ends at the last byte the program wrote.
//!
//! Assembly runs twice. The first pass fixes every label's address, which
//! needs each line's length and so runs the same encoder the second pass does
//! with forward references reading as zero; no 8051 encoding changes length
//! with its operand, so the sizes hold. The second pass, with every label
//! known, writes the bytes and is the one that reports an operand that does
//! not fit.

mod expr;
mod isa8051;
mod symbols;

use std::collections::BTreeMap;
use std::fmt;

use expr::Env;
use isa8051::Op;

/// Something the source got wrong, on the line it is written.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub line: usize,
    pub message: String,
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "line {}: {}", self.line, self.message)
    }
}

/// An assembled program, ready to be loaded as the board's flash image.
#[derive(Clone, Debug)]
pub struct Image {
    /// The bytes of code, from address zero.
    pub bytes: Vec<u8>,
    /// Every label and equate the program defined, in name order.
    pub symbols: Vec<(String, u32)>,
}

/// The chips this crate can assemble for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Chip {
    Stc89c52,
}

impl Chip {
    /// The chip a board's manifest names, in any case.
    pub fn parse(name: &str) -> Option<Chip> {
        match name.trim().to_ascii_lowercase().as_str() {
            "stc89c52" | "stc89c52rc" => Some(Chip::Stc89c52),
            _ => None,
        }
    }

    /// How many bytes of code the part has, which is the highest address a
    /// program can reach.
    pub fn code_size(self) -> u32 {
        match self {
            Chip::Stc89c52 => 8192,
        }
    }
}

pub fn assemble(chip: Chip, source: &str) -> Result<Image, Vec<Diagnostic>> {
    let (lines, mut errors) = parse(source);
    let symbols = first_pass(&lines, chip, &mut errors);
    if !errors.is_empty() {
        return Err(errors);
    }
    let mut image = Vec::new();
    let mut at: u32 = 0;
    for line in &lines {
        match &line.body {
            Body::Empty => {}
            Body::End => break,
            Body::Org(text) => match resolve(text, &symbols, at, false) {
                Ok(value) => match u32::try_from(value) {
                    Ok(value) if value <= chip.code_size() => at = value,
                    _ => errors.push(diagnostic(line, "`.org` is past the end of the code")),
                },
                Err(message) => errors.push(diagnostic(line, &message)),
            },
            body => match body_bytes(body, &symbols, at, true) {
                Ok(bytes) => {
                    let start = at as usize;
                    if start < image.len() {
                        errors.push(diagnostic(
                            line,
                            &format!("the code here overlaps what 0x{start:04X} already holds"),
                        ));
                    } else if (start + bytes.len()) as u32 > chip.code_size() {
                        errors.push(diagnostic(line, "the program does not fit in the code"));
                    } else {
                        image.resize(start, 0xFF);
                        image.extend_from_slice(&bytes);
                        at += bytes.len() as u32;
                    }
                }
                Err(message) => errors.push(diagnostic(line, &message)),
            },
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    if image.is_empty() {
        return Err(vec![Diagnostic {
            line: 0,
            message: "the source has no code in it".into(),
        }]);
    }
    Ok(Image {
        bytes: image,
        symbols: symbols.into_iter().collect(),
    })
}

fn diagnostic(line: &Line, message: &str) -> Diagnostic {
    Diagnostic {
        line: line.number,
        message: message.to_string(),
    }
}

// ---------------------------------------------------------------- the lines

struct Line {
    number: usize,
    label: Option<String>,
    equate: Option<(String, String)>,
    body: Body,
}

enum Body {
    Empty,
    Instruction {
        mnemonic: String,
        operands: Vec<String>,
    },
    /// `.db` and `DB`.
    Data(Vec<String>),
    Word(Vec<String>),
    Space(String),
    Org(String),
    End,
}

fn parse(source: &str) -> (Vec<Line>, Vec<Diagnostic>) {
    let mut lines = Vec::new();
    let mut errors = Vec::new();
    for (index, raw) in source.lines().enumerate() {
        let number = index + 1;
        match parse_line(number, raw) {
            Ok(line) => lines.push(line),
            Err(message) => {
                errors.push(Diagnostic {
                    line: number,
                    message,
                });
                lines.push(Line {
                    number,
                    label: None,
                    equate: None,
                    body: Body::Empty,
                });
            }
        }
    }
    (lines, errors)
}

fn parse_line(number: usize, raw: &str) -> Result<Line, String> {
    let code = strip_comment(raw).trim();
    let mut line = Line {
        number,
        label: None,
        equate: None,
        body: Body::Empty,
    };
    if code.is_empty() {
        return Ok(line);
    }
    let mut rest = code;
    if let Some(colon) = label_end(code) {
        let name = code[..colon].trim();
        if !expr::is_name(name) {
            return Err(format!("{name:?} is not a label name"));
        }
        line.label = Some(name.to_string());
        rest = code[colon + 1..].trim();
        if rest.is_empty() {
            return Ok(line);
        }
    }
    let (head, tail) = split_head(rest);
    // `NAME EQU value` and `NAME = value` define a name for an expression.
    let tail_upper = tail.trim_start();
    if let Some(after) = strip_word(tail_upper, "EQU") {
        if !expr::is_name(head) {
            return Err(format!("{head:?} is not a name"));
        }
        line.equate = Some((head.to_string(), after.trim().to_string()));
        return Ok(line);
    }
    if let Some(after) = tail.strip_prefix('=') {
        if !expr::is_name(head) {
            return Err(format!("{head:?} is not a name"));
        }
        line.equate = Some((head.to_string(), after.trim().to_string()));
        return Ok(line);
    }
    let upper = head.to_ascii_uppercase();
    if let Some(name) = upper.strip_prefix('.') {
        line.body = directive(name, tail)?;
        return Ok(line);
    }
    line.body = match upper.as_str() {
        "DB" => Body::Data(split_operands(tail)),
        "DW" => Body::Word(split_operands(tail)),
        "DS" => Body::Space(tail.trim().to_string()),
        "ORG" => Body::Org(tail.trim().to_string()),
        "END" => Body::End,
        _ => Body::Instruction {
            mnemonic: upper,
            operands: split_operands(tail),
        },
    };
    Ok(line)
}

fn directive(name: &str, tail: &str) -> Result<Body, String> {
    Ok(match name {
        "ORG" => Body::Org(tail.trim().to_string()),
        "DB" | "BYTE" => Body::Data(split_operands(tail)),
        "DW" | "WORD" => Body::Word(split_operands(tail)),
        "DS" => Body::Space(tail.trim().to_string()),
        "END" => Body::End,
        other => return Err(format!("`.{other}` is not a directive")),
    })
}

/// Cut the comment off a line, leaving a `;` inside a character literal.
fn strip_comment(raw: &str) -> &str {
    let mut quoted = false;
    for (at, c) in raw.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            ';' if !quoted => return &raw[..at],
            _ => {}
        }
    }
    raw
}

/// Where a leading `name:` ends, if the line starts with one.
fn label_end(code: &str) -> Option<usize> {
    for (at, c) in code.char_indices() {
        if c == ':' {
            return Some(at);
        }
        if c.is_whitespace() {
            return None;
        }
    }
    None
}

fn split_head(text: &str) -> (&str, &str) {
    match text.find(char::is_whitespace) {
        Some(at) => (&text[..at], text[at..].trim_start()),
        None => (text, ""),
    }
}

fn strip_word<'a>(text: &'a str, word: &str) -> Option<&'a str> {
    let head = text.get(..word.len())?;
    if !head.eq_ignore_ascii_case(word) {
        return None;
    }
    let rest = &text[word.len()..];
    if rest.starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_') {
        return None;
    }
    Some(rest)
}

/// Split an operand list on the commas that are not inside parentheses or a
/// character literal.
fn split_operands(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut depth = 0i32;
    let mut quoted = false;
    let mut start = 0;
    for (at, c) in text.char_indices() {
        match c {
            '\'' => quoted = !quoted,
            '(' if !quoted => depth += 1,
            ')' if !quoted => depth -= 1,
            ',' if !quoted && depth == 0 => {
                out.push(text[start..at].trim().to_string());
                start = at + 1;
            }
            _ => {}
        }
    }
    let last = text[start..].trim();
    if !last.is_empty() {
        out.push(last.to_string());
    }
    out
}

// ------------------------------------------------------------- addressing

/// Evaluate an expression against the names known so far.
fn resolve(
    text: &str,
    symbols: &BTreeMap<String, u32>,
    here: u32,
    forward_ok: bool,
) -> Result<i64, String> {
    if text.trim().is_empty() {
        return Err("an expression is missing".into());
    }
    expr::evaluate(
        text,
        &Env {
            symbols,
            here,
            forward_ok,
        },
    )
}

fn operands(
    list: &[String],
    symbols: &BTreeMap<String, u32>,
    here: u32,
    forward_ok: bool,
) -> Result<Vec<Op>, String> {
    let env = Env {
        symbols,
        here,
        forward_ok,
    };
    list.iter()
        .map(|text| isa8051::operand(text, &env))
        .collect()
}

// ---------------------------------------------------------------- the passes

fn first_pass(lines: &[Line], chip: Chip, errors: &mut Vec<Diagnostic>) -> BTreeMap<String, u32> {
    let mut symbols: BTreeMap<String, u32> = BTreeMap::new();
    let mut at: u32 = 0;
    for line in lines {
        // An equate is resolved where it is written, so it can only use names
        // that are already known.
        if let Some((name, text)) = &line.equate {
            match resolve(text, &symbols, at, false) {
                Ok(value) => {
                    if symbols.insert(name.clone(), value as u32).is_some() {
                        errors.push(diagnostic(line, &format!("{name:?} is defined twice")));
                    }
                }
                Err(message) => errors.push(diagnostic(line, &message)),
            }
        }
        if let Some(label) = &line.label
            && symbols.insert(label.clone(), at).is_some()
        {
            errors.push(diagnostic(line, &format!("{label:?} is defined twice")));
        }
        match &line.body {
            Body::Empty | Body::End => {}
            Body::Org(text) => match resolve(text, &symbols, at, false) {
                Ok(value) => match u32::try_from(value) {
                    Ok(value) if value <= chip.code_size() => at = value,
                    _ => errors.push(diagnostic(line, "`.org` is past the end of the code")),
                },
                Err(message) => errors.push(diagnostic(line, &message)),
            },
            body => match body_bytes(body, &symbols, at, false) {
                Ok(bytes) => {
                    at += bytes.len() as u32;
                    if at > chip.code_size() {
                        errors.push(diagnostic(line, "the program does not fit in the code"));
                    }
                }
                Err(message) => errors.push(diagnostic(line, &message)),
            },
        }
    }
    symbols
}

/// The bytes one line's body emits. In the first pass (`strict` off) the
/// values are only there to give the length; the second pass writes them.
fn body_bytes(
    body: &Body,
    symbols: &BTreeMap<String, u32>,
    at: u32,
    strict: bool,
) -> Result<Vec<u8>, String> {
    match body {
        Body::Empty | Body::End | Body::Org(_) => Ok(Vec::new()),
        Body::Instruction {
            mnemonic,
            operands: list,
        } => {
            let parsed = operands(list, symbols, at, !strict)?;
            isa8051::encode(mnemonic, &parsed, at as u16, strict)
        }
        Body::Data(list) => {
            let mut out = Vec::with_capacity(list.len());
            for text in list {
                let value = resolve(text, symbols, at + out.len() as u32, !strict)?;
                out.push(byte(value, strict)?);
            }
            Ok(out)
        }
        Body::Word(list) => {
            let mut out = Vec::with_capacity(list.len() * 2);
            for text in list {
                let value = resolve(text, symbols, at + out.len() as u32, !strict)?;
                if strict && !(-32768..=65535).contains(&value) {
                    return Err(format!("{value} does not fit in two bytes"));
                }
                let value = value as u16;
                out.push((value >> 8) as u8);
                out.push(value as u8);
            }
            Ok(out)
        }
        Body::Space(text) => {
            // A reservation changes the layout, so it has to be known now.
            let value = resolve(text, symbols, at, false)?;
            let count =
                u32::try_from(value).map_err(|_| format!("{value} is not a length to reserve"))?;
            if count > 0x1_0000 {
                return Err(format!("a reservation of {count} bytes is too large"));
            }
            Ok(vec![0; count as usize])
        }
    }
}

fn byte(value: i64, strict: bool) -> Result<u8, String> {
    if !strict {
        return Ok(value as u8);
    }
    if (-128..=255).contains(&value) {
        Ok(value as u8)
    } else {
        Err(format!("{value} does not fit in a byte"))
    }
}
