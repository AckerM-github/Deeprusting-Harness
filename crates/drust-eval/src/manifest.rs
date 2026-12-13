//! 给夹具集合打指纹，让套件能证明录制在各次运行之间没有被悄悄改过。
//!
//! 指纹覆盖文件名与字节内容，空集合也有稳定哈希。

use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

/// 对每个夹具文件求 sha256，以小写十六进制返回。
///
/// 每个条目贡献文件名与精确字节，两者都带长度前缀，条目在哈希前排序：paths 的顺序
/// 无关，但改名、增删、编辑夹具都会改变结果。文件名按有损 UTF-8 参与哈希，对 harness
/// 使用的 ASCII 夹具名是稳定的。
///
/// # Panics
///
/// 夹具读不出来时 panic：指向缺失文件的套件是配置错误，静默绕过只会掩盖本函数存在
/// 的意义——捕获漂移。
///
/// 空切片哈希空集，返回固定的 64 字符值，使“没有夹具”成为稳定的检查点而非意外。
pub fn manifest_hash(paths: &[&Path]) -> String {
    let mut entries: Vec<(String, Vec<u8>)> = paths
        .iter()
        .map(|path| {
            let contents = fs::read(path).unwrap_or_else(|error| {
                panic!("failed to read fixture {}: {error}", path.display())
            });
            (file_name(path), contents)
        })
        .collect();
    entries.sort();

    let mut hasher = Sha256::new();
    hasher.update((entries.len() as u64).to_le_bytes());
    for (name, contents) in &entries {
        let name = name.as_bytes();
        hasher.update((name.len() as u64).to_le_bytes());
        hasher.update(name);
        hasher.update((contents.len() as u64).to_le_bytes());
        hasher.update(contents);
    }
    hex::encode(hasher.finalize())
}

// 取文件名；没有文件名时退回整条路径。
fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_string_lossy().into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    use crate::temp::TempDir;

    fn write(path: &Path, contents: &str) {
        fs::write(path, contents).expect("write fixture");
    }

    // 同一集合哈希稳定，与传入顺序无关；增删文件会改变结果。
    #[test]
    fn hash_is_stable_and_ignores_argument_order() {
        let temp = TempDir::create("manifest-stable").expect("temp dir");
        let first = temp.path().join("first.jsonl");
        let second = temp.path().join("second.jsonl");
        write(&first, "{\"text\":\"one\"}\n");
        write(&second, "{\"text\":\"two\"}\n");

        let forward = manifest_hash(&[&first, &second]);
        assert_eq!(forward, manifest_hash(&[&first, &second]));
        assert_eq!(forward, manifest_hash(&[&second, &first]));
        assert_eq!(forward.len(), 64);
        assert!(forward
            .chars()
            .all(|character| character.is_ascii_hexdigit()));
        assert_ne!(forward, manifest_hash(&[&first]));
        assert_ne!(manifest_hash(&[]), forward);
    }

    // 任何字节改动都会被检测到，哪怕长度不变。
    #[test]
    fn editing_a_fixture_changes_the_hash() {
        let temp = TempDir::create("manifest-edit").expect("temp dir");
        let fixture = temp.path().join("case.jsonl");
        write(&fixture, "{\"text\":\"hello\"}\n");
        let before = manifest_hash(&[&fixture]);

        write(&fixture, "{\"text\":\"hello!\"}\n");
        let after = manifest_hash(&[&fixture]);
        assert_ne!(before, after);

        // 字节长度相同、内容不同，也必须被检测出来。
        write(&fixture, "{\"text\":\"hullo\"}\n");
        let same_length = manifest_hash(&[&fixture]);
        assert_ne!(before, same_length);
        assert_ne!(after, same_length);
        assert_eq!(
            "{\"text\":\"hello\"}\n".len(),
            "{\"text\":\"hullo\"}\n".len()
        );
    }

    // 改名也会改变哈希：文件名参与指纹。
    #[test]
    fn renaming_a_fixture_changes_the_hash() {
        let temp = TempDir::create("manifest-rename").expect("temp dir");
        let original = temp.path().join("original.jsonl");
        let renamed = temp.path().join("renamed.jsonl");
        write(&original, "same bytes\n");
        let before = manifest_hash(&[&original]);
        fs::rename(&original, &renamed).expect("rename fixture");
        let after = manifest_hash(&[&renamed]);
        assert_ne!(before, after);
    }
}
