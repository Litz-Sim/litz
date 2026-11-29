//! Expressions in one line of assembly: numbers, symbols, `$` for the address
//! the line assembles at, and the arithmetic and bit operators.
//!
//! Values are computed as `i64` so `-4` is a number before the instruction
//! that takes it decides whether it fits; every use site checks the range it
//! actually wants, which is how `MOV A, #-1` and `MOV A, #0xFF` end up the
//! same byte.

use crate::symbols;
use std::collections::BTreeMap;

/// What a symbol resolves to while a line is being evaluated.
pub(crate) struct Env<'a> {
    pub symbols: &'a BTreeMap<String, u32>,
    /// The address this line starts at; the value of `$`.
    pub here: u32,
    /// The first pass does not know labels defined further down, so a forward
    /// reference reads as zero there. It only ever sizes a line, and no 8051
    /// encoding depends on an operand's value, so the sizes stay right and
    /// the second pass reports the name.
    pub forward_ok: bool,
}

pub(crate) fn evaluate(text: &str, env: &Env) -> Result<i64, String> {
    let mut parser = Parser {
        chars: text.chars().collect(),
        at: 0,
        env,
    };
    let value = parser.binary(0)?;
    parser.skip_space();
    if parser.at < parser.chars.len() {
        return Err(format!(
            "there is more in {:?} than an expression",
            text.trim()
        ));
    }
    Ok(value)
}

/// Whether `text` is a name the scanner would take whole, so the caller can
/// tell a symbol from an operator it needs to look at.
pub(crate) fn is_name(text: &str) -> bool {
    let mut chars = text.chars();
    match chars.next() {
        Some(first) if first.is_ascii_alphabetic() || first == '_' => {}
        _ => return false,
    }
    chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

struct Parser<'a, 'b> {
    chars: Vec<char>,
    at: usize,
    env: &'b Env<'a>,
}

impl Parser<'_, '_> {
    fn binary(&mut self, min: u8) -> Result<i64, String> {
        let mut left = self.unary()?;
        loop {
            self.skip_space();
            let Some((op, precedence, width)) = self.operator() else {
                break;
            };
            if precedence < min {
                break;
            }
            self.at += width;
            let right = self.binary(precedence + 1)?;
            left = apply(op, left, right)?;
        }
        Ok(left)
    }

    fn unary(&mut self) -> Result<i64, String> {
        self.skip_space();
        match self.chars.get(self.at) {
            Some('-') => {
                self.at += 1;
                Ok(self.unary()?.wrapping_neg())
            }
            Some('+') => {
                self.at += 1;
                self.unary()
            }
            Some('~') => {
                self.at += 1;
                Ok(!self.unary()?)
            }
            _ => self.primary(),
        }
    }

    fn primary(&mut self) -> Result<i64, String> {
        self.skip_space();
        let Some(&c) = self.chars.get(self.at) else {
            return Err("an expression is missing".into());
        };
        if c == '(' {
            self.at += 1;
            let value = self.binary(0)?;
            self.skip_space();
            if self.chars.get(self.at) != Some(&')') {
                return Err("a `)` is missing".into());
            }
            self.at += 1;
            return Ok(value);
        }
        if c == '$' {
            self.at += 1;
            return Ok(i64::from(self.env.here));
        }
        if c == '\'' {
            return self.character();
        }
        if c.is_ascii_digit() {
            return self.number();
        }
        if c.is_ascii_alphabetic() || c == '_' {
            return self.name();
        }
        Err(format!("`{c}` cannot start an expression"))
    }

    fn character(&mut self) -> Result<i64, String> {
        // A character literal is a byte: `'A'`, `'\n'`, `'\\'`.
        self.at += 1;
        let value = match self.chars.get(self.at) {
            Some('\\') => {
                self.at += 1;
                let escaped = self.chars.get(self.at).copied().unwrap_or('\\');
                self.at += 1;
                match escaped {
                    'n' => b'\n',
                    'r' => b'\r',
                    't' => b'\t',
                    '0' => 0,
                    '\\' => b'\\',
                    '\'' => b'\'',
                    other => other as u8,
                }
            }
            Some(&plain) => {
                self.at += 1;
                plain as u8
            }
            None => return Err("a character literal is not closed".into()),
        };
        if self.chars.get(self.at) != Some(&'\'') {
            return Err("a character literal is not closed".into());
        }
        self.at += 1;
        Ok(i64::from(value))
    }

    fn number(&mut self) -> Result<i64, String> {
        let start = self.at;
        if self.chars.get(self.at) == Some(&'0') {
            match self.chars.get(self.at + 1) {
                Some('x') | Some('X') => return self.radix(2, 16, "hexadecimal"),
                Some('b') | Some('B') => return self.radix(2, 2, "binary"),
                _ => {}
            }
        }
        while matches!(self.chars.get(self.at), Some(c) if c.is_ascii_digit()) {
            self.at += 1;
        }
        let text: String = self.chars[start..self.at].iter().collect();
        text.parse::<i64>()
            .map_err(|_| format!("{text:?} is not a number that fits"))
    }

    fn radix(&mut self, digits_at: usize, radix: u32, what: &str) -> Result<i64, String> {
        self.at = digits_at;
        let start = self.at;
        while matches!(self.chars.get(self.at), Some(c) if c.is_ascii_hexdigit() && (radix > 10 || c.is_ascii_digit()))
        {
            self.at += 1;
        }
        let text: String = self.chars[start..self.at].iter().collect();
        if text.is_empty() {
            return Err(format!("a {what} number has no digits"));
        }
        i64::from_str_radix(&text, radix)
            .map_err(|_| format!("{text:?} is not a {what} number that fits"))
    }

    fn name(&mut self) -> Result<i64, String> {
        let start = self.at;
        while matches!(self.chars.get(self.at), Some(c) if c.is_ascii_alphanumeric() || *c == '_') {
            self.at += 1;
        }
        let text: String = self.chars[start..self.at].iter().collect();
        if let Some(value) = self.env.symbols.get(&text) {
            return Ok(i64::from(*value));
        }
        if let Some(value) = symbols::builtin(&text) {
            return Ok(i64::from(value));
        }
        if self.env.forward_ok {
            return Ok(0);
        }
        Err(format!("{text:?} is not defined"))
    }

    fn operator(&self) -> Option<(&'static str, u8, usize)> {
        let rest: String = self.chars[self.at..].iter().take(2).collect();
        for (text, precedence) in [
            ("<<", 4),
            (">>", 4),
            ("|", 1),
            ("^", 2),
            ("&", 3),
            ("+", 5),
            ("-", 5),
            ("*", 6),
            ("/", 6),
            ("%", 6),
        ] {
            if rest.starts_with(text) {
                return Some((text, precedence, text.len()));
            }
        }
        None
    }

    fn skip_space(&mut self) {
        while matches!(self.chars.get(self.at), Some(c) if c.is_whitespace()) {
            self.at += 1;
        }
    }
}

fn apply(op: &str, left: i64, right: i64) -> Result<i64, String> {
    Ok(match op {
        "|" => left | right,
        "^" => left ^ right,
        "&" => left & right,
        "<<" => left.wrapping_shl(right.clamp(0, 63) as u32),
        ">>" => left.wrapping_shr(right.clamp(0, 63) as u32),
        "+" => left.wrapping_add(right),
        "-" => left.wrapping_sub(right),
        "*" => left.wrapping_mul(right),
        "/" => {
            if right == 0 {
                return Err("a division by zero".into());
            }
            left.wrapping_div(right)
        }
        "%" => {
            if right == 0 {
                return Err("a division by zero".into());
            }
            left.wrapping_rem(right)
        }
        other => return Err(format!("`{other}` is not an operator")),
    })
}
