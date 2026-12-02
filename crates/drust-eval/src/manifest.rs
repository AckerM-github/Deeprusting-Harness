//! Fingerprint a fixture set so a suite can prove the recordings were not
//! silently edited between runs.

use std::fs;
use std::path::Path;

use sha2::{Digest, Sha256};

/// sha256 over every fixture file, as lowercase hex.
///
/// Each entry contributes its file name and its exact bytes, both
/// length-prefixed, and the entries are sorted before hashing: the order of
/// the paths argument does not matter, but renaming, adding, removing, or
/// editing a fixture does. Names are hashed in lossy UTF-8 form, which is
/// stable for the ASCII fixture names the harness uses.
///
/// Panics when a fixture cannot be read: a suite pointing at a missing file is
/// misconfigured, and silently hashing around it would hide exactly the drift
/// this function exists to catch.
///
/// The empty slice hashes the empty set and returns a fixed 64-character value,
/// which makes "no fixtures" a stable checkpoint rather than an accident.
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

    #[test]
    fn editing_a_fixture_changes_the_hash() {
        let temp = TempDir::create("manifest-edit").expect("temp dir");
        let fixture = temp.path().join("case.jsonl");
        write(&fixture, "{\"text\":\"hello\"}\n");
        let before = manifest_hash(&[&fixture]);

        write(&fixture, "{\"text\":\"hello!\"}\n");
        let after = manifest_hash(&[&fixture]);
        assert_ne!(before, after);

        // Same byte length, different content, must still be detected.
        write(&fixture, "{\"text\":\"hullo\"}\n");
        let same_length = manifest_hash(&[&fixture]);
        assert_ne!(before, same_length);
        assert_ne!(after, same_length);
        assert_eq!(
            "{\"text\":\"hello\"}\n".len(),
            "{\"text\":\"hullo\"}\n".len()
        );
    }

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
