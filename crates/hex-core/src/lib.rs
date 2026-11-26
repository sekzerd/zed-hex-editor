//! Core engine for the Zed hex editor.
//!
//! The design goal is constant-memory operation on files of any size:
//!
//! * bytes are read through a [`ByteSource`] (a memory map on native targets),
//!   so opening a multi-gigabyte file costs nothing and the OS page cache
//!   decides what stays resident;
//! * edits are recorded in a [`PieceTable`] overlay, so memory is proportional
//!   to the number of edited bytes, never to the file size;
//! * saving streams the overlay back out in fixed-size chunks, and rewrites
//!   only the changed ranges in place when the file length is unchanged.

pub mod document;
pub mod format;
pub mod piece;
pub mod search;
pub mod source;

pub use document::HexDocument;
pub use format::{format_hexdump, parse_input, HexdumpOptions, InputFormat};
pub use piece::{Piece, PieceTable};
pub use search::find_all;
pub use source::{ByteSource, SliceSource};

#[cfg(not(target_family = "wasm"))]
pub use source::MmapSource;
