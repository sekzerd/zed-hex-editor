use std::fmt::Write as _;

use crate::document::HexDocument;

/// How a byte string supplied by the user should be interpreted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputFormat {
    /// Hexadecimal digits, whitespace and separators allowed (`de ad be ef`).
    Hex,
    /// Raw UTF-8 text.
    Text,
}

impl InputFormat {
    pub fn parse(name: &str) -> Option<Self> {
        match name.to_ascii_lowercase().as_str() {
            "hex" => Some(Self::Hex),
            "text" | "ascii" | "utf8" | "utf-8" => Some(Self::Text),
            _ => None,
        }
    }
}

/// Turns user input into bytes.
pub fn parse_input(input: &str, format: InputFormat) -> Result<Vec<u8>, String> {
    match format {
        InputFormat::Text => Ok(input.as_bytes().to_vec()),
        InputFormat::Hex => {
            let cleaned = input.replace("0x", "").replace("0X", "");
            let mut out = Vec::with_capacity(cleaned.len() / 2);
            let mut high: Option<u8> = None;
            for ch in cleaned.chars() {
                if ch.is_whitespace() || ch == ',' || ch == '_' || ch == ':' {
                    continue;
                }
                let digit = ch
                    .to_digit(16)
                    .ok_or_else(|| format!("invalid hex digit {ch:?}"))?
                    as u8;
                match high.take() {
                    Some(high) => out.push(high << 4 | digit),
                    None => high = Some(digit),
                }
            }
            if high.is_some() {
                return Err("odd number of hex digits".to_string());
            }
            Ok(out)
        }
    }
}

/// Layout options for [`format_hexdump`].
#[derive(Clone, Debug)]
pub struct HexdumpOptions {
    /// Bytes shown per line.
    pub width: usize,
    /// Whether to append the printable-ASCII column.
    pub show_ascii: bool,
    pub uppercase: bool,
    /// Insert an extra space every `group` bytes; `1` disables grouping.
    pub group: usize,
    /// Digits used for the offset column (8 or 16).
    pub offset_width: usize,
}

impl Default for HexdumpOptions {
    fn default() -> Self {
        Self {
            width: 16,
            show_ascii: true,
            uppercase: false,
            group: 1,
            offset_width: 8,
        }
    }
}

impl HexdumpOptions {
    /// Defaults sized for a document of `len` bytes: 16-digit offsets once the
    /// file no longer fits in 32 bits.
    pub fn for_len(len: u64) -> Self {
        Self {
            offset_width: if len > u32::MAX as u64 { 16 } else { 8 },
            ..Self::default()
        }
    }

    fn hex_column_width(&self) -> usize {
        let width = self.width.max(1);
        let gaps = width.saturating_sub(1);
        let extra = if self.group > 1 {
            (width - 1) / self.group
        } else {
            0
        };
        width * 2 + gaps + extra
    }
}

/// Renders `len` bytes starting at `offset` as a classic hex dump.
///
/// Only the requested window is read, in bounded chunks, so this is safe to
/// call on a file of any size.
pub fn format_hexdump(
    doc: &HexDocument,
    offset: u64,
    len: u64,
    options: &HexdumpOptions,
) -> String {
    let total = doc.len();
    let start = offset.min(total);
    let end = start.saturating_add(len).min(total);
    let width = options.width.max(1);

    let mut out = String::new();
    let mut buf = vec![0u8; width * 128];
    let mut position = start;

    while position < end {
        let want = ((end - position) as usize).min(buf.len());
        let read = match doc.read_at(position, &mut buf[..want]) {
            Ok(read) => read,
            Err(_) => break,
        };
        if read == 0 {
            break;
        }

        let mut row = 0usize;
        while row < read {
            let row_len = (read - row).min(width);
            write_row(
                &mut out,
                position + row as u64,
                &buf[row..row + row_len],
                options,
            );
            row += row_len;
        }
        position += read as u64;
    }

    out
}

fn write_row(out: &mut String, offset: u64, bytes: &[u8], options: &HexdumpOptions) {
    let _ = write!(out, "{:0width$X}", offset, width = options.offset_width);
    out.push_str("  ");

    let mut column = 0usize;
    for (index, byte) in bytes.iter().enumerate() {
        if index > 0 {
            out.push(' ');
            column += 1;
            if options.group > 1 && index % options.group == 0 {
                out.push(' ');
                column += 1;
            }
        }
        if options.uppercase {
            let _ = write!(out, "{byte:02X}");
        } else {
            let _ = write!(out, "{byte:02x}");
        }
        column += 2;
    }

    if options.show_ascii {
        let target = options.hex_column_width();
        for _ in column..target {
            out.push(' ');
        }
        out.push_str("  |");
        for byte in bytes {
            out.push(if (0x20..=0x7e).contains(byte) {
                *byte as char
            } else {
                '.'
            });
        }
        for _ in bytes.len()..options.width.max(1) {
            out.push(' ');
        }
        out.push('|');
    }

    out.push('\n');
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hex_with_separators() {
        assert_eq!(
            parse_input("de ad  be,ef", InputFormat::Hex).unwrap(),
            vec![0xde, 0xad, 0xbe, 0xef]
        );
        assert_eq!(
            parse_input("0x41 0x42", InputFormat::Hex).unwrap(),
            b"AB".to_vec()
        );
        assert!(parse_input("abc", InputFormat::Hex).is_err());
    }

    #[test]
    fn parses_text_as_utf8() {
        assert_eq!(
            parse_input("héllo", InputFormat::Text).unwrap(),
            "héllo".as_bytes()
        );
    }

    #[test]
    fn renders_a_full_row() {
        let doc = HexDocument::from_bytes(b"Hello World!\n\x00\x01\x02".to_vec());
        let text = format_hexdump(&doc, 0, 16, &HexdumpOptions::default());
        assert_eq!(
            text,
            "00000000  48 65 6c 6c 6f 20 57 6f 72 6c 64 21 0a 00 01 02  |Hello World!....|\n"
        );
    }

    #[test]
    fn renders_a_partial_tail_row() {
        let doc = HexDocument::from_bytes(b"abc".to_vec());
        let text = format_hexdump(&doc, 0, 16, &HexdumpOptions::default());
        let expected = format!("00000000  61 62 63{}  |abc             |\n", " ".repeat(39));
        assert_eq!(text, expected);
    }

    #[test]
    fn respects_offset_and_length() {
        let doc = HexDocument::from_bytes((0u8..64).collect());
        let text = format_hexdump(&doc, 16, 16, &HexdumpOptions::default());
        assert!(text.starts_with("00000010  10 11 12"));
    }
}
