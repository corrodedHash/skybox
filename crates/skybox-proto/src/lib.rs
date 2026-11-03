//! Newline-delimited JSON-RPC 2.0 framing and envelope helpers.
//!
//! Both wires use this crate: MCP over stdio (OpenCode ↔ `skybox-mcp`) and the
//! restricted bridge protocol over a Unix socket (`skybox-mcp` ↔
//! `skybox-bridge`). Framing is deliberately a line, so either side can be
//! exercised with a pipe and a string.

#![forbid(unsafe_code)]

use std::io::{self, BufRead, Read, Write};

use serde_json::{json, Map, Value};

pub const SUPPORTED_PROTOCOLS: &[&str] = &[
    "2024-11-05",
    "2025-03-26",
    "2025-06-18",
    "2025-11-25",
];
pub const DEFAULT_PROTOCOL: &str = "2025-06-18";

/// Read one newline-terminated frame, at most `max` bytes of payload.
///
/// Returns `None` at EOF before any byte. The caller must reject a returned
/// buffer longer than `max`: that is how an unterminated oversize request is
/// reported without reading it all.
pub fn read_frame<R: BufRead>(reader: &mut R, max: usize) -> io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    let read = {
        let mut limited = reader.by_ref().take(max as u64 + 1);
        limited.read_until(b'\n', &mut buf)?
    };
    if read == 0 {
        return Ok(None);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    }
    Ok(Some(buf))
}

pub fn parse_frame(frame: &[u8]) -> Result<Value, serde_json::Error> {
    serde_json::from_slice(frame)
}

pub fn write_frame<W: Write>(writer: &mut W, value: &Value) -> io::Result<()> {
    serde_json::to_writer(&mut *writer, value)
        .map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;
    writer.write_all(b"\n")?;
    writer.flush()
}

fn envelope(id: Option<&Value>) -> Map<String, Value> {
    let mut map = Map::new();
    map.insert("jsonrpc".to_owned(), Value::String("2.0".to_owned()));
    map.insert("id".to_owned(), id.cloned().unwrap_or(Value::Null));
    map
}

pub fn result(id: Option<&Value>, result: Value) -> Value {
    let mut map = envelope(id);
    map.insert("result".to_owned(), result);
    Value::Object(map)
}

pub fn error(id: Option<&Value>, code: i64, message: &str, data: Option<Value>) -> Value {
    let mut error = Map::new();
    error.insert("code".to_owned(), json!(code));
    error.insert("message".to_owned(), Value::String(message.to_owned()));
    if let Some(data) = data {
        error.insert("data".to_owned(), data);
    }
    let mut map = envelope(id);
    map.insert("error".to_owned(), Value::Object(error));
    Value::Object(map)
}

/// A successful MCP tool result whose text is the serialized payload.
pub fn tool_success(id: Option<&Value>, payload: &Value) -> Value {
    result(
        id,
        json!({
            "content": [{"type": "text", "text": payload.to_string()}],
            "isError": false,
        }),
    )
}

/// A failed MCP tool result. Tool failures are results, not protocol errors;
/// the model is supposed to see them.
pub fn tool_failure(id: Option<&Value>, message: &str) -> Value {
    result(
        id,
        json!({
            "content": [{"type": "text", "text": message}],
            "isError": true,
        }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn reads_one_frame_and_stops_at_newline() {
        let mut input = Cursor::new(b"{\"a\":1}\n{\"b\":2}\n".to_vec());
        let first = read_frame(&mut input, 1024).unwrap().unwrap();
        assert_eq!(first, b"{\"a\":1}");
        let second = read_frame(&mut input, 1024).unwrap().unwrap();
        assert_eq!(second, b"{\"b\":2}");
        assert!(read_frame(&mut input, 1024).unwrap().is_none());
    }

    #[test]
    fn returns_oversize_without_newline_for_the_caller_to_reject() {
        let mut input = Cursor::new(vec![b'x'; 32]);
        let frame = read_frame(&mut input, 16).unwrap().unwrap();
        assert!(frame.len() > 16);
    }

    #[test]
    fn writes_one_line() {
        let mut out = Vec::new();
        write_frame(&mut out, &json!({"ok": true})).unwrap();
        assert_eq!(out, b"{\"ok\":true}\n");
    }

    #[test]
    fn error_keeps_data() {
        let value = error(None, -32602, "bad", Some(json!({"skybox": "not-exported"})));
        assert_eq!(value["error"]["data"]["skybox"], "not-exported");
        assert!(value["id"].is_null());
    }
}
