use std::io;
use std::sync::Arc;

/// A random-access, read-only view of the bytes behind a document.
///
/// Implementations must be cheap to open and must not load the whole file:
/// the editor reads a viewport at a time, so a source that faults pages in
/// lazily (a memory map) keeps resident memory flat regardless of file size.
pub trait ByteSource: Send + Sync + 'static {
    /// Total number of bytes.
    fn len(&self) -> u64;

    /// Copies up to `buf.len()` bytes starting at `offset` into `buf`,
    /// returning how many were copied. Returns `Ok(0)` at or past the end.
    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize>;

    fn is_empty(&self) -> bool {
        self.len() == 0
    }
}

/// An in-memory source, used for tests and on targets without memory mapping.
#[derive(Clone)]
pub struct SliceSource(Arc<[u8]>);

impl SliceSource {
    pub fn new(bytes: impl Into<Arc<[u8]>>) -> Self {
        Self(bytes.into())
    }
}

impl ByteSource for SliceSource {
    fn len(&self) -> u64 {
        self.0.len() as u64
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let len = self.0.len() as u64;
        if offset >= len || buf.is_empty() {
            return Ok(0);
        }
        let start = offset as usize;
        let n = buf.len().min(self.0.len() - start);
        buf[..n].copy_from_slice(&self.0[start..start + n]);
        Ok(n)
    }
}

/// A read-only memory map of a file.
///
/// Opening is O(1) in file size: the mapping only reserves address space, and
/// pages are faulted in by the OS as the editor touches them.
#[cfg(not(target_family = "wasm"))]
pub struct MmapSource {
    mmap: Option<memmap2::Mmap>,
    len: u64,
}

#[cfg(not(target_family = "wasm"))]
impl MmapSource {
    pub fn open(path: impl AsRef<std::path::Path>) -> io::Result<Self> {
        let file = std::fs::File::open(path)?;
        let len = file.metadata()?.len();
        if len == 0 {
            // Mapping a zero-length file is not portable; there is nothing to read.
            return Ok(Self { mmap: None, len: 0 });
        }
        // SAFETY: the mapping is read-only. As with any mmap-based tool, the
        // caller must not rely on the file staying unmodified underneath us;
        // `HexDocument` re-maps after every save.
        let mmap = unsafe { memmap2::Mmap::map(&file)? };
        Ok(Self {
            mmap: Some(mmap),
            len,
        })
    }
}

#[cfg(not(target_family = "wasm"))]
impl ByteSource for MmapSource {
    fn len(&self) -> u64 {
        self.len
    }

    fn read_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<usize> {
        let Some(mmap) = &self.mmap else {
            return Ok(0);
        };
        if offset >= self.len || buf.is_empty() {
            return Ok(0);
        }
        let start = offset as usize;
        let n = buf.len().min(mmap.len() - start);
        buf[..n].copy_from_slice(&mmap[start..start + n]);
        Ok(n)
    }
}
