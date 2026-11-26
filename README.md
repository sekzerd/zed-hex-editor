# Hex Editor for Zed

Byte-level viewing and editing of **any** file — binaries, images, firmware, and
plain text — from inside Zed. Built so that opening a multi-gigabyte file costs
the same as opening a small one.

```
00000000  7f 45 4c 46 02 01 01 00 00 00 00 00 00 00 00 00  |.ELF............|
00000010  03 00 3e 00 01 00 00 00 50 10 00 00 00 00 00 00  |..>.....P.......|
```

## Why this shape

Zed's extension API has no custom-editor surface: extensions can provide
languages, themes, debuggers, slash commands and MCP servers, but not a new
buffer type. So the extension is a thin bridge, and the byte work lives in a
small native engine that the extension drives:

| Piece                           | What it is                                                              |
| ------------------------------- | ----------------------------------------------------------------------- |
| `src/lib.rs` + `extension.toml` | The Zed extension (Rust → `wasm32-wasip2`).                             |
| `crates/hex-core`               | The engine: memory-mapped reads, piece-table overlay, streaming search. |
| `crates/hex-cli`                | The `hex` binary: interactive TUI, MCP server, scripting commands.      |

Three ways to use it:

1. **`/hex <path> [offset] [length]`** in the assistant panel — a hex dump of a
   file or a byte range, rendered without loading the file.
2. **The `hex-editor` context server** — gives the agent `hex_read`,
   `hex_search`, `hex_write`, `hex_insert`, `hex_delete` and `hex_replace`, so
   it can patch bytes at exact offsets instead of guessing at text.
3. **`hex tui <path>`** in a terminal panel — a full-screen editor with editing,
   search, undo and save.

## Install

```sh
cargo install --path crates/hex-cli     # puts `hex` on your PATH
```

Then install the extension as a dev extension: `zed: install dev extension` and
pick this directory.

> `extension.toml` carries a placeholder `repository` URL. Replace it with your
> own before publishing to the Zed extension registry.

If you would rather not put `hex` on `PATH`, either set `HEX_EDITOR_BIN` to its
full path, or point the context server at it in `settings.json`:

```json
{
  "context_servers": {
    "hex-editor": {
      "command": { "path": "/full/path/to/hex" }
    }
  }
}
```

## The interactive editor

```sh
hex tui firmware.bin
```

| Key                                 | Action                                                |
| ----------------------------------- | ----------------------------------------------------- |
| arrows, `PgUp`/`PgDn`, `Home`/`End` | move                                                  |
| `Ctrl+Home` / `Ctrl+End`            | start / end of file                                   |
| `Tab`                               | switch between the hex and ASCII columns              |
| `0`–`9`, `a`–`f`                    | edit the current nibble (hex column)                  |
| printable keys                      | overwrite the current byte (ASCII column)             |
| `Insert` / `Delete`                 | insert a `00` byte / delete the byte under the cursor |
| `Ctrl+Z` / `Ctrl+Y`                 | undo / redo                                           |
| `Ctrl+G`                            | go to offset (`123`, `0x7b`, `1k`, `4M`, `2G`)        |
| `Ctrl+F`                            | search; prefix with `h:` for hex, e.g. `h:4d 5a`      |
| `Ctrl+N` / `Ctrl+P`                 | next / previous match                                 |
| `Ctrl+S` / `Ctrl+W`                 | save / save as                                        |
| `Ctrl+Q`                            | quit (asks before discarding changes)                 |

## Scripting and the MCP server

```sh
hex dump firmware.bin --offset 0x100 --length 128
hex search disk.img --pattern "h:4d 5a" --limit 5
hex write notes.txt --offset 0 --data "hello" --format text
hex insert blob.bin --offset 0 --data "de ad be ef"
hex delete blob.bin --offset 16 --length 4
hex info huge.iso
hex mcp                      # MCP over stdio, for the agent panel
```

Offsets and lengths accept decimal, `0x` hex, and `k`/`M`/`G` suffixes.

## How it stays fast on huge files

The engine never loads a file into memory.

- **Reads are memory-mapped.** `MmapSource` maps the file read-only, so opening
  is O(1) in size and the OS page cache decides what stays resident. The editor
  asks for one viewport at a time.
- **Edits are an overlay.** A piece table records edits as runs that point
  either back into the original file or into a shared buffer of new bytes.
  Memory tracks the number of _edited_ bytes, never the file size. Undo
  snapshots share those buffers through `Arc`, so history is cheap.
- **Saving is proportional to the change.** When the document length is
  unchanged and every edit is a same-length overwrite, only the changed ranges
  are written, in place. Otherwise the content streams to a temporary file in
  1 MiB chunks and is atomically renamed, so peak memory is one chunk.
- **Search streams.** Boyer–Moore–Horspool over a 256 KiB sliding window with
  needle-length overlap, so matches that straddle a chunk boundary are still
  found and memory stays constant.

Measured on a 2 GiB file (cold cache, Windows):

| Operation                                  | Time              |
| ------------------------------------------ | ----------------- |
| `hex info` (size + 256-byte preview)       | 0.15 s            |
| `hex dump` at offset 2,000,000,000         | 0.09 s            |
| full-file search, no match (2 GiB scanned) | 2.6 s (~830 MB/s) |
| 1-byte patch (in-place save)               | 0.3 s             |

## Layout

```
extension.toml          Zed extension manifest
src/lib.rs              the extension: /hex slash command + MCP server
crates/hex-core/        engine (no UI, no I/O policy)
  source.rs             ByteSource trait, SliceSource, MmapSource
  piece.rs              PieceTable: the edit overlay
  document.rs           HexDocument: open, edit, undo, save
  search.rs             streaming Boyer–Moore–Horspool
  format.rs             hex dump rendering, input parsing
crates/hex-cli/         the `hex` binary
  main.rs               subcommands and argument parsing
  mcp.rs                Model Context Protocol server
  tui.rs                interactive editor
```

## Development

```sh
cargo test -p hex-core                       # engine tests
cargo build --release -p hex-cli             # native binary
cargo build --release --target wasm32-wasip2 # the extension
```

## License

MIT
