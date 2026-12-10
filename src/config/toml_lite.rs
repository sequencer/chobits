//! Zero-dependency TOML subset parser and formatter (`toml_lite`).
//!
//! Converts TOML configuration files into `serde_json::Value` for deserialization
//! into `Settings`, and formats `serde_json::Value` back into readable TOML for
//! `misakas configure`.

use anyhow::{Context, Result, bail};
use serde_json::{Map, Number, Value};
use std::collections::HashSet;

#[derive(Debug, Clone, PartialEq, Eq)]
enum TableKind {
    Implicit,
    Explicit,
    Inline,
    ArrayOfTables,
}

struct Parser<'a> {
    src: &'a str,
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> Parser<'a> {
    fn new(src: &'a str) -> Self {
        Self {
            src,
            bytes: src.as_bytes(),
            pos: 0,
        }
    }

    fn is_eof(&self) -> bool {
        self.pos >= self.bytes.len()
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_at(&self, offset: usize) -> Option<u8> {
        self.bytes.get(self.pos + offset).copied()
    }

    fn starts_with(&self, s: &str) -> bool {
        self.src[self.pos..].starts_with(s)
    }

    fn line_col(&self) -> (usize, usize) {
        let prefix = &self.src[..self.pos];
        let line = prefix.bytes().filter(|&b| b == b'\n').count() + 1;
        let col = prefix
            .rsplit_once('\n')
            .map(|(_, tail)| tail.chars().count() + 1)
            .unwrap_or_else(|| prefix.chars().count() + 1);
        (line, col)
    }

    fn err(&self, msg: impl std::fmt::Display) -> anyhow::Error {
        let (line, col) = self.line_col();
        anyhow::anyhow!("TOML parse error at line {line}, column {col}: {msg}")
    }

    fn skip_horiz_ws(&mut self) {
        while let Some(b) = self.peek() {
            if b == b' ' || b == b'\t' {
                self.pos += 1;
            } else {
                break;
            }
        }
    }

    fn skip_ws_and_comments(&mut self) {
        loop {
            while let Some(b) = self.peek() {
                if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                    self.pos += 1;
                } else {
                    break;
                }
            }
            if self.peek() == Some(b'#') {
                while let Some(b) = self.peek() {
                    self.pos += 1;
                    if b == b'\n' {
                        break;
                    }
                }
            } else {
                break;
            }
        }
    }

    fn skip_comment_only(&mut self) {
        self.skip_horiz_ws();
        if self.peek() == Some(b'#') {
            while let Some(b) = self.peek() {
                if b == b'\n' {
                    break;
                }
                self.pos += 1;
            }
        }
    }

    fn expect_line_end(&mut self) -> Result<()> {
        self.skip_comment_only();
        match self.peek() {
            None => Ok(()),
            Some(b'\n') => {
                self.pos += 1;
                Ok(())
            }
            Some(b'\r') if self.peek_at(1) == Some(b'\n') => {
                self.pos += 2;
                Ok(())
            }
            Some(other) => Err(self.err(format!(
                "unexpected character '{}' at end of line",
                other as char
            ))),
        }
    }

    fn parse_bare_key(&mut self) -> Result<String> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if b.is_ascii_alphanumeric() || b == b'_' || b == b'-' {
                self.pos += 1;
            } else {
                break;
            }
        }
        if self.pos == start {
            return Err(self.err("expected key"));
        }
        Ok(self.src[start..self.pos].to_owned())
    }

    fn parse_basic_string(&mut self) -> Result<String> {
        debug_assert_eq!(self.peek(), Some(b'"'));
        self.pos += 1;
        let mut out = String::new();
        loop {
            if self.is_eof() {
                return Err(self.err("unterminated basic string"));
            }
            let ch = self.src[self.pos..]
                .chars()
                .next()
                .ok_or_else(|| self.err("unterminated basic string"))?;
            match ch {
                '"' => {
                    self.pos += 1;
                    return Ok(out);
                }
                '\n' | '\r' => {
                    return Err(self.err("newline not allowed in single-line basic string"));
                }
                '\\' => {
                    self.pos += 1;
                    out.push(self.parse_escape()?);
                }
                _ => {
                    self.pos += ch.len_utf8();
                    out.push(ch);
                }
            }
        }
    }

    fn parse_multiline_basic_string(&mut self) -> Result<String> {
        debug_assert!(self.starts_with("\"\"\""));
        self.pos += 3;
        if self.starts_with("\r\n") {
            self.pos += 2;
        } else if self.peek() == Some(b'\n') {
            self.pos += 1;
        }
        let mut out = String::new();
        loop {
            if self.is_eof() {
                return Err(self.err("unterminated multi-line basic string"));
            }
            if self.starts_with("\"\"\"") {
                let mut quote_count = 0usize;
                while self.peek_at(quote_count) == Some(b'"') && quote_count < 6 {
                    quote_count += 1;
                }
                if quote_count <= 5 {
                    self.pos += quote_count;
                    for _ in 0..(quote_count - 3) {
                        out.push('"');
                    }
                    return Ok(out);
                }
                return Err(self.err("too many consecutive quotes in multi-line basic string"));
            }
            let ch = self.src[self.pos..]
                .chars()
                .next()
                .ok_or_else(|| self.err("unterminated multi-line basic string"))?;
            if ch == '\\' {
                self.pos += 1;
                let mut ws_pos = self.pos;
                while let Some(&b) = self.bytes.get(ws_pos) {
                    if b == b' ' || b == b'\t' {
                        ws_pos += 1;
                    } else {
                        break;
                    }
                }
                if matches!(self.bytes.get(ws_pos), Some(b'\n' | b'\r')) {
                    self.pos = ws_pos;
                    while let Some(b) = self.peek() {
                        if matches!(b, b' ' | b'\t' | b'\n' | b'\r') {
                            self.pos += 1;
                        } else {
                            break;
                        }
                    }
                    continue;
                }
                out.push(self.parse_escape()?);
            } else if ch == '\r' && self.peek_at(1) == Some(b'\n') {
                self.pos += 2;
                out.push('\n');
            } else {
                self.pos += ch.len_utf8();
                out.push(ch);
            }
        }
    }

    fn parse_escape(&mut self) -> Result<char> {
        let esc = self
            .peek()
            .ok_or_else(|| self.err("unterminated escape sequence"))?;
        self.pos += 1;
        match esc {
            b'"' => Ok('"'),
            b'\\' => Ok('\\'),
            b'b' => Ok('\u{0008}'),
            b'f' => Ok('\u{000C}'),
            b'n' => Ok('\n'),
            b'r' => Ok('\r'),
            b't' => Ok('\t'),
            b'u' => self.parse_unicode_escape(4),
            b'U' => self.parse_unicode_escape(8),
            other => Err(self.err(format!("invalid escape sequence '\\{}'", other as char))),
        }
    }

    fn parse_unicode_escape(&mut self, digits: usize) -> Result<char> {
        if self.pos + digits > self.bytes.len() {
            return Err(self.err("incomplete unicode escape"));
        }
        let hex_str = &self.src[self.pos..self.pos + digits];
        self.pos += digits;
        let code = u32::from_str_radix(hex_str, 16)
            .map_err(|_| self.err(format!("invalid unicode escape '{hex_str}'")))?;
        char::from_u32(code)
            .ok_or_else(|| self.err(format!("invalid unicode scalar value U+{code:04X}")))
    }

    fn parse_literal_string(&mut self) -> Result<String> {
        debug_assert_eq!(self.peek(), Some(b'\''));
        self.pos += 1;
        let start = self.pos;
        while let Some(b) = self.peek() {
            match b {
                b'\'' => {
                    let s = self.src[start..self.pos].to_owned();
                    self.pos += 1;
                    return Ok(s);
                }
                b'\n' | b'\r' => {
                    return Err(self.err("newline not allowed in single-line literal string"));
                }
                _ => self.pos += 1,
            }
        }
        Err(self.err("unterminated literal string"))
    }

    fn parse_multiline_literal_string(&mut self) -> Result<String> {
        debug_assert!(self.starts_with("'''"));
        self.pos += 3;
        if self.starts_with("\r\n") {
            self.pos += 2;
        } else if self.peek() == Some(b'\n') {
            self.pos += 1;
        }
        let mut out = String::new();
        loop {
            if self.is_eof() {
                return Err(self.err("unterminated multi-line literal string"));
            }
            if self.starts_with("'''") {
                let mut quote_count = 0usize;
                while self.peek_at(quote_count) == Some(b'\'') && quote_count < 6 {
                    quote_count += 1;
                }
                if quote_count <= 5 {
                    self.pos += quote_count;
                    for _ in 0..(quote_count - 3) {
                        out.push('\'');
                    }
                    return Ok(out);
                }
                return Err(self.err("too many consecutive quotes in multi-line literal string"));
            }
            if self.starts_with("\r\n") {
                self.pos += 2;
                out.push('\n');
            } else {
                let ch = self.src[self.pos..]
                    .chars()
                    .next()
                    .ok_or_else(|| self.err("unterminated multi-line literal string"))?;
                self.pos += ch.len_utf8();
                out.push(ch);
            }
        }
    }

    fn parse_single_key(&mut self) -> Result<String> {
        self.skip_horiz_ws();
        match self.peek() {
            Some(b'"') => {
                if self.starts_with("\"\"\"") {
                    return Err(self.err("multi-line basic string cannot be used as key"));
                }
                self.parse_basic_string()
            }
            Some(b'\'') => {
                if self.starts_with("'''") {
                    return Err(self.err("multi-line literal string cannot be used as key"));
                }
                self.parse_literal_string()
            }
            _ => self.parse_bare_key(),
        }
    }

    fn parse_dotted_key(&mut self) -> Result<Vec<String>> {
        let mut parts = vec![self.parse_single_key()?];
        loop {
            self.skip_horiz_ws();
            if self.peek() == Some(b'.') {
                self.pos += 1;
                parts.push(self.parse_single_key()?);
            } else {
                break;
            }
        }
        Ok(parts)
    }

    fn parse_value(&mut self) -> Result<Value> {
        self.skip_horiz_ws();
        match self.peek() {
            Some(b'"') => {
                let s = if self.starts_with("\"\"\"") {
                    self.parse_multiline_basic_string()?
                } else {
                    self.parse_basic_string()?
                };
                Ok(Value::String(s))
            }
            Some(b'\'') => {
                let s = if self.starts_with("'''") {
                    self.parse_multiline_literal_string()?
                } else {
                    self.parse_literal_string()?
                };
                Ok(Value::String(s))
            }
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_inline_table(),
            Some(_) => self.parse_primitive(),
            None => Err(self.err("expected value")),
        }
    }

    fn parse_array(&mut self) -> Result<Value> {
        debug_assert_eq!(self.peek(), Some(b'['));
        self.pos += 1;
        let mut items = Vec::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b']') {
                self.pos += 1;
                return Ok(Value::Array(items));
            }
            let val = self.parse_value()?;
            items.push(val);
            self.skip_ws_and_comments();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Value::Array(items));
                }
                Some(other) => {
                    return Err(self.err(format!(
                        "expected ',' or ']' in array, found '{}'",
                        other as char
                    )));
                }
                None => return Err(self.err("unterminated array")),
            }
        }
    }

    fn parse_inline_table(&mut self) -> Result<Value> {
        debug_assert_eq!(self.peek(), Some(b'{'));
        self.pos += 1;
        let mut map = Map::new();
        let mut key_kinds: HashSet<Vec<String>> = HashSet::new();
        loop {
            self.skip_ws_and_comments();
            if self.peek() == Some(b'}') {
                self.pos += 1;
                return Ok(Value::Object(map));
            }
            let key_path = self.parse_dotted_key()?;
            self.skip_horiz_ws();
            if self.peek() != Some(b'=') {
                return Err(self.err("expected '=' after key in inline table"));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            insert_dotted_key(&mut map, &key_path, val, &mut key_kinds)
                .with_context(|| format!("in inline table at line {}", self.line_col().0))?;
            self.skip_ws_and_comments();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Value::Object(map));
                }
                Some(other) => {
                    return Err(self.err(format!(
                        "expected ',' or '}}' in inline table, found '{}'",
                        other as char
                    )));
                }
                None => return Err(self.err("unterminated inline table")),
            }
        }
    }

    fn parse_primitive(&mut self) -> Result<Value> {
        let start = self.pos;
        while let Some(b) = self.peek() {
            if matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b'#' | b',' | b']' | b'}') {
                break;
            }
            self.pos += 1;
        }
        let token = &self.src[start..self.pos];
        if token.is_empty() {
            return Err(self.err("expected value"));
        }
        match token {
            "true" => return Ok(Value::Bool(true)),
            "false" => return Ok(Value::Bool(false)),
            "inf" | "+inf" | "-inf" | "nan" | "+nan" | "-nan" => {
                return Err(self.err(format!("JSON does not support TOML float '{token}'")));
            }
            _ => {}
        }

        if let Some(hex_digits) = token.strip_prefix("0x") {
            let clean = clean_underscores(hex_digits)
                .ok_or_else(|| self.err(format!("invalid hex integer '{token}'")))?;
            let n = u64::from_str_radix(&clean, 16)
                .map_err(|_| self.err(format!("invalid hex integer '{token}'")))?;
            return Ok(Value::Number(Number::from(n)));
        }
        if let Some(oct_digits) = token.strip_prefix("0o") {
            let clean = clean_underscores(oct_digits)
                .ok_or_else(|| self.err(format!("invalid octal integer '{token}'")))?;
            let n = u64::from_str_radix(&clean, 8)
                .map_err(|_| self.err(format!("invalid octal integer '{token}'")))?;
            return Ok(Value::Number(Number::from(n)));
        }
        if let Some(bin_digits) = token.strip_prefix("0b") {
            let clean = clean_underscores(bin_digits)
                .ok_or_else(|| self.err(format!("invalid binary integer '{token}'")))?;
            let n = u64::from_str_radix(&clean, 2)
                .map_err(|_| self.err(format!("invalid binary integer '{token}'")))?;
            return Ok(Value::Number(Number::from(n)));
        }

        let is_float = token.contains('.') || token.contains('e') || token.contains('E');
        let clean = clean_underscores(token)
            .ok_or_else(|| self.err(format!("invalid value '{token}'")))?;
        if is_float {
            let f: f64 = clean
                .parse()
                .map_err(|_| self.err(format!("invalid float '{token}'")))?;
            let num = Number::from_f64(f)
                .ok_or_else(|| self.err(format!("non-finite float '{token}'")))?;
            Ok(Value::Number(num))
        } else if let Ok(i) = clean.parse::<i64>() {
            Ok(Value::Number(Number::from(i)))
        } else if let Ok(u) = clean.parse::<u64>() {
            Ok(Value::Number(Number::from(u)))
        } else {
            Err(self.err(format!("invalid TOML token '{token}'")))
        }
    }
}

fn clean_underscores(raw: &str) -> Option<String> {
    if raw.is_empty() || raw.starts_with('_') || raw.ends_with('_') || raw.contains("__") {
        return None;
    }
    let bytes = raw.as_bytes();
    for (idx, &b) in bytes.iter().enumerate() {
        if b == b'_' {
            let prev = bytes[idx - 1];
            let next = bytes[idx + 1];
            if !prev.is_ascii_hexdigit() || !next.is_ascii_hexdigit() {
                return None;
            }
        }
    }
    Some(raw.replace('_', ""))
}

fn insert_dotted_key(
    target: &mut Map<String, Value>,
    path: &[String],
    val: Value,
    inline_defined: &mut HashSet<Vec<String>>,
) -> Result<()> {
    let mut cur = target;
    for (idx, seg) in path.iter().enumerate() {
        let prefix = path[..=idx].to_vec();
        if idx + 1 == path.len() {
            if cur.contains_key(seg) {
                bail!("duplicate key '{}'", path.join("."));
            }
            if matches!(val, Value::Object(_)) {
                inline_defined.insert(prefix);
            }
            cur.insert(seg.clone(), val);
            return Ok(());
        }
        if inline_defined.contains(&prefix) {
            bail!("cannot extend inline table '{}'", prefix.join("."));
        }
        let entry = cur
            .entry(seg.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        cur = match entry {
            Value::Object(m) => m,
            _ => bail!("key '{}' conflicts with existing non-table value", prefix.join(".")),
        };
    }
    Ok(())
}

/// Parse TOML text into a `serde_json::Value` (`Value::Object`).
pub fn parse_toml_to_json(input: &str) -> Result<Value> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut parser = Parser::new(input);
    let mut root = Map::new();
    let mut current_table: Vec<String> = Vec::new();
    let mut table_states: std::collections::HashMap<Vec<String>, TableKind> =
        std::collections::HashMap::new();
    table_states.insert(Vec::new(), TableKind::Explicit);

    loop {
        parser.skip_ws_and_comments();
        if parser.is_eof() {
            break;
        }
        if parser.peek() == Some(b'[') {
            let is_array = parser.peek_at(1) == Some(b'[');
            parser.pos += if is_array { 2 } else { 1 };
            let path = parser.parse_dotted_key()?;
            parser.skip_horiz_ws();
            if is_array {
                if !(parser.peek() == Some(b']') && parser.peek_at(1) == Some(b']')) {
                    return Err(parser.err("expected ']]' closing array-of-tables header"));
                }
                parser.pos += 2;
            } else {
                if parser.peek() != Some(b']') {
                    return Err(parser.err("expected ']' closing table header"));
                }
                parser.pos += 1;
            }
            parser.expect_line_end()?;

            if is_array {
                open_array_table(&mut root, &path, &mut table_states)
                    .map_err(|e| parser.err(e))?;
            } else {
                open_standard_table(&mut root, &path, &mut table_states)
                    .map_err(|e| parser.err(e))?;
            }
            current_table = path;
        } else {
            let key_path = parser.parse_dotted_key()?;
            parser.skip_horiz_ws();
            if parser.peek() != Some(b'=') {
                return Err(parser.err("expected '=' after key"));
            }
            parser.pos += 1;
            let val = parser.parse_value()?;
            parser.expect_line_end()?;

            let table_map = navigate_active_table_mut(&mut root, &current_table)
                .map_err(|e| parser.err(e))?;
            let mut full_path = current_table.clone();
            full_path.extend(key_path.iter().cloned());
            let mut inline_set = HashSet::new();
            for (k, state) in &table_states {
                if *state == TableKind::Inline {
                    inline_set.insert(k.clone());
                }
            }
            let mut cur = table_map;
            for (idx, seg) in key_path.iter().enumerate() {
                let mut abs_prefix = current_table.clone();
                abs_prefix.extend(key_path[..=idx].iter().cloned());
                if idx + 1 == key_path.len() {
                    if cur.contains_key(seg) {
                        return Err(parser.err(format!("duplicate key '{}'", full_path.join("."))));
                    }
                    if matches!(val, Value::Object(_)) {
                        table_states.insert(abs_prefix, TableKind::Inline);
                    }
                    cur.insert(seg.clone(), val);
                    break;
                }
                if matches!(table_states.get(&abs_prefix), Some(TableKind::Inline)) {
                    return Err(parser.err(format!(
                        "cannot extend inline table '{}'",
                        abs_prefix.join(".")
                    )));
                }
                table_states
                    .entry(abs_prefix.clone())
                    .or_insert(TableKind::Implicit);
                let entry = cur
                    .entry(seg.clone())
                    .or_insert_with(|| Value::Object(Map::new()));
                cur = match entry {
                    Value::Object(m) => m,
                    _ => {
                        return Err(parser.err(format!(
                            "key '{}' conflicts with non-table value",
                            abs_prefix.join(".")
                        )));
                    }
                };
            }
            let _ = inline_set;
        }
    }

    Ok(Value::Object(root))
}

fn navigate_active_table_mut<'a>(
    root: &'a mut Map<String, Value>,
    path: &[String],
) -> Result<&'a mut Map<String, Value>> {
    let mut cur = root;
    for seg in path {
        let entry = cur
            .get_mut(seg)
            .ok_or_else(|| anyhow::anyhow!("missing table segment '{seg}'"))?;
        cur = match entry {
            Value::Object(m) => m,
            Value::Array(arr) => match arr.last_mut() {
                Some(Value::Object(m)) => m,
                _ => bail!("array table '{seg}' has no active object element"),
            },
            _ => bail!("'{seg}' is not a table"),
        };
    }
    Ok(cur)
}

fn open_standard_table(
    root: &mut Map<String, Value>,
    path: &[String],
    states: &mut std::collections::HashMap<Vec<String>, TableKind>,
) -> Result<()> {
    let mut cur = root;
    for (idx, seg) in path.iter().enumerate() {
        let prefix = path[..=idx].to_vec();
        let is_last = idx + 1 == path.len();
        if is_last {
            match states.get(&prefix) {
                Some(TableKind::Explicit) => bail!("duplicate table [{}]", path.join(".")),
                Some(TableKind::Inline) => {
                    bail!("cannot reopen inline table [{}]", path.join("."))
                }
                Some(TableKind::ArrayOfTables) => {
                    bail!(
                        "table [{}] conflicts with existing array of tables [[{}]]",
                        path.join("."),
                        path.join(".")
                    )
                }
                Some(TableKind::Implicit) | None => {}
            }
            let entry = cur
                .entry(seg.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if !matches!(entry, Value::Object(_)) {
                bail!("table [{}] conflicts with non-table value", path.join("."));
            }
            states.insert(prefix, TableKind::Explicit);
            return Ok(());
        }

        let entry = cur
            .entry(seg.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        cur = match entry {
            Value::Object(m) => {
                if matches!(states.get(&prefix), Some(TableKind::Inline)) {
                    bail!("cannot extend inline table '{}'", prefix.join("."));
                }
                states.entry(prefix).or_insert(TableKind::Implicit);
                m
            }
            Value::Array(arr) => match arr.last_mut() {
                Some(Value::Object(m)) => m,
                _ => bail!("array table '{}' has no active element", prefix.join(".")),
            },
            _ => bail!("'{}' is not a table", prefix.join(".")),
        };
    }
    Ok(())
}

fn open_array_table(
    root: &mut Map<String, Value>,
    path: &[String],
    states: &mut std::collections::HashMap<Vec<String>, TableKind>,
) -> Result<()> {
    let mut cur = root;
    for (idx, seg) in path.iter().enumerate() {
        let prefix = path[..=idx].to_vec();
        let is_last = idx + 1 == path.len();
        if is_last {
            match states.get(&prefix) {
                Some(TableKind::Explicit | TableKind::Implicit | TableKind::Inline) => {
                    bail!(
                        "array of tables [[{}]] conflicts with existing table",
                        path.join(".")
                    );
                }
                Some(TableKind::ArrayOfTables) | None => {}
            }
            // Reset any subtable states under this array-of-tables prefix for the new element.
            states.retain(|k, _| !(k.len() > prefix.len() && k.starts_with(&prefix)));
            states.insert(prefix, TableKind::ArrayOfTables);
            let entry = cur
                .entry(seg.clone())
                .or_insert_with(|| Value::Array(Vec::new()));
            match entry {
                Value::Array(arr) => {
                    arr.push(Value::Object(Map::new()));
                    return Ok(());
                }
                _ => bail!("[[{}]] conflicts with non-array value", path.join(".")),
            }
        }

        let entry = cur
            .entry(seg.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        cur = match entry {
            Value::Object(m) => {
                if matches!(states.get(&prefix), Some(TableKind::Inline)) {
                    bail!("cannot extend inline table '{}'", prefix.join("."));
                }
                states.entry(prefix).or_insert(TableKind::Implicit);
                m
            }
            Value::Array(arr) => match arr.last_mut() {
                Some(Value::Object(m)) => m,
                _ => bail!("array table '{}' has no active element", prefix.join(".")),
            },
            _ => bail!("'{}' is not a table", prefix.join(".")),
        };
    }
    Ok(())
}

/// Format a `serde_json::Value` into readable TOML.
pub fn json_to_toml(val: &Value) -> String {
    let mut out = String::new();
    if let Value::Object(map) = val {
        write_table_body(&mut out, &[], map, false);
    }
    out
}

fn is_array_of_tables(val: &Value) -> bool {
    matches!(val, Value::Array(arr) if !arr.is_empty() && arr.iter().all(|item| item.is_object()))
}

fn format_key(key: &str) -> String {
    if !key.is_empty()
        && key
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        key.to_owned()
    } else {
        format_basic_string(key)
    }
}

fn format_key_path(path: &[String]) -> String {
    path.iter()
        .map(|s| format_key(s))
        .collect::<Vec<_>>()
        .join(".")
}

fn format_basic_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\u{0008}' => out.push_str("\\b"),
            '\u{000C}' => out.push_str("\\f"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04X}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn format_inline_value(val: &Value) -> String {
    match val {
        Value::Null => "\"\"".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => format_basic_string(s),
        Value::Array(arr) => {
            let items: Vec<String> = arr
                .iter()
                .filter(|v| !v.is_null())
                .map(format_inline_value)
                .collect();
            format!("[{}]", items.join(", "))
        }
        Value::Object(map) => {
            let entries: Vec<String> = map
                .iter()
                .filter(|(_, v)| !v.is_null())
                .map(|(k, v)| format!("{} = {}", format_key(k), format_inline_value(v)))
                .collect();
            format!("{{ {} }}", entries.join(", "))
        }
    }
}

fn write_table_body(
    out: &mut String,
    path: &[String],
    map: &Map<String, Value>,
    inside_array_table: bool,
) {
    let mut scalars = Vec::new();
    let mut subtables = Vec::new();
    let mut table_arrays = Vec::new();

    for (k, v) in map {
        if v.is_null() {
            continue;
        }
        match v {
            Value::Object(sub) => {
                if inside_array_table || sub.is_empty() {
                    scalars.push((k, v));
                } else {
                    subtables.push((k, sub));
                }
            }
            _ if !inside_array_table && is_array_of_tables(v) => {
                if let Value::Array(arr) = v {
                    table_arrays.push((k, arr));
                }
            }
            _ => scalars.push((k, v)),
        }
    }

    for (k, v) in scalars {
        out.push_str(&format!("{} = {}\n", format_key(k), format_inline_value(v)));
    }

    for (k, sub) in subtables {
        let mut child_path = path.to_vec();
        child_path.push(k.clone());
        let has_direct_scalars = sub
            .values()
            .any(|v| !v.is_null() && !matches!(v, Value::Object(m) if !m.is_empty()) && !is_array_of_tables(v));
        if has_direct_scalars {
            if !out.is_empty() && !out.ends_with("\n\n") {
                out.push('\n');
            }
            out.push_str(&format!("[{}]\n", format_key_path(&child_path)));
        }
        write_table_body(out, &child_path, sub, false);
    }

    for (k, arr) in table_arrays {
        let mut child_path = path.to_vec();
        child_path.push(k.clone());
        for item in arr {
            if let Value::Object(item_map) = item {
                if !out.is_empty() && !out.ends_with("\n\n") {
                    out.push('\n');
                }
                out.push_str(&format!("[[{}]]\n", format_key_path(&child_path)));
                write_table_body(out, &child_path, item_map, true);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{DeploymentMode, Settings};

    #[test]
    fn parses_nixos_ansible_multi_machine_toml_config() {
        let toml = r#"
# Misakas managed configuration (NixOS / Ansible generated)
[site]
id = "us-site-01" # inline comment
mode = "federation"
description = """
Primary GPU cluster in US-East
with SPIFFE peering."""
admins = ["alice@us-site-01", "ops@us-site-01"]
auto_wake_on_result = true

[site.http]
listen_addr = "127.0.0.1:8787"
peer_listen_addr = "0.0.0.0:8788"
allow_non_loopback = true
max_body_bytes = 33_554_432 # 32 MiB

[site.workers]
managed = true
auto_discover = false
workspaces_dir = '/var/lib/misakas/workspaces'

[[site.workers.entries]]
name = "claude-code"
harness = "claude-code"
wrapper = "misaka-worker-claude"
enabled = true
env = { ANTHROPIC_MODEL = "claude-sonnet-4-5", RUST_LOG = "info" }

[spiffe]
socket = "unix:///run/spire/sockets/agent.sock"
trust_domains = ["corp.example.org"]
auto_accept_peers = [
    "spiffe://corp.example.org/site/us-site-02",
    "spiffe://corp.example.org/site/eu-*", # trailing comment
]

[[agents]]
name = "claude-code"
kind = "service"
harness = "claude-code"
model = "claude-sonnet-4-5"
description = "Cluster coding assistant"
allow = ["alice@us-site-01", "bob@us-site-03"]
hold = ["*@us-site-02"]
approvers = ["alice@us-site-01"]
sharable = true
unmatched = "reject"
"#;

        let json_val = parse_toml_to_json(toml).unwrap();
        let settings: Settings = serde_json::from_value(json_val).unwrap();
        let site = settings.site().unwrap();
        assert_eq!(site.site_id, "us-site-01");
        assert_eq!(site.mode, DeploymentMode::Federation);
        assert!(site.site_id_explicit);
        assert_eq!(site.admins, vec!["alice@us-site-01", "ops@us-site-01"]);
        assert_eq!(site.max_body_bytes, 33_554_432);
        assert!(site.managed_workers);
        assert!(!site.auto_discover_workers);
        assert_eq!(site.worker_entries.len(), 1);
        assert_eq!(
            site.worker_entries[0]
                .env
                .get("ANTHROPIC_MODEL")
                .map(String::as_str),
            Some("claude-sonnet-4-5")
        );
        assert_eq!(
            site.auto_accept_peers,
            vec![
                "spiffe://corp.example.org/site/us-site-02",
                "spiffe://corp.example.org/site/eu-*",
            ]
        );
        assert_eq!(site.agents.len(), 1);
        let agent = &site.agents[0];
        assert_eq!(agent.address, "claude-code@us-site-01");
        assert_eq!(agent.name.as_deref(), Some("claude-code"));
        assert_eq!(agent.harness.as_deref(), Some("claude-code"));
        assert_eq!(agent.model.as_deref(), Some("claude-sonnet-4-5"));
        assert_eq!(agent.allow, vec!["alice@us-site-01", "bob@us-site-03"]);
        assert_eq!(agent.hold, vec!["*@us-site-02"]);
        assert_eq!(agent.approvers, vec!["alice@us-site-01"]);
        assert_eq!(agent.sharable, Some(true));
        assert_eq!(agent.unmatched.as_deref(), Some("reject"));
    }

    #[test]
    fn json_to_toml_round_trips_settings_cleanly() {
        let doc = serde_json::json!({
            "site": {
                "id": "home-lab",
                "mode": "local",
                "description": "Local box",
                "http": {
                    "listen_addr": "127.0.0.1:8787"
                },
                "workers": {
                    "managed": true,
                    "entries": [
                        {
                            "name": "codex",
                            "harness": "codex",
                            "env": { "FOO": "bar" }
                        }
                    ]
                }
            }
        });
        let toml_text = json_to_toml(&doc);
        assert!(toml_text.contains("[site]"));
        assert!(toml_text.contains("[[site.workers.entries]]"));
        let reparsed = parse_toml_to_json(&toml_text).unwrap();
        assert_eq!(reparsed, doc);
    }

    #[test]
    fn supports_dotted_keys_numbers_and_rejects_conflicts() {
        let val = parse_toml_to_json(
            r#"
a.b.c = 42
a.b.flag = true
a.b.ratio = 1.5e2
a.b.hex = 0xff
"#,
        )
        .unwrap();
        assert_eq!(val["a"]["b"]["c"], 42);
        assert_eq!(val["a"]["b"]["flag"], true);
        assert_eq!(val["a"]["b"]["ratio"], 150.0);
        assert_eq!(val["a"]["b"]["hex"], 255);

        assert!(parse_toml_to_json("a = 1\na = 2\n").is_err());
        assert!(parse_toml_to_json("[a]\nx = 1\n[a]\ny = 2\n").is_err());
        assert!(parse_toml_to_json("a = \"unclosed").is_err());
    }
}
