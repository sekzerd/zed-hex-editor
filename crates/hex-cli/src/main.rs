//! `hex` — the native engine behind the Zed hex editor.
//!
//! Subcommands:
//!   tui     interactive full-screen editor (memory-mapped, constant memory)
//!   mcp     Model Context Protocol server on stdio, for Zed's agent panel
//!   dump    hex dump a range
//!   read    read bytes (hex dump or raw)
//!   write   overwrite bytes at an offset
//!   insert  insert bytes at an offset
//!   delete  remove bytes
//!   replace replace a range
//!   search  find a byte pattern
//!   info    size, kind and a preview

mod mcp;
mod tui;

use std::collections::{HashMap, HashSet};
use std::io::{self, Write};
use std::path::PathBuf;
use std::process::ExitCode;

use hex_core::{find_all, format_hexdump, parse_input, HexDocument, HexdumpOptions, InputFormat};

/// Options that consume the following argument when written as `--key value`.
const VALUED_OPTIONS: &[&str] = &[
    "offset", "length", "width", "group", "format", "data", "pattern", "from", "limit",
];

/// Bytes shown by `dump` when no `--length` is given.
const DEFAULT_DUMP: u64 = 4096;

fn main() -> ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    match run(raw) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("hex: {message}");
            ExitCode::FAILURE
        }
    }
}

fn run(raw: Vec<String>) -> Result<(), String> {
    if raw.is_empty() || matches!(raw[0].as_str(), "-h" | "--help" | "help") {
        print_help();
        return Ok(());
    }

    let args = Args::parse(raw)?;
    match args.command.as_str() {
        "tui" | "edit" => {
            let path = PathBuf::from(args.positional(0, "path")?);
            tui::run(path)
        }
        "mcp" => mcp::serve(),
        "dump" => cmd_dump(&args),
        "read" => cmd_read(&args),
        "write" => cmd_write(&args),
        "insert" => cmd_insert(&args),
        "delete" => cmd_delete(&args),
        "replace" => cmd_replace(&args),
        "search" => cmd_search(&args),
        "info" => cmd_info(&args),
        other => Err(format!("unknown command {other:?} (try `hex --help`)")),
    }
}

fn cmd_dump(args: &Args) -> Result<(), String> {
    let path = args.positional(0, "path")?;
    let doc = open(&path)?;
    let total = doc.len();

    let offset = args.number("offset")?.unwrap_or(0);
    let length = match args.number("length")? {
        Some(length) => length,
        None => total.saturating_sub(offset).min(DEFAULT_DUMP),
    };

    let mut options = HexdumpOptions::for_len(total);
    if let Some(width) = args.number("width")? {
        options.width = width.max(1) as usize;
    }
    if let Some(group) = args.number("group")? {
        options.group = group.max(1) as usize;
    }
    options.uppercase = args.flag("uppercase");
    options.show_ascii = !args.flag("no-ascii");

    print!("{}", format_hexdump(&doc, offset, length, &options));

    let shown = (offset.saturating_add(length)).min(total);
    if shown < total {
        println!("... {} more bytes (use --offset / --length)", total - shown);
    }
    Ok(())
}

fn cmd_read(args: &Args) -> Result<(), String> {
    let path = args.positional(0, "path")?;
    let doc = open(&path)?;

    let offset = args.number("offset")?.unwrap_or(0);
    let length = args
        .number("length")?
        .unwrap_or(256)
        .min(hex_core::document::MAX_READ);

    if args.option("format") == Some("raw") {
        let bytes = doc
            .read_range(offset, length)
            .map_err(|err| format!("{path}: {err}"))?;
        io::stdout()
            .write_all(&bytes)
            .map_err(|err| err.to_string())?;
    } else {
        let options = HexdumpOptions::for_len(doc.len());
        print!("{}", format_hexdump(&doc, offset, length, &options));
    }
    Ok(())
}

fn cmd_write(args: &Args) -> Result<(), String> {
    let path = args.positional(0, "path")?;
    let offset = args
        .number("offset")?
        .ok_or_else(|| "--offset is required".to_string())?;
    let bytes = args.bytes("data")?;

    let mut doc = open_or_create(&path)?;
    // Writing past the end extends the file, which is what a hex editor does
    // when you type beyond the last byte.
    doc.replace(offset, bytes.len() as u64, &bytes);
    doc.save().map_err(|err| format!("{path}: {err}"))?;
    println!("wrote {} byte(s) at 0x{offset:X}", bytes.len());
    Ok(())
}

fn cmd_insert(args: &Args) -> Result<(), String> {
    let path = args.positional(0, "path")?;
    let offset = args
        .number("offset")?
        .ok_or_else(|| "--offset is required".to_string())?;
    let bytes = args.bytes("data")?;

    let mut doc = open_or_create(&path)?;
    doc.insert(offset, &bytes);
    doc.save().map_err(|err| format!("{path}: {err}"))?;
    println!("inserted {} byte(s) at 0x{offset:X}", bytes.len());
    Ok(())
}

fn cmd_delete(args: &Args) -> Result<(), String> {
    let path = args.positional(0, "path")?;
    let offset = args
        .number("offset")?
        .ok_or_else(|| "--offset is required".to_string())?;
    let length = args
        .number("length")?
        .ok_or_else(|| "--length is required".to_string())?;

    let mut doc = open_or_create(&path)?;
    doc.delete(offset, length);
    doc.save().map_err(|err| format!("{path}: {err}"))?;
    println!("deleted {length} byte(s) at 0x{offset:X}");
    Ok(())
}

fn cmd_replace(args: &Args) -> Result<(), String> {
    let path = args.positional(0, "path")?;
    let offset = args
        .number("offset")?
        .ok_or_else(|| "--offset is required".to_string())?;
    let length = args.number("length")?.unwrap_or(0);
    let bytes = args.bytes("data")?;

    let mut doc = open_or_create(&path)?;
    doc.replace(offset, length, &bytes);
    doc.save().map_err(|err| format!("{path}: {err}"))?;
    println!(
        "replaced {length} byte(s) at 0x{offset:X} with {} byte(s)",
        bytes.len()
    );
    Ok(())
}

fn cmd_search(args: &Args) -> Result<(), String> {
    let path = args.positional(0, "path")?;
    let doc = open(&path)?;

    let pattern = args
        .option("pattern")
        .ok_or_else(|| "--pattern is required".to_string())?;
    // `h:` forces hex, matching the TUI's search prompt.
    let (pattern, format) = match pattern.strip_prefix("h:") {
        Some(rest) => (rest, InputFormat::Hex),
        None => (pattern, args.input_format("text")?),
    };
    let needle = parse_input(pattern, format)?;
    if needle.is_empty() {
        return Err("empty pattern".to_string());
    }

    let from = args.number("from")?.unwrap_or(0);
    let limit = args.number("limit")?.unwrap_or(100).max(1) as usize;

    let hits = find_all(&doc, &needle, from, limit);
    if hits.is_empty() {
        println!("no matches");
    } else {
        for hit in &hits {
            println!("0x{hit:X}");
        }
        println!("{} match(es)", hits.len());
    }
    Ok(())
}

fn cmd_info(args: &Args) -> Result<(), String> {
    let path = args.positional(0, "path")?;
    let doc = open(&path)?;
    let total = doc.len();

    println!("path: {path}");
    println!("size: {total} bytes (0x{total:X})");
    println!(
        "kind: {}",
        if looks_binary(&doc) { "binary" } else { "text" }
    );
    if total > 0 {
        println!();
        print!(
            "{}",
            format_hexdump(&doc, 0, 256.min(total), &HexdumpOptions::for_len(total))
        );
    }
    Ok(())
}

fn open(path: &str) -> Result<HexDocument, String> {
    HexDocument::open(path).map_err(|err| format!("{path}: {err}"))
}

fn open_or_create(path: &str) -> Result<HexDocument, String> {
    HexDocument::open_or_create(path).map_err(|err| format!("{path}: {err}"))
}

/// A cheap heuristic for the `info` command: NUL bytes or a high share of
/// non-printable bytes mean the file is not worth showing as text.
pub(crate) fn looks_binary(doc: &HexDocument) -> bool {
    let sample = doc.read_range(0, 8192).unwrap_or_default();
    if sample.is_empty() {
        return false;
    }
    if sample.contains(&0) {
        return true;
    }
    let non_text = sample
        .iter()
        .filter(|byte| !(0x09..=0x0d).contains(*byte) && !(0x20..=0x7e).contains(*byte))
        .count();
    non_text * 100 > sample.len() * 30
}

/// Parses `123`, `0x7b`, `1k`, `4M`, `2G`.
pub(crate) fn parse_number(input: &str) -> Result<u64, String> {
    let text = input.trim().replace('_', "");
    if text.is_empty() {
        return Err("empty number".to_string());
    }

    let (digits, multiplier) = match text.chars().last() {
        Some('k') | Some('K') => (&text[..text.len() - 1], 1024u64),
        Some('m') | Some('M') => (&text[..text.len() - 1], 1024 * 1024),
        Some('g') | Some('G') => (&text[..text.len() - 1], 1024 * 1024 * 1024),
        _ => (text.as_str(), 1),
    };

    let value = match digits
        .strip_prefix("0x")
        .or_else(|| digits.strip_prefix("0X"))
    {
        Some(hex) => u64::from_str_radix(hex, 16),
        None => digits.parse::<u64>(),
    }
    .map_err(|_| format!("invalid number {input:?}"))?;

    value
        .checked_mul(multiplier)
        .ok_or_else(|| format!("number too large: {input:?}"))
}

struct Args {
    command: String,
    positional: Vec<String>,
    options: HashMap<String, String>,
    flags: HashSet<String>,
}

impl Args {
    fn parse(raw: Vec<String>) -> Result<Self, String> {
        let mut command = String::new();
        let mut positional = Vec::new();
        let mut options = HashMap::new();
        let mut flags = HashSet::new();

        let mut index = 0;
        while index < raw.len() {
            let arg = &raw[index];
            if let Some(rest) = arg.strip_prefix("--") {
                if let Some((key, value)) = rest.split_once('=') {
                    options.insert(key.to_string(), value.to_string());
                } else if VALUED_OPTIONS.contains(&rest) {
                    let value = raw
                        .get(index + 1)
                        .ok_or_else(|| format!("--{rest} needs a value"))?;
                    options.insert(rest.to_string(), value.clone());
                    index += 1;
                } else {
                    flags.insert(rest.to_string());
                }
            } else if command.is_empty() {
                command = arg.clone();
            } else {
                positional.push(arg.clone());
            }
            index += 1;
        }

        Ok(Self {
            command,
            positional,
            options,
            flags,
        })
    }

    fn positional(&self, index: usize, name: &str) -> Result<String, String> {
        self.positional
            .get(index)
            .cloned()
            .ok_or_else(|| format!("missing <{name}>"))
    }

    fn option(&self, key: &str) -> Option<&str> {
        self.options.get(key).map(String::as_str)
    }

    fn flag(&self, key: &str) -> bool {
        self.flags.contains(key)
    }

    fn number(&self, key: &str) -> Result<Option<u64>, String> {
        match self.option(key) {
            Some(value) => parse_number(value).map(Some),
            None => Ok(None),
        }
    }

    fn input_format(&self, default: &str) -> Result<InputFormat, String> {
        let name = self.option("format").unwrap_or(default);
        InputFormat::parse(name).ok_or_else(|| format!("unknown format {name:?} (hex or text)"))
    }

    fn bytes(&self, key: &str) -> Result<Vec<u8>, String> {
        let data = self
            .option(key)
            .ok_or_else(|| format!("--{key} is required"))?;
        parse_input(data, self.input_format("hex")?)
    }
}

fn print_help() {
    println!(
        "\
hex — byte-level viewer and editor for any file

USAGE
  hex <command> [options]

COMMANDS
  tui <path>                     interactive editor (memory-mapped, constant memory)
  mcp                            Model Context Protocol server on stdio
  dump <path>                    hex dump a range
  read <path>                    read bytes as a hex dump, or raw with --format raw
  write <path>                   overwrite bytes at --offset with --data
  insert <path>                  insert --data at --offset
  delete <path>                  remove --length bytes at --offset
  replace <path>                 replace --length bytes at --offset with --data
  search <path>                  find --pattern, printing matching offsets
  info <path>                    size, kind and a preview

OPTIONS
  --offset N      byte offset (decimal, 0x hex, or 1k / 4M / 2G)
  --length N      number of bytes
  --width N       bytes per line for dumps (default 16)
  --group N       group bytes visually every N columns
  --format F      hex | text for --data and --pattern; hex | raw for read
  --data S        bytes to write, e.g. --data \"de ad be ef\"
  --pattern S     bytes to search for
  --from N        start offset for search
  --limit N       maximum matches (default 100)
  --uppercase     uppercase hex digits in dumps
  --no-ascii      omit the ASCII column

EXAMPLES
  hex dump firmware.bin --offset 0x100 --length 128
  hex search disk.img --pattern \"h:4d 5a\" --limit 5
  hex write notes.txt --offset 0 --data \"hello\" --format text
  hex tui huge.iso
"
    );
}
