use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::piece::{Piece, PieceTable};
use crate::source::{ByteSource, SliceSource};

/// Upper bound on a single [`HexDocument::read_range`] allocation, so a caller
/// cannot accidentally ask for a whole multi-gigabyte file.
pub const MAX_READ: u64 = 64 * 1024 * 1024;

/// A file opened for byte-level viewing and editing.
///
/// The original bytes are never copied: they are read through a [`ByteSource`]
/// (a memory map on native targets). Edits live in a [`PieceTable`] overlay, so
/// resident memory tracks the number of edited bytes rather than the file size.
pub struct HexDocument {
    source: Arc<dyn ByteSource>,
    table: PieceTable,
    undo: Vec<Vec<Piece>>,
    redo: Vec<Vec<Piece>>,
    dirty: bool,
    path: Option<PathBuf>,
    undo_limit: usize,
}

impl HexDocument {
    /// Wraps an arbitrary source.
    pub fn from_source(source: Arc<dyn ByteSource>) -> Self {
        let len = source.len();
        Self {
            source,
            table: PieceTable::new(len),
            undo: Vec::new(),
            redo: Vec::new(),
            dirty: false,
            path: None,
            undo_limit: 1024,
        }
    }

    /// An in-memory document, used for tests and for targets without file access.
    pub fn from_bytes(bytes: Vec<u8>) -> Self {
        Self::from_source(Arc::new(SliceSource::new(bytes)))
    }

    /// Opens a file by memory-mapping it. This is O(1) in file size.
    #[cfg(not(target_family = "wasm"))]
    pub fn open(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        let source = crate::source::MmapSource::open(&path)?;
        let mut doc = Self::from_source(Arc::new(source));
        doc.path = Some(path);
        Ok(doc)
    }

    /// Opens a file, creating it if it does not exist yet.
    #[cfg(not(target_family = "wasm"))]
    pub fn open_or_create(path: impl AsRef<Path>) -> io::Result<Self> {
        let path = path.as_ref();
        if !path.exists() {
            std::fs::File::create(path)?;
        }
        Self::open(path)
    }

    pub fn len(&self) -> u64 {
        self.table.len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn is_dirty(&self) -> bool {
        self.dirty
    }

    pub fn has_edits(&self) -> bool {
        !self.table.is_pristine()
    }

    pub fn set_undo_limit(&mut self, limit: usize) {
        self.undo_limit = limit.max(1);
        while self.undo.len() > self.undo_limit {
            self.undo.remove(0);
        }
    }

    /// Copies up to `buf.len()` bytes starting at `offset`.
    pub fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        self.table.read_at(&*self.source, offset, buf)
    }

    /// Reads a bounded range into a fresh buffer.
    pub fn read_range(&self, offset: u64, len: u64) -> io::Result<Vec<u8>> {
        let len = len.min(MAX_READ).min(self.len().saturating_sub(offset));
        let mut buf = vec![0u8; len as usize];
        let n = self.read_at(offset, &mut buf)?;
        buf.truncate(n);
        Ok(buf)
    }

    pub fn read_byte(&self, offset: u64) -> Option<u8> {
        let mut byte = [0u8; 1];
        match self.read_at(offset, &mut byte) {
            Ok(1) => Some(byte[0]),
            _ => None,
        }
    }

    fn snapshot(&mut self) {
        self.undo.push(self.table.pieces().to_vec());
        if self.undo.len() > self.undo_limit {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    /// Overwrites bytes in place. A range running past the end is clamped, so
    /// this never changes the document length.
    pub fn overwrite(&mut self, offset: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let total = self.len();
        if offset >= total {
            return;
        }
        let n = (bytes.len() as u64).min(total - offset) as usize;
        self.snapshot();
        self.table.replace(offset, n as u64, &bytes[..n]);
        self.dirty = true;
    }

    /// Inserts bytes at `offset`, shifting the rest of the document right.
    pub fn insert(&mut self, offset: u64, bytes: &[u8]) {
        if bytes.is_empty() {
            return;
        }
        let offset = offset.min(self.len());
        self.snapshot();
        self.table.replace(offset, 0, bytes);
        self.dirty = true;
    }

    /// Removes `len` bytes at `offset`.
    pub fn delete(&mut self, offset: u64, len: u64) {
        let total = self.len();
        if offset >= total || len == 0 {
            return;
        }
        let len = len.min(total - offset);
        self.snapshot();
        self.table.replace(offset, len, &[]);
        self.dirty = true;
    }

    /// Replaces `len` bytes at `offset` with `bytes`.
    pub fn replace(&mut self, offset: u64, len: u64, bytes: &[u8]) {
        let total = self.len();
        let offset = offset.min(total);
        let len = len.min(total - offset);
        if len == 0 && bytes.is_empty() {
            return;
        }
        self.snapshot();
        self.table.replace(offset, len, bytes);
        self.dirty = true;
    }

    pub fn can_undo(&self) -> bool {
        !self.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    pub fn undo(&mut self) -> bool {
        let Some(previous) = self.undo.pop() else {
            return false;
        };
        self.redo.push(self.table.pieces().to_vec());
        self.table.set_pieces(previous);
        self.dirty = true;
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo.push(self.table.pieces().to_vec());
        self.table.set_pieces(next);
        self.dirty = true;
        true
    }

    /// Saves to the document's own path.
    #[cfg(not(target_family = "wasm"))]
    pub fn save(&mut self) -> io::Result<()> {
        let path = self
            .path
            .clone()
            .ok_or_else(|| io::Error::other("document has no path"))?;
        self.save_as(path)
    }

    /// Saves to `path`.
    ///
    /// When the document length is unchanged and every edit is a same-length
    /// overwrite, only the changed ranges are written, in place — a one-byte
    /// edit to a 100 GB file touches one sector. Otherwise the content is
    /// streamed to a temporary file in 1 MiB chunks and atomically renamed, so
    /// peak memory stays at one chunk.
    #[cfg(not(target_family = "wasm"))]
    pub fn save_as(&mut self, path: impl AsRef<Path>) -> io::Result<()> {
        let path = path.as_ref();
        let same_file = self.path.as_deref() == Some(path);

        if same_file {
            let patched = {
                match self.in_place_plan() {
                    Some(plan) => {
                        write_in_place(path, &plan)?;
                        true
                    }
                    None => false,
                }
            };
            if patched {
                self.reload(path)?;
                return Ok(());
            }
        }

        self.write_full(path)?;
        self.reload(path)?;
        Ok(())
    }

    /// The ranges that differ from the file on disk, or `None` when the edit
    /// cannot be expressed as same-length in-place writes.
    fn in_place_plan(&self) -> Option<Vec<(u64, &[u8])>> {
        let mut original = 0u64;
        let mut plan = Vec::new();
        for piece in self.table.pieces() {
            match piece {
                Piece::Source { start, len } => {
                    // A source piece must still sit at its original offset for
                    // the virtual and on-disk coordinates to coincide.
                    if *start != original {
                        return None;
                    }
                    original += len;
                }
                Piece::Data { data, start, len } => {
                    plan.push((original, &data[*start..*start + *len]));
                    original += *len as u64;
                }
            }
        }
        if original != self.source.len() {
            return None;
        }
        Some(plan)
    }

    #[cfg(not(target_family = "wasm"))]
    fn write_full(&self, path: &Path) -> io::Result<()> {
        use std::io::{BufWriter, Write};

        let tmp = temp_path(path);
        let file = std::fs::File::create(&tmp)?;
        let mut writer = BufWriter::with_capacity(1 << 20, file);
        let mut buf = vec![0u8; 1 << 20];

        let total = self.len();
        let mut offset = 0u64;
        while offset < total {
            let want = ((total - offset) as usize).min(buf.len());
            let n = self.read_at(offset, &mut buf[..want])?;
            if n == 0 {
                break;
            }
            writer.write_all(&buf[..n])?;
            offset += n as u64;
        }

        writer.flush()?;
        let file = writer.into_inner().map_err(|err| err.into_error())?;
        file.sync_all()?;
        drop(file);

        if let Ok(meta) = std::fs::metadata(path) {
            let _ = std::fs::set_permissions(&tmp, meta.permissions());
        }
        std::fs::rename(&tmp, path)?;
        Ok(())
    }

    #[cfg(not(target_family = "wasm"))]
    fn reload(&mut self, path: &Path) -> io::Result<()> {
        let source = crate::source::MmapSource::open(path)?;
        let len = source.len();
        self.source = Arc::new(source);
        self.table = PieceTable::new(len);
        self.undo.clear();
        self.redo.clear();
        self.dirty = false;
        self.path = Some(path.to_path_buf());
        Ok(())
    }
}

#[cfg(not(target_family = "wasm"))]
fn write_in_place(path: &Path, plan: &[(u64, &[u8])]) -> io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};

    let mut file = std::fs::OpenOptions::new().write(true).open(path)?;
    for (offset, bytes) in plan {
        file.seek(SeekFrom::Start(*offset))?;
        file.write_all(bytes)?;
    }
    file.sync_all()?;
    Ok(())
}

#[cfg(not(target_family = "wasm"))]
fn temp_path(path: &Path) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(".hexed-tmp");
    path.with_file_name(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edits_are_undoable_and_redoable() {
        let mut doc = HexDocument::from_bytes(b"abcdef".to_vec());
        doc.overwrite(1, b"Z");
        assert_eq!(doc.read_range(0, 6).unwrap(), b"aZcdef");
        assert!(doc.is_dirty());

        assert!(doc.undo());
        assert_eq!(doc.read_range(0, 6).unwrap(), b"abcdef");
        assert!(doc.redo());
        assert_eq!(doc.read_range(0, 6).unwrap(), b"aZcdef");
    }

    #[test]
    fn overwrite_past_the_end_is_clamped() {
        let mut doc = HexDocument::from_bytes(b"abc".to_vec());
        doc.overwrite(2, b"XYZ");
        assert_eq!(doc.len(), 3);
        assert_eq!(doc.read_range(0, 3).unwrap(), b"abX");
    }

    #[test]
    fn insert_and_delete_change_length() {
        let mut doc = HexDocument::from_bytes(b"abcdef".to_vec());
        doc.insert(3, b"--");
        assert_eq!(doc.len(), 8);
        assert_eq!(doc.read_range(0, 8).unwrap(), b"abc--def");
        doc.delete(0, 3);
        assert_eq!(doc.read_range(0, 5).unwrap(), b"--def");
    }

    #[test]
    fn read_range_is_bounded() {
        let doc = HexDocument::from_bytes(vec![7u8; 32]);
        assert_eq!(doc.read_range(30, 100).unwrap().len(), 2);
        assert_eq!(doc.read_range(32, 10).unwrap().len(), 0);
    }
}
