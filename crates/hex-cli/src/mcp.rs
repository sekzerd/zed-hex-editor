//! A Model Context Protocol server over stdio.
//!
//! Zed's agent panel talks to this process so it can inspect and patch bytes
//! with exact offsets instead of guessing at text. Every tool opens the file
//! through the same memory-mapped, constant-memory engine as the TUI, so a
//! multi-gigabyte file costs no more than a small one.

use std::io::{self, BufRead, Write};

use hex_core::{find_all, format_hexdump, parse_input, HexDocument, HexdumpOptions, InputFormat};
use serde_json::{json, Value};

/// Largest range a single `hex_read` will render.
const MAX_READ: u64 = 1 << 20;

pub fn serve() -> Result<(), String> {
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    let mut stdout = io::stdout();
    let mut line = String::new();

    loop {
        line.clear();
        let read = reader.read_line(&mut line).map_err(|err| err.to_string())?;
        if read == 0 {
            break;
        }
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }

        let request: Value = match serde_json::from_str(trimmed) {
            Ok(value) => value,
            // A malformed line is not worth killing the session over.
            Err(_) => continue,
        };

        if let Some(response) = handle(&request) {
            let text = serde_json::to_string(&response).map_err(|err| err.to_string())?;
            stdout
                .write_all(text.as_bytes())
                .map_err(|err| err.to_string())?;
            stdout.write_all(b"\n").map_err(|err| err.to_string())?;
            stdout.flush().map_err(|err| err.to_string())?;
        }
    }

    Ok(())
}

fn handle(request: &Value) -> Option<Value> {
    let id = request.get("id").cloned();
    let method = request
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = request.get("params").cloned().unwrap_or(Value::Null);

    match method {
        "initialize" => Some(success(
            id,
            json!({
                "protocolVersion": "2024-11-05",
                "capabilities": { "tools": {} },
                "serverInfo": {
                    "name": "hex-editor",
                    "version": env!("CARGO_PKG_VERSION"),
                },
            }),
        )),
        "notifications/initialized" | "notifications/cancelled" => None,
        "ping" => Some(success(id, json!({}))),
        "tools/list" => Some(success(id, json!({ "tools": tool_definitions() }))),
        "tools/call" => Some(call_tool(id, &params)),
        other => {
            if id.is_some() {
                Some(failure(id, -32601, &format!("unknown method {other:?}")))
            } else {
                None
            }
        }
    }
}

fn success(id: Option<Value>, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id.unwrap_or(Value::Null), "result": result })
}

fn failure(id: Option<Value>, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id.unwrap_or(Value::Null),
        "error": { "code": code, "message": message },
    })
}

fn call_tool(id: Option<Value>, params: &Value) -> Value {
    let name = params
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let args = params
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));

    let outcome = match name {
        "hex_info" => tool_info(&args),
        "hex_read" => tool_read(&args),
        "hex_search" => tool_search(&args),
        "hex_write" => tool_write(&args),
        "hex_insert" => tool_insert(&args),
        "hex_delete" => tool_delete(&args),
        "hex_replace" => tool_replace(&args),
        other => Err(format!("unknown tool {other:?}")),
    };

    match outcome {
        Ok(text) => success(id, json!({ "content": [{ "type": "text", "text": text }] })),
        Err(message) => success(
            id,
            json!({
                "content": [{ "type": "text", "text": message }],
                "isError": true,
            }),
        ),
    }
}

fn tool_info(args: &Value) -> Result<String, String> {
    let path = string_arg(args, "path")?;
    let doc = open(&path)?;
    let total = doc.len();

    let mut out = String::new();
    out.push_str(&format!("path: {path}\n"));
    out.push_str(&format!("size: {total} bytes (0x{total:X})\n"));
    out.push_str(&format!(
        "kind: {}\n",
        if crate::looks_binary(&doc) {
            "binary"
        } else {
            "text"
        }
    ));
    if total > 0 {
        out.push('\n');
        out.push_str(&format_hexdump(
            &doc,
            0,
            256.min(total),
            &HexdumpOptions::for_len(total),
        ));
    }
    Ok(out)
}

fn tool_read(args: &Value) -> Result<String, String> {
    let path = string_arg(args, "path")?;
    let doc = open(&path)?;

    let offset = u64_arg(args, "offset")?.unwrap_or(0);
    let length = u64_arg(args, "length")?.unwrap_or(256).min(MAX_READ);

    let mut options = HexdumpOptions::for_len(doc.len());
    if let Some(width) = u64_arg(args, "width")? {
        options.width = width.max(1) as usize;
    }
    Ok(format_hexdump(&doc, offset, length, &options))
}

fn tool_search(args: &Value) -> Result<String, String> {
    let path = string_arg(args, "path")?;
    let doc = open(&path)?;

    let needle = bytes_arg(args, "pattern")?;
    if needle.is_empty() {
        return Err("pattern is empty".to_string());
    }

    let from = u64_arg(args, "from")?.unwrap_or(0);
    let limit = u64_arg(args, "limit")?.unwrap_or(100).max(1) as usize;

    let hits = find_all(&doc, &needle, from, limit);
    if hits.is_empty() {
        return Ok("no matches".to_string());
    }

    let mut out = String::new();
    for hit in &hits {
        out.push_str(&format!("0x{hit:X}\n"));
    }
    out.push_str(&format!("{} match(es)\n", hits.len()));
    Ok(out)
}

fn tool_write(args: &Value) -> Result<String, String> {
    let path = string_arg(args, "path")?;
    let offset = u64_arg(args, "offset")?.ok_or("offset is required")?;
    let bytes = bytes_arg(args, "data")?;

    let mut doc = open_or_create(&path)?;
    doc.replace(offset, bytes.len() as u64, &bytes);
    doc.save().map_err(|err| format!("{path}: {err}"))?;
    Ok(format!(
        "wrote {} byte(s) at 0x{offset:X}; file is now {} bytes",
        bytes.len(),
        doc.len()
    ))
}

fn tool_insert(args: &Value) -> Result<String, String> {
    let path = string_arg(args, "path")?;
    let offset = u64_arg(args, "offset")?.ok_or("offset is required")?;
    let bytes = bytes_arg(args, "data")?;

    let mut doc = open_or_create(&path)?;
    doc.insert(offset, &bytes);
    doc.save().map_err(|err| format!("{path}: {err}"))?;
    Ok(format!(
        "inserted {} byte(s) at 0x{offset:X}; file is now {} bytes",
        bytes.len(),
        doc.len()
    ))
}

fn tool_delete(args: &Value) -> Result<String, String> {
    let path = string_arg(args, "path")?;
    let offset = u64_arg(args, "offset")?.ok_or("offset is required")?;
    let length = u64_arg(args, "length")?.ok_or("length is required")?;

    let mut doc = open_or_create(&path)?;
    doc.delete(offset, length);
    doc.save().map_err(|err| format!("{path}: {err}"))?;
    Ok(format!(
        "deleted {length} byte(s) at 0x{offset:X}; file is now {} bytes",
        doc.len()
    ))
}

fn tool_replace(args: &Value) -> Result<String, String> {
    let path = string_arg(args, "path")?;
    let offset = u64_arg(args, "offset")?.ok_or("offset is required")?;
    let length = u64_arg(args, "length")?.unwrap_or(0);
    let bytes = bytes_arg(args, "data")?;

    let mut doc = open_or_create(&path)?;
    doc.replace(offset, length, &bytes);
    doc.save().map_err(|err| format!("{path}: {err}"))?;
    Ok(format!(
        "replaced {length} byte(s) at 0x{offset:X} with {} byte(s); file is now {} bytes",
        bytes.len(),
        doc.len()
    ))
}

fn open(path: &str) -> Result<HexDocument, String> {
    HexDocument::open(path).map_err(|err| format!("{path}: {err}"))
}

fn open_or_create(path: &str) -> Result<HexDocument, String> {
    HexDocument::open_or_create(path).map_err(|err| format!("{path}: {err}"))
}

fn string_arg(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| format!("missing string argument {key:?}"))
}

fn u64_arg(args: &Value, key: &str) -> Result<Option<u64>, String> {
    match args.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(number)) => number
            .as_u64()
            .map(Some)
            .ok_or_else(|| format!("{key} must be a non-negative integer")),
        Some(Value::String(text)) => crate::parse_number(text).map(Some),
        _ => Err(format!("{key} must be a number")),
    }
}

fn bytes_arg(args: &Value, key: &str) -> Result<Vec<u8>, String> {
    let data = string_arg(args, key)?;
    let format = match args.get("format").and_then(Value::as_str) {
        Some(name) => InputFormat::parse(name).ok_or_else(|| format!("unknown format {name:?}"))?,
        None => InputFormat::Hex,
    };
    parse_input(&data, format)
}

fn tool_definitions() -> Value {
    json!([
        {
            "name": "hex_info",
            "description": "Report a file's size, whether it looks binary, and a hex preview of its first 256 bytes.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "hex_read",
            "description": "Render a byte range as a hex dump with offsets and an ASCII column. Reads only the requested window, so it is safe on very large files.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path." },
                    "offset": { "type": "integer", "description": "First byte to read (default 0)." },
                    "length": { "type": "integer", "description": "Bytes to read (default 256, max 1048576)." },
                    "width": { "type": "integer", "description": "Bytes per line (default 16)." }
                },
                "required": ["path"]
            }
        },
        {
            "name": "hex_search",
            "description": "Find a byte pattern and return the matching offsets. Streams the file, so memory stays constant.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path." },
                    "pattern": { "type": "string", "description": "Bytes to find, e.g. \"4d 5a\" or \"hello\"." },
                    "format": { "type": "string", "enum": ["hex", "text"], "description": "How to read `pattern` (default hex)." },
                    "from": { "type": "integer", "description": "Offset to start searching from (default 0)." },
                    "limit": { "type": "integer", "description": "Maximum matches (default 100)." }
                },
                "required": ["path", "pattern"]
            }
        },
        {
            "name": "hex_write",
            "description": "Overwrite bytes at an offset, extending the file if the range runs past the end. Same-length edits are written in place, so a small patch to a huge file is cheap.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path." },
                    "offset": { "type": "integer", "description": "First byte to overwrite." },
                    "data": { "type": "string", "description": "Bytes to write, e.g. \"de ad be ef\" or \"hello\"." },
                    "format": { "type": "string", "enum": ["hex", "text"], "description": "How to read `data` (default hex)." }
                },
                "required": ["path", "offset", "data"]
            }
        },
        {
            "name": "hex_insert",
            "description": "Insert bytes at an offset, shifting the rest of the file right.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path." },
                    "offset": { "type": "integer", "description": "Where to insert." },
                    "data": { "type": "string", "description": "Bytes to insert." },
                    "format": { "type": "string", "enum": ["hex", "text"], "description": "How to read `data` (default hex)." }
                },
                "required": ["path", "offset", "data"]
            }
        },
        {
            "name": "hex_delete",
            "description": "Remove bytes, shifting the rest of the file left.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path." },
                    "offset": { "type": "integer", "description": "First byte to remove." },
                    "length": { "type": "integer", "description": "How many bytes to remove." }
                },
                "required": ["path", "offset", "length"]
            }
        },
        {
            "name": "hex_replace",
            "description": "Replace a byte range with new bytes. Use this when the replacement differs in length from the range.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "path": { "type": "string", "description": "File path." },
                    "offset": { "type": "integer", "description": "First byte of the range." },
                    "length": { "type": "integer", "description": "How many bytes to replace." },
                    "data": { "type": "string", "description": "Replacement bytes." },
                    "format": { "type": "string", "enum": ["hex", "text"], "description": "How to read `data` (default hex)." }
                },
                "required": ["path", "offset", "length", "data"]
            }
        }
    ])
}
