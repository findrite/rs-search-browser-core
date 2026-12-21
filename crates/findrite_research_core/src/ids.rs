//! Content hashes and identifiers.

use sha2::{Digest, Sha256};

/// Lower-case hex SHA-256 of `bytes`.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(char::from(b"0123456789abcdef"[usize::from(byte >> 4)]));
        out.push(char::from(b"0123456789abcdef"[usize::from(byte & 0x0f)]));
    }
    out
}

/// Stable source identifier for a canonical URL: `src_` + 24 hex characters
/// of its SHA-256. Two discoveries of the same page share one source.
pub fn source_id(canonical_url: &str) -> String {
    format!("src_{}", &sha256_hex(canonical_url.as_bytes())[..24])
}

/// Immutable snapshot identifier: `snap_` + the SHA-256 of the stored
/// structure document. Identical captures share one snapshot; any change in
/// the captured content gives a new identifier.
pub fn snapshot_id(structure_sha256: &str) -> String {
    format!(
        "snap_{}",
        &structure_sha256[..32.min(structure_sha256.len())]
    )
}

/// Citation identifier derived from what it points at, so the same anchor is
/// never stored twice.
pub fn citation_id(snapshot_id: &str, node_id: &str, start: usize, end: usize) -> String {
    let key = format!("{snapshot_id}\u{1f}{node_id}\u{1f}{start}\u{1f}{end}");
    format!("cit_{}", &sha256_hex(key.as_bytes())[..20])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_the_reference_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn identifiers_are_stable_and_prefixed() {
        let a = source_id("https://example.org/a");
        assert_eq!(a, source_id("https://example.org/a"));
        assert_ne!(a, source_id("https://example.org/b"));
        assert!(a.starts_with("src_") && a.len() == 28);
        let snap = snapshot_id(&sha256_hex(b"doc"));
        assert!(snap.starts_with("snap_") && snap.len() == 37);
        assert_eq!(citation_id("s", "n", 1, 4), citation_id("s", "n", 1, 4));
        assert_ne!(citation_id("s", "n", 1, 4), citation_id("s", "n", 1, 5));
    }
}
