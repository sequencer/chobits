//! Zero-dependency TOML subset parser (`toml_lite`) for worker configuration loading.
//!
//! Converts TOML configuration files into `serde_json::Value` without introducing
//! additional crate dependencies into `chobits-core`.

use crate::types::WorkerError;
use serde_json::{Map, Number, Value};
use std::collections::{HashMap, HashSet};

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

    fn err(&self, msg: impl std::fmt::Display) -> WorkerError {
        let (line, col) = self.line_col();
        WorkerError::Config(format!("TOML parse error at line {line}, column {col}: {msg}"))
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

    fn expect_line_end(&mut self) -> Result<(), WorkerError> {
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

    fn parse_bare_key(&mut self) -> Result<String, WorkerError> {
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

    fn parse_basic_string(&mut self) -> Result<String, WorkerError> {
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

    fn parse_multiline_basic_string(&mut self) -> Result<String, WorkerError> {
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

    fn parse_escape(&mut self) -> Result<char, WorkerError> {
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

    fn parse_unicode_escape(&mut self, digits: usize) -> Result<char, WorkerError> {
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

    fn parse_literal_string(&mut self) -> Result<String, WorkerError> {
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

    fn parse_multiline_literal_string(&mut self) -> Result<String, WorkerError> {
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

    fn parse_single_key(&mut self) -> Result<String, WorkerError> {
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

    fn parse_dotted_key(&mut self) -> Result<Vec<String>, WorkerError> {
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

    fn parse_value(&mut self) -> Result<Value, WorkerError> {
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

    fn parse_array(&mut self) -> Result<Value, WorkerError> {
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

    fn parse_inline_table(&mut self) -> Result<Value, WorkerError> {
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
                .map_err(|msg| self.err(format!("{msg} (in inline table)")))?;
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

    fn parse_primitive(&mut self) -> Result<Value, WorkerError> {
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
) -> Result<(), String> {
    let mut cur = target;
    for (idx, seg) in path.iter().enumerate() {
        let prefix = path[..=idx].to_vec();
        if idx + 1 == path.len() {
            if cur.contains_key(seg) {
                return Err(format!("duplicate key '{}'", path.join(".")));
            }
            if matches!(val, Value::Object(_)) {
                inline_defined.insert(prefix);
            }
            cur.insert(seg.clone(), val);
            return Ok(());
        }
        if inline_defined.contains(&prefix) {
            return Err(format!("cannot extend inline table '{}'", prefix.join(".")));
        }
        let entry = cur
            .entry(seg.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        cur = match entry {
            Value::Object(m) => m,
            _ => {
                return Err(format!(
                    "key '{}' conflicts with existing non-table value",
                    prefix.join(".")
                ));
            }
        };
    }
    Ok(())
}

/// Parse TOML text into a `serde_json::Value` (`Value::Object`).
pub fn parse_toml_to_json(input: &str) -> Result<Value, WorkerError> {
    let input = input.strip_prefix('\u{feff}').unwrap_or(input);
    let mut parser = Parser::new(input);
    let mut root = Map::new();
    let mut current_table: Vec<String> = Vec::new();
    let mut table_states: HashMap<Vec<String>, TableKind> = HashMap::new();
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
        }
    }

    Ok(Value::Object(root))
}

fn navigate_active_table_mut<'a>(
    root: &'a mut Map<String, Value>,
    path: &[String],
) -> Result<&'a mut Map<String, Value>, String> {
    let mut cur = root;
    for seg in path {
        let entry = cur
            .get_mut(seg)
            .ok_or_else(|| format!("missing table segment '{seg}'"))?;
        cur = match entry {
            Value::Object(m) => m,
            Value::Array(arr) => match arr.last_mut() {
                Some(Value::Object(m)) => m,
                _ => return Err(format!("array table '{seg}' has no active object element")),
            },
            _ => return Err(format!("'{seg}' is not a table")),
        };
    }
    Ok(cur)
}

fn open_standard_table(
    root: &mut Map<String, Value>,
    path: &[String],
    states: &mut HashMap<Vec<String>, TableKind>,
) -> Result<(), String> {
    let mut cur = root;
    for (idx, seg) in path.iter().enumerate() {
        let prefix = path[..=idx].to_vec();
        let is_last = idx + 1 == path.len();
        if is_last {
            match states.get(&prefix) {
                Some(TableKind::Explicit) => {
                    return Err(format!("duplicate table [{}]", path.join(".")));
                }
                Some(TableKind::Inline) => {
                    return Err(format!("cannot reopen inline table [{}]", path.join(".")));
                }
                Some(TableKind::ArrayOfTables) => {
                    return Err(format!(
                        "table [{}] conflicts with existing array of tables [[{}]]",
                        path.join("."),
                        path.join(".")
                    ));
                }
                Some(TableKind::Implicit) | None => {}
            }
            let entry = cur
                .entry(seg.clone())
                .or_insert_with(|| Value::Object(Map::new()));
            if !matches!(entry, Value::Object(_)) {
                return Err(format!(
                    "table [{}] conflicts with non-table value",
                    path.join(".")
                ));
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
                    return Err(format!("cannot extend inline table '{}'", prefix.join(".")));
                }
                states.entry(prefix).or_insert(TableKind::Implicit);
                m
            }
            Value::Array(arr) => match arr.last_mut() {
                Some(Value::Object(m)) => m,
                _ => return Err(format!("array table '{}' has no active element", prefix.join("."))),
            },
            _ => return Err(format!("'{}' is not a table", prefix.join("."))),
        };
    }
    Ok(())
}

fn open_array_table(
    root: &mut Map<String, Value>,
    path: &[String],
    states: &mut HashMap<Vec<String>, TableKind>,
) -> Result<(), String> {
    let mut cur = root;
    for (idx, seg) in path.iter().enumerate() {
        let prefix = path[..=idx].to_vec();
        let is_last = idx + 1 == path.len();
        if is_last {
            match states.get(&prefix) {
                Some(TableKind::Explicit | TableKind::Implicit | TableKind::Inline) => {
                    return Err(format!(
                        "array of tables [[{}]] conflicts with existing table",
                        path.join(".")
                    ));
                }
                Some(TableKind::ArrayOfTables) | None => {}
            }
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
                _ => return Err(format!("[[{}]] conflicts with non-array value", path.join("."))),
            }
        }

        let entry = cur
            .entry(seg.clone())
            .or_insert_with(|| Value::Object(Map::new()));
        cur = match entry {
            Value::Object(m) => {
                if matches!(states.get(&prefix), Some(TableKind::Inline)) {
                    return Err(format!("cannot extend inline table '{}'", prefix.join(".")));
                }
                states.entry(prefix).or_insert(TableKind::Implicit);
                m
            }
            Value::Array(arr) => match arr.last_mut() {
                Some(Value::Object(m)) => m,
                _ => return Err(format!("array table '{}' has no active element", prefix.join("."))),
            },
            _ => return Err(format!("'{}' is not a table", prefix.join("."))),
        };
    }
    Ok(())
}
