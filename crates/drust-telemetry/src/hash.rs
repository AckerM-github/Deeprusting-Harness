//! 哈希工具：让遥测能引用内容而不落内容本身。

use sha2::{Digest, Sha256};

/// 返回 `text` 的小写十六进制 SHA-256 摘要。
///
/// 输入按原样哈希：不做 trim、不做 Unicode 规范化、不重新编码。这是遥测引用
/// prompt、补全或工具参数的唯一方式，所以同一段字节在不同运行中必须得到相同摘要。
pub fn hash_text(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    hex::encode(digest)
}

#[cfg(test)]
mod tests {
    //! SHA-256 摘要的单元测试：稳定性、64 位小写十六进制格式与输入保真。
    use super::*;

    // 摘要必须对同一段字节稳定，且不对输入做任何预处理。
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
        // 空字符串的 SHA-256 是众所周知的固定值。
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
