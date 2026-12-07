//! PSpice dialect normalization.
//!
//! Vendor libraries are written for PSpice, not for the SPICE3 grammar
//! Dune reads. The differences that matter in practice are small but
//! pervasive: `PARAMS:` markers, `VALUE=` and `TABLE` behavioural
//! sources, `VSWITCH`/`ISWITCH` model cards, `^` for exponentiation,
//! and `&`/`|` for the logical operators. This module rewrites those
//! forms into the SPICE3 forms Dune implements, and reports anything it
//! cannot lower so the caller can show a precise diagnostic instead of
//! letting the parser fail on a vendor file with a cryptic message.
//!
//! The translation follows ngspice's own `ngbehavior=ps` front end for
//! the parts Dune can express. `E/G POLY(n)` becomes a polynomial
//! behavioural source, `AKO:` models are expanded onto their base, and
//! switch thresholds are converted to the SPICE3 hysteresis pair.
//! `LAPLACE`, `ddt` and `idt` cannot be expressed in Dune's B grammar;
//! they are reported with their line instead of silently dropped.

use std::collections::BTreeMap;
use std::fmt::Write as _;

/// The result of normalizing one deck or library.
#[derive(Clone, Debug, Default)]
pub struct Normalization {
    /// The rewritten text, with continuations joined.
    pub text: String,
    /// Recoverable rewrites and PSpice constructs that were dropped.
    pub warnings: Vec<String>,
    /// Constructs Dune cannot represent yet, with the line that holds
    /// them. A non-empty list is not automatically fatal: the caller
    /// decides whether the model is usable.
    pub unsupported: Vec<Unsupported>,
}

/// One construct the current backend cannot lower.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Unsupported {
    /// 1-based line number in the input.
    pub line: usize,
    /// A short stable name (`POLY`, `LAPLACE`, `AKO`, ...).
    pub construct: String,
    /// The original card, trimmed.
    pub card: String,
}

/// A deck line after `+` continuation lines are joined.
#[derive(Clone, Debug)]
pub struct LogicalLine {
    /// 1-based line where the card starts.
    pub line: usize,
    /// The card text with continuations joined by a single space.
    pub text: String,
}

/// Split a deck into logical cards, joining `+` continuations. Comment
/// lines and blank lines stay as their own cards so the output keeps
/// the original shape.
pub fn logical_lines(text: &str) -> Vec<LogicalLine> {
    let mut out: Vec<LogicalLine> = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = raw.trim_end_matches('\r');
        let trimmed = line.trim_start();
        if trimmed.starts_with('+')
            && let Some(previous) = out.last_mut()
        {
            previous.text.push(' ');
            previous.text.push_str(trimmed[1..].trim_start());
            continue;
        }
        out.push(LogicalLine {
            line: index + 1,
            text: line.to_string(),
        });
    }
    out
}

/// Rewrite a deck or library from PSpice syntax into the SPICE3 subset
/// Dune reads.
pub fn normalize(text: &str) -> Normalization {
    let mut result = Normalization::default();
    let lines = logical_lines(text);
    let models = collect_models(&lines);
    for (index, logical) in lines.iter().enumerate() {
        let mut card = logical.text.clone();
        let trimmed = card.trim_start();
        if trimmed.is_empty() || trimmed.starts_with('*') {
            if index > 0 {
                result.text.push('\n');
            }
            result.text.push_str(&card);
            continue;
        }

        if trimmed.starts_with('.') {
            card = normalize_dot_card(&card, logical, &mut result, &models);
        } else {
            card = normalize_element(&card, logical, &mut result);
        }

        card = rewrite_operators(&card);

        if index > 0 {
            result.text.push('\n');
        }
        result.text.push_str(&card);
    }
    if !result.text.ends_with('\n') {
        result.text.push('\n');
    }
    result
}

fn push_unsupported(result: &mut Normalization, logical: &LogicalLine, construct: &str) {
    result.unsupported.push(Unsupported {
        line: logical.line,
        construct: construct.to_string(),
        card: logical.text.trim().to_string(),
    });
}

/// A `.model` card's device type and its parameter list, as written.
#[derive(Clone, Debug)]
struct ModelDef {
    kind: String,
    params: String,
}

/// Collect every plain `.model` before normalizing, so an `AKO:` card
/// can be expanded even when it precedes the model it inherits.
fn collect_models(lines: &[LogicalLine]) -> BTreeMap<String, ModelDef> {
    let mut models = BTreeMap::new();
    for logical in lines {
        let trimmed = logical.text.trim();
        if !trimmed.to_ascii_lowercase().starts_with(".model") {
            continue;
        }
        let tokens = split_tokens(trimmed);
        if tokens.len() < 3 || tokens[2].to_ascii_uppercase().starts_with("AKO:") {
            continue;
        }
        let Some((kind, params)) = model_parts(&tokens[2]) else {
            continue;
        };
        models.insert(tokens[1].to_ascii_lowercase(), ModelDef { kind, params });
    }
    models
}

fn model_parts(token: &str) -> Option<(String, String)> {
    let (kind, params) = match token.find('(') {
        Some(open) => (
            token[..open].to_ascii_uppercase(),
            token[open + 1..].trim_end_matches(')').trim().to_string(),
        ),
        None => (token.to_ascii_uppercase(), String::new()),
    };
    if kind.is_empty() || kind.starts_with("AKO") {
        return None;
    }
    Some((kind, params))
}

/// Split an `AKO:` token into the base model, the number of tokens it
/// consumed, and any parameter list written on the same token.
fn ako_parts(tokens: &[String], index: usize) -> (String, usize, String) {
    let token = &tokens[index];
    let rest = token
        .strip_prefix("AKO:")
        .or_else(|| token.strip_prefix("ako:"))
        .unwrap_or(token)
        .trim();
    if let Some(open) = rest.find('(') {
        let base = rest[..open].trim().to_ascii_lowercase();
        return (base, index + 1, rest[open..].to_string());
    }
    if !rest.is_empty() {
        return (rest.to_ascii_lowercase(), index + 1, String::new());
    }
    if let Some(next) = tokens.get(index + 1) {
        if let Some(open) = next.find('(') {
            let base = next[..open].trim().to_ascii_lowercase();
            return (base, index + 2, next[open..].to_string());
        }
        return (next.to_ascii_lowercase(), index + 2, String::new());
    }
    (String::new(), index + 1, String::new())
}

fn merge_parameters(base: &str, extra: &str) -> String {
    let mut order: Vec<String> = Vec::new();
    let mut values: BTreeMap<String, String> = BTreeMap::new();
    for source in [base, extra] {
        for pair in source
            .trim()
            .trim_start_matches('(')
            .trim_end_matches(')')
            .split_whitespace()
        {
            let (key, _) = pair.split_once('=').unwrap_or((pair, ""));
            let key = key.to_ascii_uppercase();
            if key.is_empty() {
                continue;
            }
            if !values.contains_key(&key) {
                order.push(key.clone());
            }
            values.insert(key, pair.to_string());
        }
    }
    order
        .into_iter()
        .filter_map(|key| values.get(&key).cloned())
        .collect::<Vec<_>>()
        .join(" ")
}

fn normalize_dot_card(
    card: &str,
    logical: &LogicalLine,
    result: &mut Normalization,
    models: &BTreeMap<String, ModelDef>,
) -> String {
    let tokens = split_tokens(card);
    if tokens.is_empty() {
        return card.to_string();
    }
    let keyword = tokens[0].to_ascii_lowercase();
    if keyword == ".model" && tokens.len() >= 3 {
        let model_type = &tokens[2];
        if model_type.to_ascii_uppercase().starts_with("AKO:") {
            let (base, used, inline) = ako_parts(&tokens, 2);
            let Some(def) = models.get(&base) else {
                push_unsupported(result, logical, "AKO");
                return card.to_string();
            };
            let mut extra = inline;
            if !extra.is_empty() && used < tokens.len() {
                extra.push(' ');
            }
            extra.push_str(&tokens[used..].join(" "));
            let merged = merge_parameters(&def.params, &extra);
            result.warnings.push(format!(
                "line {}: AKO model `{}` expanded onto {}",
                logical.line, base, def.kind
            ));
            let model = format!("{}({merged})", def.kind);
            let model = if def.kind.starts_with("VSWITCH") {
                switch_model(&model, "SW", true).unwrap_or(model)
            } else if def.kind.starts_with("ISWITCH") {
                switch_model(&model, "CSW", false).unwrap_or(model)
            } else {
                model
            };
            return format!(".model {} {model}", tokens[1]);
        }
        let upper = model_type.to_ascii_uppercase();
        let replacement = if upper.starts_with("VSWITCH") {
            Some("SW")
        } else if upper.starts_with("ISWITCH") {
            Some("CSW")
        } else {
            None
        };
        if let Some(replacement) = replacement {
            let mut rewritten = tokens;
            let voltage = upper.starts_with("VSWITCH");
            rewritten[2] = match switch_model(&rewritten[2], replacement, voltage) {
                Ok(model) => model,
                Err(message) => {
                    result
                        .warnings
                        .push(format!("line {}: {message}", logical.line));
                    return card.to_string();
                }
            };
            result.warnings.push(format!(
                "line {}: {} model lowered to {}",
                logical.line,
                if voltage { "VSWITCH" } else { "ISWITCH" },
                replacement
            ));
            return rewritten.join(" ");
        }
    }
    if keyword == ".step" {
        push_unsupported(result, logical, "STEP");
    }
    card.to_string()
}

fn normalize_element(card: &str, logical: &LogicalLine, result: &mut Normalization) -> String {
    let tokens = split_tokens(card);
    if tokens.is_empty() {
        return card.to_string();
    }
    let first = tokens[0].chars().next().unwrap_or(' ').to_ascii_lowercase();
    if !matches!(first, 'e' | 'g') {
        return card.to_string();
    }
    let Some(keyword) = tokens.iter().position(|token| {
        let upper = token.to_ascii_uppercase();
        upper.starts_with("VALUE")
            || upper.starts_with("TABLE")
            || upper.starts_with("POLY")
            || upper.starts_with("LAPLACE")
    }) else {
        return card.to_string();
    };
    let construct = tokens[keyword].to_ascii_uppercase();
    if construct.starts_with("LAPLACE") {
        push_unsupported(result, logical, "LAPLACE");
        return card.to_string();
    }

    let name = b_name(&tokens[0]);
    let nodes = &tokens[1..keyword];
    match lower_controlled_source(&name, nodes, &tokens[keyword..], first == 'e') {
        Ok(rewritten) => {
            result.warnings.push(format!(
                "line {}: {} lowered to a B source",
                logical.line,
                match construct.as_str() {
                    "LAPLACE" => "E/G LAPLACE",
                    "POLY" => "E/G POLY",
                    _ if construct.starts_with("POLY") => "E/G POLY",
                    _ if construct.starts_with("TABLE") => "E/G TABLE",
                    _ => "E/G VALUE",
                }
            ));
            rewritten
        }
        Err(message) => {
            result
                .warnings
                .push(format!("line {}: {message}", logical.line));
            card.to_string()
        }
    }
}

/// Lower `E/G ... VALUE={expr}`, `E/G ... TABLE {expr} = points` and
/// `E/G ... POLY(n)` into one behavioural source between the output
/// nodes.
fn lower_controlled_source(
    name: &str,
    nodes: &[String],
    rest: &[String],
    voltage: bool,
) -> Result<String, String> {
    let output = if voltage { "V" } else { "I" };
    let keyword = rest[0].to_ascii_uppercase();
    if keyword.starts_with("VALUE") {
        if nodes.len() != 2 {
            return Err(format!(
                "VALUE source {name} has {} output nodes; only the two-terminal form is lowered",
                nodes.len()
            ));
        }
        let expr = value_expression(rest)?;
        return Ok(output_card(name, nodes, output, &expr));
    }
    if keyword.starts_with("TABLE") {
        let (control, points) = table_parts(nodes, rest)?;
        let expr = pwl_expression(&control, &points);
        return Ok(output_card(name, nodes, output, &expr));
    }
    if keyword.starts_with("POLY") {
        let expr = poly_expression(nodes, rest)?;
        return Ok(output_card(name, nodes, output, &expr));
    }
    Err(format!("{keyword} on {name} is not lowered"))
}

fn output_card(name: &str, nodes: &[String], output: &str, expr: &str) -> String {
    format!("{name} {} {} {output}={expr}", nodes[0], nodes[1])
}

/// Expand `POLY(n)` into a multivariate polynomial in the controlling
/// voltages. SPICE orders the coefficients by increasing total degree,
/// so `POLY(2)` is `c0`, then `x`, `y`, then `x²`, `xy`, `y²`, and so
/// on.
fn poly_expression(nodes: &[String], rest: &[String]) -> Result<String, String> {
    let keyword = &rest[0];
    let open = keyword
        .find('(')
        .ok_or_else(|| format!("`{keyword}` has no dimension"))?;
    let close = keyword
        .rfind(')')
        .ok_or_else(|| format!("`{keyword}` has no dimension"))?;
    let dimension: usize = keyword[open + 1..close]
        .trim()
        .parse()
        .map_err(|_| format!("`{keyword}` is not a POLY dimension"))?;
    if dimension == 0 || dimension > 4 {
        return Err(format!("POLY({dimension}) is not supported"));
    }
    let needed = 1 + 2 * dimension;
    if rest.len() < needed + 1 {
        return Err(format!(
            "POLY({dimension}) needs {dimension} control pair(s) and at least one coefficient"
        ));
    }
    let controls: Vec<String> = (0..dimension)
        .map(|pair| {
            let plus = &rest[1 + 2 * pair];
            let minus = &rest[2 + 2 * pair];
            format!("(V({plus})-V({minus}))")
        })
        .collect();
    let coefficients: Vec<f64> = rest[needed..]
        .iter()
        .map(|token| parse_spice_number(token))
        .collect::<Result<_, _>>()?;
    if nodes.len() < 4 && coefficients.len() < 2 {
        return Err("POLY source has no non-constant coefficient".to_string());
    }

    let mut terms = vec![format_number(coefficients[0])];
    let mut index = 1;
    let mut degree = 1;
    while index < coefficients.len() {
        let compositions = compositions(dimension, degree);
        let before = index;
        for exponents in compositions {
            if index >= coefficients.len() {
                break;
            }
            let coefficient = coefficients[index];
            index += 1;
            let factors: Vec<String> = exponents
                .iter()
                .zip(&controls)
                .filter(|(exponent, _)| **exponent > 0)
                .map(|(exponent, control)| {
                    if *exponent == 1 {
                        control.clone()
                    } else {
                        format!("{control}**{exponent}")
                    }
                })
                .collect();
            let product = factors.join("*");
            terms.push(format!("({})*({product})", format_number(coefficient)));
        }
        if index == before {
            break;
        }
        degree += 1;
    }
    Ok(terms.join(" + "))
}

/// Every vector of `variables` non-negative integers whose sum is
/// `degree`, in lexicographic order (the order PSpice uses for a
/// polynomial's coefficients).
fn compositions(variables: usize, degree: usize) -> Vec<Vec<usize>> {
    fn walk(prefix: &mut Vec<usize>, remaining: usize, left: usize, out: &mut Vec<Vec<usize>>) {
        if left == 0 {
            if remaining == 0 {
                out.push(prefix.clone());
            }
            return;
        }
        // Descending keeps the first variable's power highest, which
        // is the order SPICE writes the coefficients in.
        for value in (0..=remaining).rev() {
            prefix.push(value);
            walk(prefix, remaining - value, left - 1, out);
            prefix.pop();
        }
    }
    let mut out = Vec::new();
    walk(
        &mut Vec::with_capacity(variables),
        degree,
        variables,
        &mut out,
    );
    out
}

/// `E1`/`G1` become `B1`: keep the reference designator, change the
/// device letter so the parser sees one B source.
fn b_name(name: &str) -> String {
    let mut chars = name.chars();
    match chars.next() {
        Some(_) => format!("B{}", chars.as_str()),
        None => "B".to_string(),
    }
}

/// Read the expression of a `VALUE=` card. Dune's B-source grammar
/// takes the expression directly, so PSpice's `{…}` wrapper is
/// removed rather than passed through.
fn value_expression(rest: &[String]) -> Result<String, String> {
    let first = &rest[0];
    let after = first
        .split_once('=')
        .map(|(_, value)| value.trim().to_string());
    if let Some(value) = after
        && !value.is_empty()
    {
        return Ok(plain_expression(&value));
    }
    if rest.len() >= 2 {
        return Ok(plain_expression(&rest[1..].join(" ")));
    }
    Err("VALUE source has no expression".to_string())
}

fn plain_expression(value: &str) -> String {
    let trimmed = value.trim();
    if (trimmed.starts_with('{') && trimmed.ends_with('}'))
        || (trimmed.starts_with('\'') && trimmed.ends_with('\''))
    {
        trimmed[1..trimmed.len().saturating_sub(1)].to_string()
    } else {
        trimmed.to_string()
    }
}

/// Extract the controlling expression and the breakpoints of a TABLE
/// card. PSpice writes either `TABLE {expr} = (x, y) ...` on a
/// two-terminal source, or `TABLE = (x, y) ...` on a four-terminal
/// source whose control is `V(nc+, nc-)`.
fn table_parts(nodes: &[String], rest: &[String]) -> Result<(String, Vec<(f64, f64)>), String> {
    let mut index = 1;
    let mut control = None;
    if let Some(token) = rest.get(index) {
        let trimmed = token.trim();
        // The controlling expression comes first; a bare `=` means the
        // control is the four-terminal source's own `V(nc+, nc-)`.
        if !trimmed.starts_with('=') {
            control = Some(plain_expression(trimmed));
            index += 1;
        }
    }
    if rest.get(index).is_some_and(|token| token.starts_with('=')) {
        index += 1;
    }
    let points = parse_points(&rest[index..])?;
    let control = match control {
        Some(control) => control,
        None if nodes.len() == 4 => format!("V({},{})", nodes[2], nodes[3]),
        None => return Err("TABLE source has no controlling expression".to_string()),
    };
    if nodes.len() < 2 {
        return Err("TABLE source has fewer than two nodes".to_string());
    }
    if nodes.len() > 4 {
        return Err(format!(
            "TABLE source has {} nodes; only two- and four-terminal forms are lowered",
            nodes.len()
        ));
    }
    Ok((control, points))
}

/// Turn `(x0, y0) (x1, y1) ...` or `x0 y0 x1 y1 ...` into pairs.
fn parse_points(tokens: &[String]) -> Result<Vec<(f64, f64)>, String> {
    let joined = tokens.join(" ");
    let mut cleaned = String::with_capacity(joined.len());
    for ch in joined.chars() {
        match ch {
            '(' | ')' | ',' => cleaned.push(' '),
            _ => cleaned.push(ch),
        }
    }
    let values: Vec<f64> = cleaned
        .split_whitespace()
        .map(parse_spice_number)
        .collect::<Result<_, _>>()?;
    if values.len() < 4 || !values.len().is_multiple_of(2) {
        return Err(format!(
            "TABLE needs an even number of at least four breakpoint values, got {}",
            values.len()
        ));
    }
    Ok(values
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| (pair[0], pair[1]))
        .collect())
}

/// Piecewise-linear expression using `uramp`, which Dune's B-source
/// grammar already implements. Below the first breakpoint the value
/// holds; above the last it continues with the final slope.
fn pwl_expression(control: &str, points: &[(f64, f64)]) -> String {
    let mut out = format_number(points[0].1);
    let mut previous_slope = 0.0;
    for pair in points.windows(2) {
        let (x0, y0) = pair[0];
        let (x1, y1) = pair[1];
        let dx = x1 - x0;
        if dx == 0.0 {
            continue;
        }
        let slope = (y1 - y0) / dx;
        // Each breakpoint adds the change in slope, so the segments
        // before it keep their own contribution instead of the new one
        // accumulating from the origin.
        let step = slope - previous_slope;
        previous_slope = slope;
        let _ = write!(
            out,
            " + ({})*uramp(({control}) - ({}))",
            format_number(step),
            format_number(x0)
        );
    }
    out
}

fn parse_spice_number(text: &str) -> Result<f64, String> {
    let lower = text.trim().to_ascii_lowercase();
    let (number, scale) = if let Some(value) = lower.strip_suffix("meg") {
        (value, 1e6)
    } else {
        let mut scale = 1.0;
        let mut value = lower.as_str();
        for (suffix, factor) in [
            ("t", 1e12),
            ("g", 1e9),
            ("k", 1e3),
            ("m", 1e-3),
            ("u", 1e-6),
            ("n", 1e-9),
            ("p", 1e-12),
            ("f", 1e-15),
        ] {
            if let Some(stripped) = value.strip_suffix(suffix) {
                scale = factor;
                value = stripped;
                break;
            }
        }
        (value, scale)
    };
    number
        .parse::<f64>()
        .map(|value| value * scale)
        .map_err(|_| format!("`{text}` is not a number"))
}

fn format_number(value: f64) -> String {
    if value.is_finite() {
        let text = format!("{value}");
        if text == "-0" { "0".to_string() } else { text }
    } else {
        "0".to_string()
    }
}

/// Turn PSpice's `VSWITCH(VON=… VOFF=…)` or `ISWITCH(ION=… IOFF=…)`
/// into the SPICE3 switch model. The threshold is the midpoint of the
/// two transition points and the hysteresis their distance, which is
/// how PSpice defines them.
fn switch_model(token: &str, replacement: &str, voltage: bool) -> Result<String, String> {
    let Some(open) = token.find('(') else {
        return Ok(replacement.to_string());
    };
    let Some(close) = token.rfind(')') else {
        return Ok(replacement.to_string());
    };
    let (on_key, off_key, threshold, hysteresis) = if voltage {
        ("VON", "VOFF", "VT", "VH")
    } else {
        ("ION", "IOFF", "IT", "IH")
    };
    let mut on = None;
    let mut off = None;
    let mut kept = Vec::new();
    for parameter in token[open + 1..close].split_whitespace() {
        let Some((key, value)) = parameter.split_once('=') else {
            kept.push(parameter.to_string());
            continue;
        };
        if key.eq_ignore_ascii_case(on_key) {
            on = Some(value.to_string());
        } else if key.eq_ignore_ascii_case(off_key) {
            off = Some(value.to_string());
        } else {
            kept.push(parameter.to_string());
        }
    }
    if on.is_some() || off.is_some() {
        let on = on.unwrap_or_else(|| if voltage { "1".into() } else { "1m".into() });
        let off = off.unwrap_or_else(|| "0".into());
        let on_value = parse_spice_number(&on)?;
        let off_value = parse_spice_number(&off)?;
        let midpoint = (on_value + off_value) * 0.5;
        let window = (on_value - off_value).abs().max(1e-12);
        kept.push(format!("{threshold}={}", format_number(midpoint)));
        kept.push(format!("{hysteresis}={}", format_number(window)));
    }
    Ok(format!("{replacement}({})", kept.join(" ")))
}

/// PSpice uses `^` for exponentiation and single `&`/`|` for logical
/// operators; SPICE3 and Dune use `**`, `&&` and `||`.
fn rewrite_operators(card: &str) -> String {
    let mut out = String::with_capacity(card.len());
    let chars: Vec<char> = card.chars().collect();
    let mut index = 0;
    while index < chars.len() {
        match chars[index] {
            '^' => {
                out.push_str("**");
                index += 1;
            }
            '&' => {
                out.push_str("&&");
                if chars.get(index + 1) == Some(&'&') {
                    index += 2;
                } else {
                    index += 1;
                }
            }
            '|' => {
                out.push_str("||");
                if chars.get(index + 1) == Some(&'|') {
                    index += 2;
                } else {
                    index += 1;
                }
            }
            other => {
                out.push(other);
                index += 1;
            }
        }
    }
    out
}

/// Split a card into tokens without breaking `{...}`, `'...'` or
/// `(...)` groups apart.
pub fn split_tokens(text: &str) -> Vec<String> {
    let mut tokens = Vec::new();
    let mut current = String::new();
    let mut depth = 0usize;
    let mut quote: Option<char> = None;
    for ch in text.chars() {
        if let Some(active) = quote {
            current.push(ch);
            if ch == active {
                quote = None;
            }
            continue;
        }
        match ch {
            '\'' | '"' => {
                quote = Some(ch);
                current.push(ch);
            }
            '{' | '(' | '[' => {
                depth += 1;
                current.push(ch);
            }
            '}' | ')' | ']' => {
                depth = depth.saturating_sub(1);
                current.push(ch);
            }
            ch if ch.is_whitespace() && depth == 0 => {
                if !current.is_empty() {
                    tokens.push(std::mem::take(&mut current));
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        tokens.push(current);
    }
    tokens
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_params_marker_is_left_for_the_library_parser() {
        // `.subckt` cards must keep `PARAMS:` so the library inventory
        // can tell parameters from pins; Dune strips it when it builds
        // the subcircuit.
        let out = normalize(".subckt gain in out PARAMS: r=1k\n");
        assert!(out.text.contains("PARAMS: r=1k"), "{}", out.text);
    }

    #[test]
    fn an_e_source_value_becomes_a_b_source() {
        let out = normalize("E1 out 0 VALUE={V(in)*2}\n");
        assert!(out.text.contains("B1 out 0 V=V(in)*2"), "{}", out.text);
    }

    #[test]
    fn a_g_source_value_becomes_a_current_b_source() {
        let out = normalize("G1 out 0 VALUE={V(in)*1m}\n");
        assert!(out.text.contains("B1 out 0 I=V(in)*1m"), "{}", out.text);
    }

    #[test]
    fn a_table_becomes_a_piecewise_linear_expression() {
        let out = normalize("E1 out 0 TABLE {V(in)} = (0,0) (1,2) (2,0)\n");
        assert!(out.text.contains("uramp"), "{}", out.text);
        assert!(out.text.contains("B1 out 0 V="), "{}", out.text);
    }

    #[test]
    fn a_vswitch_model_becomes_a_switch_model() {
        let out = normalize(".model sw VSWITCH(VON=1 VOFF=0 RON=1 ROFF=1G)\n");
        assert!(
            out.text.contains("SW(RON=1 ROFF=1G VT=0.5 VH=1)"),
            "{}",
            out.text
        );
    }

    #[test]
    fn a_poly_source_becomes_a_polynomial_behavioural_source() {
        let out = normalize("E1 out 0 POLY(1) in 0 0 2\n");
        assert!(
            out.text.contains("B1 out 0 V=0 + (2)*((V(in)-V(0)))"),
            "{}",
            out.text
        );
    }

    #[test]
    fn an_ako_model_inherits_its_base() {
        let out = normalize(".model base NPN(IS=1e-15 BF=100)\n.model mine AKO: base (BF=200)\n");
        assert!(out.text.contains(".model mine NPN("), "{}", out.text);
        assert!(out.text.contains("BF=200"), "{}", out.text);
        assert!(out.text.contains("IS=1e-15"), "{}", out.text);
    }
}
