use crate::document::HexDocument;

/// Bytes read per search step. The overlap of `needle.len() - 1` bytes keeps
/// matches that straddle a chunk boundary from being missed, so memory stays
/// constant no matter how large the file is.
const CHUNK: usize = 1 << 18;

/// Finds up to `limit` occurrences of `needle` at or after `from`.
///
/// Uses Boyer–Moore–Horspool over a sliding window, so the cost is roughly
/// linear in the file size and independent of it in memory.
pub fn find_all(doc: &HexDocument, needle: &[u8], from: u64, limit: usize) -> Vec<u64> {
    let mut hits = Vec::new();
    if needle.is_empty() || limit == 0 {
        return hits;
    }

    let total = doc.len();
    if from >= total {
        return hits;
    }

    let needle_len = needle.len();
    let skip = build_skip_table(needle);
    let overlap = needle_len - 1;
    let mut buf = vec![0u8; CHUNK + overlap];
    let mut base = from;
    let mut filled = 0usize;

    loop {
        while filled < buf.len() {
            let absolute = base + filled as u64;
            if absolute >= total {
                break;
            }
            let want = ((total - absolute) as usize).min(buf.len() - filled);
            match doc.read_at(absolute, &mut buf[filled..filled + want]) {
                Ok(0) => break,
                Ok(n) => filled += n,
                Err(_) => return hits,
            }
        }

        let mut cursor = 0usize;
        while cursor + needle_len <= filled {
            match find_in(&buf[cursor..filled], needle, &skip) {
                Some(found) => {
                    hits.push(base + (cursor + found) as u64);
                    if hits.len() >= limit {
                        return hits;
                    }
                    cursor += found + needle_len;
                }
                None => break,
            }
        }

        if base + filled as u64 >= total {
            break;
        }

        let advance = filled.saturating_sub(overlap);
        if advance == 0 {
            break;
        }
        buf.copy_within(advance..filled, 0);
        filled -= advance;
        base += advance as u64;
    }

    hits
}

fn build_skip_table(needle: &[u8]) -> [usize; 256] {
    let len = needle.len();
    let mut skip = [len; 256];
    for (index, byte) in needle[..len - 1].iter().enumerate() {
        skip[*byte as usize] = len - 1 - index;
    }
    skip
}

fn find_in(haystack: &[u8], needle: &[u8], skip: &[usize; 256]) -> Option<usize> {
    let len = needle.len();
    if len == 0 || haystack.len() < len {
        return None;
    }
    let mut index = 0usize;
    while index + len <= haystack.len() {
        if &haystack[index..index + len] == needle {
            return Some(index);
        }
        index += skip[haystack[index + len - 1] as usize];
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_every_occurrence() {
        let doc = HexDocument::from_bytes(b"abcabcabc".to_vec());
        assert_eq!(find_all(&doc, b"abc", 0, 10), vec![0, 3, 6]);
        assert_eq!(find_all(&doc, b"abc", 1, 10), vec![3, 6]);
        assert_eq!(find_all(&doc, b"abc", 0, 2), vec![0, 3]);
    }

    #[test]
    fn finds_matches_across_chunk_boundaries() {
        // Place a needle so it straddles the first chunk boundary.
        let mut bytes = vec![0u8; CHUNK + 8];
        let at = CHUNK - 2;
        bytes[at..at + 4].copy_from_slice(b"WXYZ");
        let doc = HexDocument::from_bytes(bytes);
        assert_eq!(find_all(&doc, b"WXYZ", 0, 10), vec![at as u64]);
    }

    #[test]
    fn empty_needle_matches_nothing() {
        let doc = HexDocument::from_bytes(b"abc".to_vec());
        assert!(find_all(&doc, b"", 0, 10).is_empty());
    }

    #[test]
    fn searches_through_edits() {
        let mut doc = HexDocument::from_bytes(b"hello world".to_vec());
        doc.overwrite(6, b"there");
        assert_eq!(find_all(&doc, b"there", 0, 10), vec![6]);
        assert!(find_all(&doc, b"world", 0, 10).is_empty());
    }
}
