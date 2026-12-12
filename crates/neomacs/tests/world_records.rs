//! A world's records asked again at launch (`romacs_vm::host::replay`,
//! `same_fact`): what makes an image stale.

use romacs_vm::host::{replay, same_fact};
use serde_json::json;

/// A listing whose reader kept only the names a regexp matches
/// (`directory-files' with MATCH) holds while those names do: an entry
/// that does not match may come and go (a new file in a cache directory,
/// a new path in /nix/store); one that matches, made or removed, makes
/// the image stale. A pattern that asks a syntax table keys every name.
#[test]
fn a_matched_listing_keys_only_the_matching_names() {
    let dir = std::env::temp_dir().join(format!("neomacs-matched-listing-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("a.el"), "").unwrap();
    std::fs::write(dir.join("c.el"), "").unwrap();
    let recorded = |pattern: &str| json!({"kind": "dir-list", "path": dir.to_str().unwrap(), "open": "ok",
                                         "names": ["c.el", "a.el"], "terminal": "end", "match": pattern, "sorted": true});
    let holds = |pattern: &str| {
        let record = recorded(pattern);
        replay(&record).is_some_and(|now| same_fact(&record, &now))
    };
    assert!(holds("\\.el\\'"));
    std::fs::write(dir.join("notes.txt"), "").unwrap();
    assert!(holds("\\.el\\'"), "a name the pattern does not match");
    assert!(!holds("\\w+\\.el"), "a syntactic pattern keys every name");
    std::fs::write(dir.join("b.el"), "").unwrap();
    assert!(!holds("\\.el\\'"), "a matching name made");
    std::fs::remove_file(dir.join("b.el")).unwrap();
    std::fs::remove_file(dir.join("a.el")).unwrap();
    assert!(!holds("\\.el\\'"), "a matching name removed");
    let _ = std::fs::remove_dir_all(&dir);
}
