//! Hashing helper that lets telemetry refer to content without storing it.

use sha2::{Digest, Sha256};

/// Return the lowercase hex SHA-256 digest of `text`.
///
/// The input is hashed exactly as given: no trimming, normalization, or
/// re-encoding happens first. This is the only way telemetry refers to a
/// prompt, a completion, or tool arguments, so the digest must be stable
/// across runs for the same bytes.
pub fn hash_text(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    hex::encode(digest)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_input_hashes_the_same() {
        let text = "hello, telemetry";
        assert_eq!(hash_text(text), hash_text(text));
    }

    #[test]
    fn different_inputs_hash_differently() {
        assert_ne!(hash_text("a"), hash_text("b"));
        assert_ne!(hash_text(""), hash_text(" "));
    }

    #[test]
    fn digest_is_64_lowercase_hex_chars() {
        for text in ["", "hello", "中文内容", &"x".repeat(1024)] {
            let hash = hash_text(text);
            assert_eq!(hash.len(), 64, "unexpected length for {text:?}");
            assert!(
                hash.chars()
                    .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
                "not lowercase hex for {text:?}: {hash}"
            );
        }
    }

    #[test]
    fn known_sha256_vector() {
        // SHA-256 of the empty string is a well-known constant.
        assert_eq!(
            hash_text(""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }

    #[test]
    fn input_is_not_trimmed() {
        assert_ne!(hash_text(" hello "), hash_text("hello"));
    }
}
