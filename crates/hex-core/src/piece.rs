use std::io;
use std::sync::Arc;

use crate::source::ByteSource;

/// One run of bytes in a [`PieceTable`].
///
/// A piece either points back into the original file (`Source`) or into a
/// shared buffer of edited bytes (`Data`). `Data` payloads are reference
/// counted, so undo snapshots share them instead of copying.
#[derive(Clone, Debug)]
pub enum Piece {
    Source {
        start: u64,
        len: u64,
    },
    Data {
        data: Arc<[u8]>,
        start: usize,
        len: usize,
    },
}

impl Piece {
    pub fn len(&self) -> u64 {
        match self {
            Piece::Source { len, .. } => *len,
            Piece::Data { len, .. } => *len as u64,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// An ordered list of [`Piece`]s covering the document, with a prefix-sum
/// index so a read is a binary search plus a copy.
///
/// Memory is O(number of pieces), i.e. O(number of edits), independent of the
/// size of the underlying file.
#[derive(Clone, Debug)]
pub struct PieceTable {
    pieces: Vec<Piece>,
    /// `cum[i]` is the virtual offset at which `pieces[i]` starts;
    /// `cum.len() == pieces.len() + 1` and `cum[last]` is the document length.
    cum: Vec<u64>,
}

impl PieceTable {
    /// A table covering `total` untouched bytes of the source.
    pub fn new(total: u64) -> Self {
        let pieces = if total == 0 {
            Vec::new()
        } else {
            vec![Piece::Source {
                start: 0,
                len: total,
            }]
        };
        let mut table = Self {
            pieces,
            cum: Vec::new(),
        };
        table.rebuild();
        table
    }

    pub fn len(&self) -> u64 {
        *self.cum.last().unwrap_or(&0)
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    pub fn pieces(&self) -> &[Piece] {
        &self.pieces
    }

    pub fn set_pieces(&mut self, pieces: Vec<Piece>) {
        self.pieces = pieces;
        self.rebuild();
    }

    /// True when the table is exactly the untouched source.
    pub fn is_pristine(&self) -> bool {
        matches!(
            self.pieces.as_slice(),
            [] | [Piece::Source { start: 0, .. }]
        )
    }

    fn rebuild(&mut self) {
        self.cum.clear();
        self.cum.reserve(self.pieces.len() + 1);
        let mut acc = 0u64;
        self.cum.push(0);
        for piece in &self.pieces {
            acc += piece.len();
            self.cum.push(acc);
        }
    }

    /// Copies up to `buf.len()` virtual bytes starting at `offset`.
    pub fn read_at(
        &self,
        source: &dyn ByteSource,
        offset: u64,
        buf: &mut [u8],
    ) -> io::Result<usize> {
        let total = self.len();
        if offset >= total || buf.is_empty() {
            return Ok(0);
        }

        let mut index = self.cum.partition_point(|&start| start <= offset) - 1;
        let mut pos = offset;
        let mut written = 0usize;

        while written < buf.len() && index < self.pieces.len() {
            let within = pos - self.cum[index];
            let piece = &self.pieces[index];
            let available = (piece.len() - within) as usize;
            let n = (buf.len() - written).min(available);
            if n == 0 {
                index += 1;
                continue;
            }

            match piece {
                Piece::Source { start, .. } => {
                    let got = source.read_at(start + within, &mut buf[written..written + n])?;
                    written += got;
                    pos += got as u64;
                    if got < n {
                        break;
                    }
                }
                Piece::Data { data, start, .. } => {
                    let from = *start + within as usize;
                    buf[written..written + n].copy_from_slice(&data[from..from + n]);
                    written += n;
                    pos += n as u64;
                }
            }

            if pos >= self.cum[index + 1] {
                index += 1;
            }
        }

        Ok(written)
    }

    /// Replaces `remove` virtual bytes at `offset` with `insert`.
    ///
    /// This is the single primitive behind overwrite (`remove == insert.len()`),
    /// insert (`remove == 0`) and delete (`insert.is_empty()`).
    pub fn replace(&mut self, offset: u64, remove: u64, insert: &[u8]) {
        let total = self.len();
        let offset = offset.min(total);
        let remove = remove.min(total - offset);
        let end = offset + remove;

        let first = self.split_at(offset);
        let last = self.split_at(end);

        if last > first {
            self.pieces.drain(first..last);
        }
        if !insert.is_empty() {
            self.pieces.insert(
                first,
                Piece::Data {
                    data: Arc::from(insert),
                    start: 0,
                    len: insert.len(),
                },
            );
        }
        self.rebuild();
    }

    /// Splits the table so that a piece boundary falls exactly at `pos`,
    /// returning the index of the piece that starts there.
    fn split_at(&mut self, pos: u64) -> usize {
        let index = self.cum.partition_point(|&start| start < pos);
        if index < self.cum.len() && self.cum[index] == pos {
            return index;
        }

        let target = index - 1;
        let within = pos - self.cum[target];
        let (left, right) = split_piece(&self.pieces[target], within);
        self.pieces[target] = left;
        self.pieces.insert(target + 1, right);
        self.rebuild();
        target + 1
    }

    /// Merges adjacent pieces that are contiguous, shrinking the table after a
    /// burst of small edits. Cheap to call before a save.
    pub fn coalesce(&mut self) {
        let mut merged: Vec<Piece> = Vec::with_capacity(self.pieces.len());
        for piece in self.pieces.drain(..) {
            if let Some(last) = merged.last_mut() {
                match (last, &piece) {
                    (
                        Piece::Source { start, len },
                        Piece::Source {
                            start: next_start,
                            len: next_len,
                        },
                    ) if *start + *len == *next_start => {
                        *len += *next_len;
                        continue;
                    }
                    (
                        Piece::Data { data, start, len },
                        Piece::Data {
                            data: next_data,
                            start: next_start,
                            len: next_len,
                        },
                    ) if Arc::ptr_eq(data, next_data) && *start + *len == *next_start => {
                        *len += *next_len;
                        continue;
                    }
                    _ => {}
                }
            }
            merged.push(piece);
        }
        self.pieces = merged;
        self.rebuild();
    }
}

fn split_piece(piece: &Piece, within: u64) -> (Piece, Piece) {
    match piece {
        Piece::Source { start, len } => (
            Piece::Source {
                start: *start,
                len: within,
            },
            Piece::Source {
                start: start + within,
                len: len - within,
            },
        ),
        Piece::Data { data, start, len } => (
            Piece::Data {
                data: data.clone(),
                start: *start,
                len: within as usize,
            },
            Piece::Data {
                data: data.clone(),
                start: start + within as usize,
                len: len - within as usize,
            },
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::source::SliceSource;

    fn source(bytes: &[u8]) -> SliceSource {
        SliceSource::new(bytes.to_vec())
    }

    fn read_all(table: &PieceTable, source: &SliceSource) -> Vec<u8> {
        let mut out = vec![0u8; table.len() as usize];
        let n = table.read_at(source, 0, &mut out).unwrap();
        out.truncate(n);
        out
    }

    #[test]
    fn pristine_reads_the_source() {
        let src = source(b"hello world");
        let table = PieceTable::new(src.len());
        assert_eq!(read_all(&table, &src), b"hello world");
        assert!(table.is_pristine());
    }

    #[test]
    fn overwrite_keeps_length() {
        let src = source(b"hello world");
        let mut table = PieceTable::new(src.len());
        table.replace(6, 5, b"there");
        assert_eq!(read_all(&table, &src), b"hello there");
        assert_eq!(table.len(), 11);
    }

    #[test]
    fn insert_and_delete_shift_content() {
        let src = source(b"abcdef");
        let mut table = PieceTable::new(src.len());
        table.replace(3, 0, b"XYZ");
        assert_eq!(read_all(&table, &src), b"abcXYZdef");
        table.replace(0, 2, b"");
        assert_eq!(read_all(&table, &src), b"cXYZdef");
        table.replace(7, 0, b"!");
        assert_eq!(read_all(&table, &src), b"cXYZdef!");
    }

    #[test]
    fn edits_compose_across_pieces() {
        let src = source(b"0123456789");
        let mut table = PieceTable::new(src.len());
        table.replace(2, 1, b"AB");
        table.replace(0, 0, b">>");
        table.replace(6, 3, b"");
        assert_eq!(read_all(&table, &src), b">>01AB6789");
    }

    #[test]
    fn replace_spanning_several_pieces() {
        let src = source(b"0123456789");
        let mut table = PieceTable::new(src.len());
        table.replace(1, 1, b"a");
        table.replace(5, 1, b"b");
        table.replace(8, 1, b"c");
        assert_eq!(read_all(&table, &src), b"0a234b67c9");
        // Replace across all three edited regions at once.
        table.replace(0, 10, b"fresh");
        assert_eq!(read_all(&table, &src), b"fresh");
    }

    #[test]
    fn coalesce_merges_split_source_pieces() {
        let src = source(b"abcdef");
        let mut table = PieceTable::new(src.len());
        // A no-op replace still splits the source piece at the edit point.
        table.replace(2, 0, b"");
        assert_eq!(table.pieces().len(), 2);
        table.coalesce();
        assert!(table.is_pristine(), "pieces: {:?}", table.pieces());
        assert_eq!(read_all(&table, &src), b"abcdef");
    }

    #[test]
    fn reads_past_the_end_are_clamped() {
        let src = source(b"abc");
        let table = PieceTable::new(src.len());
        let mut buf = [0u8; 8];
        assert_eq!(table.read_at(&src, 1, &mut buf).unwrap(), 2);
        assert_eq!(&buf[..2], b"bc");
        assert_eq!(table.read_at(&src, 3, &mut buf).unwrap(), 0);
    }
}
