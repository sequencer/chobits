//! Streaming, bounded-memory NDJSON / JSON-RPC line reader and compactor powered by `struson`.
//!
//! Normal lines `<= soft_line_bytes` (256 KiB) bypass `struson` completely on a zero-overhead fast
//! path. Lines exceeding `soft_line_bytes` stream through `struson::reader::JsonStreamReader` ->
//! `JsonStreamWriter` in O(1) memory per skipped string or nested array element, guaranteeing valid
//! JSON output while recording exact untruncated UTF-8 byte lengths of truncated strings.

use std::cell::Cell;
use std::collections::BTreeMap;
use std::io::{self, BufReader, Cursor, Read, Write};
use std::rc::Rc;

use struson::reader::{JsonReader, JsonStreamReader, ReaderSettings, ValueType};
use struson::writer::{JsonStreamWriter, JsonWriter};

use crate::types::{
    MAX_CHECKPOINT_BODY_BYTES, MAX_FRAME_LINE_BYTES, decode_utf8_lossy, truncate_valid_utf8,
};

const STREAM_CHUNK_SIZE: usize = 64 * 1024;
const STRING_READ_SCRATCH_BYTES: usize = 8 * 1024;
const MAX_JSON_NESTING_DEPTH: usize = 64;
const MAX_TRACKED_PATH_DEPTH: usize = 12;
pub const COMPACT_STRING_PREVIEW_BYTES: usize = 4 * 1024;

/// Single line produced by [`read_json_stream_lines`].
#[derive(Debug, Clone, Default)]
pub struct JsonStreamLine {
    /// Valid UTF-8 line (verbatim if `<= soft_line_bytes` or non-JSON; compacted valid JSON if
    /// streaming compaction ran).
    pub line: String,
    /// Total raw input bytes of this line before any compaction (excluding trailing `\n`).
    pub raw_bytes: usize,
    /// Exact decoded UTF-8 byte lengths of any JSON strings truncated during streaming, keyed by
    /// dot-separated JSON path (e.g. `"params.item.aggregatedOutput"`).
    pub truncated_string_bytes: BTreeMap<String, u64>,
    /// `true` if any string, nested array, or non-JSON oversized line was compacted/truncated.
    pub was_compacted: bool,
}

/// Configuration for streaming JSON line reading and compaction.
#[derive(Debug, Clone, Copy)]
pub struct JsonStreamConfig {
    /// Lines `<= soft_line_bytes` take the fast path verbatim. Also acts as the structural output
    /// budget when skipping deep array elements / object keys during streaming compaction.
    pub soft_line_bytes: usize,
    /// Retention cap for ordinary/tool string values during streaming compaction.
    pub string_preview_bytes: usize,
    /// Extra per-line byte budget reserved for potential assistant response text fields
    /// (`MAX_CHECKPOINT_BODY_BYTES + 1024` on pipe stdout readers; `0` on `raw_frames`).
    pub response_string_budget: usize,
}

impl JsonStreamConfig {
    /// Preset for JSON-RPC / NDJSON child stdout pipes: preserves legal `<= 4 MiB` assistant reply
    /// strings (and `> 4 MiB` length detection) while streaming arbitrary tool outputs and nested
    /// history arrays in bounded memory.
    pub const fn pipe_rpc() -> Self {
        Self {
            soft_line_bytes: MAX_FRAME_LINE_BYTES,
            string_preview_bytes: COMPACT_STRING_PREVIEW_BYTES,
            response_string_budget: MAX_CHECKPOINT_BODY_BYTES + 1024,
        }
    }

    /// Preset for persisted diagnostic `raw_frames`: strictly targets `<= max_bytes` with 4 KiB
    /// string previews and zero response-string overrun budget.
    pub const fn raw_frame(max_bytes: usize) -> Self {
        Self {
            soft_line_bytes: max_bytes,
            string_preview_bytes: COMPACT_STRING_PREVIEW_BYTES,
            response_string_budget: 0,
        }
    }
}

fn is_response_text_key(key: &str) -> bool {
    matches!(
        key,
        "text"
            | "delta"
            | "text_delta"
            | "response"
            | "final_text"
            | "result"
            | "content"
            | "last_assistant_message"
            | "lastAssistantMessage"
    )
}

fn is_preserved_control_key(key: &str) -> bool {
    matches!(
        key,
        "id" | "type"
            | "method"
            | "event"
            | "status"
            | "state"
            | "error"
            | "usage"
            | "tokenUsage"
            | "modelUsage"
            | "total_cost_usd"
            | "session_id"
            | "sessionId"
            | "threadId"
            | "thread_id"
            | "turnId"
            | "turn_id"
            | "conversationId"
            | "conversation_id"
            | "name"
            | "tool"
            | "toolName"
            | "tool_name"
            | "role"
            | "text"
            | "response"
            | "result"
            | "final_text"
            | "finished_reason"
            | "step_type"
            | "step_index"
            | "success"
    )
}

struct CountingWriter<'a> {
    buf: &'a mut Vec<u8>,
    written: Rc<Cell<usize>>,
}

impl Write for CountingWriter<'_> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.buf.extend_from_slice(data);
        self.written.set(self.buf.len());
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct CompactState {
    cfg: JsonStreamConfig,
    written: Rc<Cell<usize>>,
    remaining_response_budget: usize,
    retained_response_bytes: usize,
    path: Vec<String>,
    last_member_key: Option<String>,
    truncated_string_bytes: BTreeMap<String, u64>,
    was_compacted: bool,
}

impl CompactState {
    fn new(cfg: JsonStreamConfig, written: Rc<Cell<usize>>) -> Self {
        Self {
            cfg,
            written,
            remaining_response_budget: cfg.response_string_budget,
            retained_response_bytes: 0,
            path: Vec::new(),
            last_member_key: None,
            truncated_string_bytes: BTreeMap::new(),
            was_compacted: false,
        }
    }

    fn structural_bytes(&self) -> usize {
        self.written
            .get()
            .saturating_sub(self.retained_response_bytes)
    }

    fn soft_structural_threshold(&self) -> usize {
        self.cfg.soft_line_bytes.saturating_sub(4 * 1024)
    }

    fn copy_value<R: JsonReader, W: JsonWriter>(
        &mut self,
        reader: &mut R,
        writer: &mut W,
        depth: usize,
    ) -> Result<(), ()> {
        if depth >= MAX_JSON_NESTING_DEPTH {
            reader.skip_value().map_err(|_| ())?;
            writer.null_value().map_err(|_| ())?;
            self.was_compacted = true;
            return Ok(());
        }

        match reader.peek().map_err(|_| ())? {
            ValueType::Null => {
                reader.next_null().map_err(|_| ())?;
                writer.null_value().map_err(|_| ())?;
            }
            ValueType::Boolean => {
                let b = reader.next_bool().map_err(|_| ())?;
                writer.bool_value(b).map_err(|_| ())?;
            }
            ValueType::Number => {
                let n = reader.next_number_as_str().map_err(|_| ())?;
                writer.number_value_from_string(n).map_err(|_| ())?;
            }
            ValueType::String => {
                let eligible = self.remaining_response_budget > 0
                    && depth <= 4
                    && self
                        .last_member_key
                        .as_deref()
                        .is_some_and(is_response_text_key);
                let cap = if eligible {
                    self.cfg
                        .string_preview_bytes
                        .max(self.remaining_response_budget)
                } else {
                    self.cfg.string_preview_bytes
                };

                let mut sr = reader.next_string_reader().map_err(|_| ())?;
                let prefix_limit = cap.saturating_add(4);
                let mut prefix: Vec<u8> = Vec::new();
                let mut scratch = [0u8; STRING_READ_SCRATCH_BYTES];
                let mut total_utf8_bytes: u64 = 0;

                loop {
                    let n = match sr.read(&mut scratch) {
                        Ok(0) => break,
                        Ok(n) => n,
                        Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                        Err(_) => return Err(()),
                    };
                    total_utf8_bytes = total_utf8_bytes.saturating_add(n as u64);
                    if prefix.len() < prefix_limit {
                        let take = (prefix_limit - prefix.len()).min(n);
                        prefix.extend_from_slice(&scratch[..take]);
                    }
                }
                drop(sr);

                if total_utf8_bytes as usize <= cap {
                    let s = std::str::from_utf8(&prefix).map_err(|_| ())?;
                    if eligible && s.len() > self.cfg.string_preview_bytes {
                        let extra = s.len() - self.cfg.string_preview_bytes;
                        self.remaining_response_budget =
                            self.remaining_response_budget.saturating_sub(s.len());
                        self.retained_response_bytes =
                            self.retained_response_bytes.saturating_add(extra);
                    }
                    writer.string_value(s).map_err(|_| ())?;
                } else {
                    let mut end = cap.min(prefix.len());
                    while end > 0 && std::str::from_utf8(&prefix[..end]).is_err() {
                        end -= 1;
                    }
                    let truncated = std::str::from_utf8(&prefix[..end]).unwrap_or("");
                    if eligible && end > self.cfg.string_preview_bytes {
                        let extra = end - self.cfg.string_preview_bytes;
                        self.remaining_response_budget =
                            self.remaining_response_budget.saturating_sub(end);
                        self.retained_response_bytes =
                            self.retained_response_bytes.saturating_add(extra);
                    }
                    writer.string_value(truncated).map_err(|_| ())?;
                    self.was_compacted = true;
                    if !self.path.is_empty() {
                        self.truncated_string_bytes
                            .insert(self.path.join("."), total_utf8_bytes);
                    }
                }
            }
            ValueType::Array => {
                reader.begin_array().map_err(|_| ())?;
                writer.begin_array().map_err(|_| ())?;
                let saved_member = self.last_member_key.clone();
                let mut idx: usize = 0;
                while reader.has_next().map_err(|_| ())? {
                    if depth >= 1
                        && idx >= 8
                        && self.structural_bytes() >= self.soft_structural_threshold()
                    {
                        reader.skip_value().map_err(|_| ())?;
                        self.was_compacted = true;
                    } else {
                        let tracked = self.path.len() < MAX_TRACKED_PATH_DEPTH;
                        if tracked {
                            self.path.push(idx.to_string());
                        }
                        self.last_member_key = saved_member.clone();
                        self.copy_value(reader, writer, depth + 1)?;
                        if tracked {
                            self.path.pop();
                        }
                    }
                    idx += 1;
                }
                self.last_member_key = saved_member;
                reader.end_array().map_err(|_| ())?;
                writer.end_array().map_err(|_| ())?;
            }
            ValueType::Object => {
                reader.begin_object().map_err(|_| ())?;
                writer.begin_object().map_err(|_| ())?;
                let saved_member = self.last_member_key.clone();
                let mut member_idx: usize = 0;
                while reader.has_next().map_err(|_| ())? {
                    let key = reader.next_name_owned().map_err(|_| ())?;
                    if depth >= 2
                        && member_idx >= 16
                        && self.structural_bytes() >= self.soft_structural_threshold()
                        && !is_preserved_control_key(&key)
                    {
                        reader.skip_value().map_err(|_| ())?;
                        self.was_compacted = true;
                    } else {
                        writer.name(&key).map_err(|_| ())?;
                        let tracked = self.path.len() < MAX_TRACKED_PATH_DEPTH;
                        if tracked {
                            self.path.push(key.clone());
                        }
                        self.last_member_key = Some(key);
                        self.copy_value(reader, writer, depth + 1)?;
                        if tracked {
                            self.path.pop();
                        }
                    }
                    member_idx += 1;
                }
                self.last_member_key = saved_member;
                reader.end_object().map_err(|_| ())?;
                writer.end_object().map_err(|_| ())?;
            }
        }
        Ok(())
    }
}

/// Compact a single JSON document from `reader_src` in streaming bounded memory using `struson`.
pub fn compact_json_reader<R: Read>(
    reader_src: R,
    cfg: JsonStreamConfig,
) -> Result<JsonStreamLine, ()> {
    let settings = ReaderSettings {
        track_path: false,
        ..Default::default()
    };
    let buffered = BufReader::with_capacity(16 * 1024, reader_src);
    let mut reader = JsonStreamReader::new_custom(buffered, settings);
    let mut out: Vec<u8> = Vec::with_capacity(cfg.soft_line_bytes.min(16 * 1024));
    let written = Rc::new(Cell::new(0usize));
    let mut state = CompactState::new(cfg, Rc::clone(&written));

    {
        let mut writer = JsonStreamWriter::new(CountingWriter {
            buf: &mut out,
            written: Rc::clone(&written),
        });
        state.copy_value(&mut reader, &mut writer, 0)?;
        writer.finish_document().map_err(|_| ())?;
    }
    reader.consume_trailing_whitespace().map_err(|_| ())?;

    let line = String::from_utf8(out).map_err(|_| ())?;
    let raw_bytes = line.len();
    Ok(JsonStreamLine {
        line,
        raw_bytes,
        truncated_string_bytes: state.truncated_string_bytes,
        was_compacted: state.was_compacted,
    })
}

/// Compact an in-memory JSON string to fit within `max_bytes` for `raw_frames` persistence,
/// without injecting synthetic keys. Falls back to `truncate_valid_utf8` if non-JSON or still
/// oversized.
pub fn compact_json_str_for_frame(scrubbed: &str, max_bytes: usize) -> String {
    if scrubbed.len() <= max_bytes {
        return scrubbed.to_owned();
    }
    let trimmed = scrubbed.trim_start();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(compacted) =
            compact_json_reader(scrubbed.as_bytes(), JsonStreamConfig::raw_frame(max_bytes))
        && compacted.line.len() <= max_bytes
    {
        return compacted.line;
    }
    truncate_valid_utf8(scrubbed, max_bytes)
}

struct LineRemainderReader<'a, R: Read> {
    stream: &'a mut R,
    chunk: &'a mut [u8],
    pos: &'a mut usize,
    filled: &'a mut usize,
    chunk_nl: Option<usize>,
    hit_newline: bool,
    eof: bool,
    extra_bytes: usize,
}

impl<'a, R: Read> LineRemainderReader<'a, R> {
    fn new(
        stream: &'a mut R,
        chunk: &'a mut [u8],
        pos: &'a mut usize,
        filled: &'a mut usize,
    ) -> Self {
        let chunk_nl = if *pos < *filled {
            chunk[*pos..*filled]
                .iter()
                .position(|&b| b == b'\n')
                .map(|rel| *pos + rel)
        } else {
            None
        };
        Self {
            stream,
            chunk,
            pos,
            filled,
            chunk_nl,
            hit_newline: false,
            eof: false,
            extra_bytes: 0,
        }
    }

    fn refill_chunk(&mut self) -> io::Result<usize> {
        loop {
            match self.stream.read(self.chunk) {
                Ok(0) => {
                    self.eof = true;
                    self.chunk_nl = None;
                    return Ok(0);
                }
                Ok(n) => {
                    *self.pos = 0;
                    *self.filled = n;
                    self.chunk_nl = self.chunk[..n].iter().position(|&b| b == b'\n');
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.eof = true;
                    self.chunk_nl = None;
                    return Err(e);
                }
            }
        }
    }

    fn drain_to_newline(&mut self) {
        while !self.hit_newline && !self.eof {
            if *self.pos < *self.filled {
                if let Some(nl_abs) = self.chunk_nl {
                    let rel_nl = nl_abs.saturating_sub(*self.pos);
                    self.extra_bytes = self.extra_bytes.saturating_add(rel_nl);
                    *self.pos = nl_abs + 1;
                    self.chunk_nl = None;
                    self.hit_newline = true;
                    break;
                }
                self.extra_bytes = self.extra_bytes.saturating_add(*self.filled - *self.pos);
                *self.pos = *self.filled;
            } else if matches!(self.refill_chunk(), Ok(0) | Err(_)) {
                break;
            }
        }
    }
}

impl<R: Read> Read for LineRemainderReader<'_, R> {
    fn read(&mut self, dst: &mut [u8]) -> io::Result<usize> {
        if self.hit_newline || self.eof || dst.is_empty() {
            return Ok(0);
        }
        loop {
            if *self.pos < *self.filled {
                if let Some(nl_abs) = self.chunk_nl {
                    let rel_nl = nl_abs.saturating_sub(*self.pos);
                    if rel_nl == 0 {
                        *self.pos = nl_abs + 1;
                        self.chunk_nl = None;
                        self.hit_newline = true;
                        return Ok(0);
                    }
                    let to_copy = rel_nl.min(dst.len());
                    dst[..to_copy].copy_from_slice(&self.chunk[*self.pos..*self.pos + to_copy]);
                    *self.pos += to_copy;
                    self.extra_bytes = self.extra_bytes.saturating_add(to_copy);
                    if to_copy == rel_nl {
                        *self.pos = nl_abs + 1;
                        self.chunk_nl = None;
                        self.hit_newline = true;
                    }
                    return Ok(to_copy);
                }
                let avail = *self.filled - *self.pos;
                let to_copy = avail.min(dst.len());
                dst[..to_copy].copy_from_slice(&self.chunk[*self.pos..*self.pos + to_copy]);
                *self.pos += to_copy;
                self.extra_bytes = self.extra_bytes.saturating_add(to_copy);
                return Ok(to_copy);
            }
            if self.refill_chunk()? == 0 {
                return Ok(0);
            }
        }
    }
}

fn first_non_ascii_ws(bytes: &[u8]) -> Option<u8> {
    bytes.iter().copied().find(|b| !b.is_ascii_whitespace())
}

fn emit_plain_line<F: FnMut(JsonStreamLine)>(
    buf: &mut Vec<u8>,
    raw_bytes: usize,
    max_bytes: usize,
    was_compacted: bool,
    on_line: &mut F,
) {
    while buf.last() == Some(&b'\r') {
        buf.pop();
    }
    if !buf.is_empty() {
        let decoded = decode_utf8_lossy(buf);
        let line = truncate_valid_utf8(&decoded, max_bytes);
        buf.clear();
        on_line(JsonStreamLine {
            line,
            raw_bytes,
            truncated_string_bytes: BTreeMap::new(),
            was_compacted,
        });
    } else {
        buf.clear();
    }
}

/// Read NDJSON / JSON-RPC lines from `stream` in 64 KiB chunks.
///
/// Lines `<= cfg.soft_line_bytes` bypass `struson` completely. Larger JSON lines stream through
/// `struson` in bounded memory so arbitrarily large tool outputs or historical arrays never corrupt
/// JSON-RPC framing or OOM the worker.
pub fn read_json_stream_lines<R: Read, F: FnMut(JsonStreamLine)>(
    mut stream: R,
    mut on_line: F,
    cfg: JsonStreamConfig,
) {
    let mut chunk = vec![0u8; STREAM_CHUNK_SIZE];
    let mut pos: usize = 0;
    let mut filled: usize = 0;
    let mut line_buf: Vec<u8> = Vec::new();
    let mut eof = false;

    loop {
        if pos >= filled {
            if eof {
                break;
            }
            match stream.read(&mut chunk) {
                Ok(0) => break,
                Ok(n) => {
                    pos = 0;
                    filled = n;
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }

        let slice = &chunk[pos..filled];
        if let Some(rel_nl) = slice.iter().position(|&b| b == b'\n') {
            if line_buf.len().saturating_add(rel_nl) <= cfg.soft_line_bytes {
                line_buf.extend_from_slice(&slice[..rel_nl]);
                pos += rel_nl + 1;
                let raw_bytes = line_buf.len();
                emit_plain_line(
                    &mut line_buf,
                    raw_bytes,
                    cfg.soft_line_bytes,
                    false,
                    &mut on_line,
                );
                continue;
            }
            // Oversized line whose newline is already in `chunk`: fill prefix up to soft_line_bytes
            // and let the streaming JSON compactor consume the rest cleanly up to `\n`.
            let take = cfg.soft_line_bytes.saturating_sub(line_buf.len());
            line_buf.extend_from_slice(&slice[..take]);
            pos += take;
        } else if line_buf.len().saturating_add(slice.len()) <= cfg.soft_line_bytes {
            line_buf.extend_from_slice(slice);
            pos = filled;
            continue;
        } else {
            let take = cfg.soft_line_bytes.saturating_sub(line_buf.len());
            line_buf.extend_from_slice(&slice[..take]);
            pos += take;
        }

        // Oversized line (> cfg.soft_line_bytes): stream through `struson` if JSON, else drain.
        let mut rem = LineRemainderReader::new(&mut stream, &mut chunk, &mut pos, &mut filled);
        let starts_json = matches!(first_non_ascii_ws(&line_buf), Some(b'{' | b'['));
        if starts_json {
            let compact_res = compact_json_reader(Cursor::new(&line_buf).chain(&mut rem), cfg);
            rem.drain_to_newline();
            let total_raw = line_buf.len().saturating_add(rem.extra_bytes);
            if rem.eof {
                eof = true;
            }
            match compact_res {
                Ok(mut compacted) => {
                    compacted.raw_bytes = total_raw;
                    line_buf.clear();
                    if !compacted.line.is_empty() {
                        on_line(compacted);
                    }
                }
                Err(()) => {
                    emit_plain_line(
                        &mut line_buf,
                        total_raw,
                        cfg.soft_line_bytes,
                        true,
                        &mut on_line,
                    );
                }
            }
        } else {
            rem.drain_to_newline();
            let total_raw = line_buf.len().saturating_add(rem.extra_bytes);
            if rem.eof {
                eof = true;
            }
            emit_plain_line(
                &mut line_buf,
                total_raw,
                cfg.soft_line_bytes,
                true,
                &mut on_line,
            );
        }
    }

    if !line_buf.is_empty() {
        let raw_bytes = line_buf.len();
        emit_plain_line(
            &mut line_buf,
            raw_bytes,
            cfg.soft_line_bytes,
            false,
            &mut on_line,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    #[test]
    fn fast_path_emits_normal_lines_verbatim() {
        let input = "{\"id\":1,\"ok\":true}\r\n{\"id\":2,\"msg\":\"hello\"}\n\n";
        let mut lines = Vec::new();
        read_json_stream_lines(input.as_bytes(), |l| lines.push(l), JsonStreamConfig::pipe_rpc());
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0].line, "{\"id\":1,\"ok\":true}");
        assert!(!lines[0].was_compacted);
        assert!(lines[0].truncated_string_bytes.is_empty());
        assert_eq!(lines[1].line, "{\"id\":2,\"msg\":\"hello\"}");
    }

    #[test]
    fn streams_multi_megabyte_tool_output_with_exact_byte_count_and_preserves_next_line() {
        let big_output = "X".repeat(6 * 1024 * 1024);
        let line1 = json!({
            "method": "item/completed",
            "params": {
                "item": {
                    "id": "cmd-6m",
                    "type": "commandExecution",
                    "command": ["cat", "huge.log"],
                    "aggregatedOutput": big_output,
                    "exitCode": 0
                }
            }
        })
        .to_string();
        let line2 = json!({"id": 99, "result": {"ok": true}}).to_string();
        let payload = format!("{line1}\n{line2}\n");

        let mut out = Vec::new();
        read_json_stream_lines(
            payload.as_bytes(),
            |l| out.push(l),
            JsonStreamConfig::pipe_rpc(),
        );
        assert_eq!(out.len(), 2);
        assert!(out[0].was_compacted);
        assert!(out[0].line.len() <= MAX_FRAME_LINE_BYTES);
        assert_eq!(
            out[0]
                .truncated_string_bytes
                .get("params.item.aggregatedOutput"),
            Some(&(6 * 1024 * 1024))
        );
        let parsed1: Value = serde_json::from_str(&out[0].line).expect("valid compacted JSON");
        assert_eq!(parsed1["params"]["item"]["id"], "cmd-6m");
        assert_eq!(parsed1["params"]["item"]["exitCode"], 0);
        assert_eq!(
            parsed1["params"]["item"]["aggregatedOutput"]
                .as_str()
                .unwrap()
                .len(),
            COMPACT_STRING_PREVIEW_BYTES
        );

        assert!(!out[1].was_compacted);
        let parsed2: Value = serde_json::from_str(&out[1].line).expect("second line intact");
        assert_eq!(parsed2["id"], 99);
    }

    #[test]
    fn preserves_legal_assistant_final_text_up_to_4mib_and_caps_above_4mib() {
        let reply_3m = "A".repeat(3 * 1024 * 1024);
        let line_3m = json!({"type": "result", "result": reply_3m}).to_string() + "\n";
        let mut out_3m = Vec::new();
        read_json_stream_lines(
            line_3m.as_bytes(),
            |l| out_3m.push(l),
            JsonStreamConfig::pipe_rpc(),
        );
        assert_eq!(out_3m.len(), 1);
        let parsed: Value = serde_json::from_str(&out_3m[0].line).unwrap();
        assert_eq!(parsed["result"].as_str().unwrap().len(), 3 * 1024 * 1024);

        let reply_5m = "B".repeat(5 * 1024 * 1024);
        let line_5m = json!({"type": "result", "result": reply_5m}).to_string() + "\n";
        let mut out_5m = Vec::new();
        read_json_stream_lines(
            line_5m.as_bytes(),
            |l| out_5m.push(l),
            JsonStreamConfig::pipe_rpc(),
        );
        assert_eq!(out_5m.len(), 1);
        let parsed5: Value = serde_json::from_str(&out_5m[0].line).unwrap();
        let kept_len = parsed5["result"].as_str().unwrap().len();
        assert!(
            kept_len > MAX_CHECKPOINT_BODY_BYTES,
            "must remain > 4 MiB so AttemptCheckpointer detects FINAL_TEXT_LIMIT_SUMMARY"
        );
        assert!(kept_len <= MAX_CHECKPOINT_BODY_BYTES + 1024);
        assert_eq!(
            out_5m[0].truncated_string_bytes.get("result"),
            Some(&(5 * 1024 * 1024))
        );
    }

    #[test]
    fn compacts_oversized_nested_history_array_and_preserves_trailing_control_fields() {
        let mut turns = Vec::new();
        for i in 0..4000 {
            turns.push(json!({
                "turnId": format!("turn-{i}"),
                "summary": format!("historical turn payload number {i:06} with padding text")
            }));
        }
        let giant_resume = format!(
            "{{\"result\":{{\"thread\":{{\"turns\":{},\"id\":\"thr-abc\"}}}},\"id\":7}}\n{{\"id\":8}}\n",
            serde_json::to_string(&turns).unwrap()
        );
        assert!(giant_resume.len() > MAX_FRAME_LINE_BYTES);

        let mut out = Vec::new();
        read_json_stream_lines(
            giant_resume.as_bytes(),
            |l| out.push(l),
            JsonStreamConfig::pipe_rpc(),
        );
        assert_eq!(out.len(), 2);
        assert!(out[0].was_compacted);
        let parsed: Value = serde_json::from_str(&out[0].line).expect("valid compacted resume JSON");
        assert_eq!(parsed["id"], 7);
        assert_eq!(parsed["result"]["thread"]["id"], "thr-abc");
        assert!(
            parsed["result"]["thread"]["turns"]
                .as_array()
                .unwrap()
                .len()
                < 4000
        );
        assert_eq!(out[1].line, "{\"id\":8}");
    }

    #[test]
    fn malformed_oversized_json_drains_cleanly_without_corrupting_following_line() {
        let broken = format!("{{\"broken\":\"{}\n{{\"ok\":1}}\n", "z".repeat(300_000));
        let mut out = Vec::new();
        read_json_stream_lines(
            broken.as_bytes(),
            |l| out.push(l),
            JsonStreamConfig::pipe_rpc(),
        );
        assert_eq!(out.len(), 2);
        assert!(out[0].was_compacted);
        assert!(out[0].line.len() <= MAX_FRAME_LINE_BYTES);
        assert_eq!(out[1].line, "{\"ok\":1}");
    }

    #[test]
    fn multibyte_utf8_truncation_preserves_valid_boundaries() {
        let emojis = "🚀".repeat(120_000); // 480 KB
        let line = json!({"payload": emojis}).to_string() + "\n";
        let mut out = Vec::new();
        read_json_stream_lines(line.as_bytes(), |l| out.push(l), JsonStreamConfig::pipe_rpc());
        assert_eq!(out.len(), 1);
        let parsed: Value = serde_json::from_str(&out[0].line).expect("valid UTF-8 JSON");
        assert_eq!(
            out[0].truncated_string_bytes.get("payload"),
            Some(&(120_000 * 4))
        );
        let kept = parsed["payload"].as_str().unwrap();
        assert!(kept.len() <= COMPACT_STRING_PREVIEW_BYTES);
        assert!(kept.chars().all(|c| c == '🚀'));
    }
}
