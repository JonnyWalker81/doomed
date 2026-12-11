use romacs_vm::agent_log::transcripts::{TranscriptHarness, TranscriptPlace, describe_file, scan_transcripts};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use tempfile::TempDir;

fn place(dir: &Path, harness: TranscriptHarness) -> TranscriptPlace {
    TranscriptPlace {
        dir: dir.to_path_buf(),
        harness,
        provider: harness.as_str().to_owned(),
        config_dir: Some(dir.to_string_lossy().into_owned()),
    }
}

#[test]
fn scans_claude_codex_cache_late_head_and_unreadable() {
    let tmp = TempDir::new().unwrap();
    let cproj = tmp.path().join("claude/projects/-p");
    fs::create_dir_all(&cproj).unwrap();
    let cid = "c1c1c1c1-2222-4333-8444-555566667777";
    let cpath = cproj.join(format!("{cid}.jsonl"));
    fs::write(
        &cpath,
        concat!(
            "{\"type\":\"user\",\"isMeta\":true,\"cwd\":\"/p/one\",\"message\":{\"content\":\"<sys>\"}}\n",
            "{\"type\":\"user\",\"cwd\":\"/p/one\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"[Attached image saved at: /x.png]\"},{\"type\":\"text\",\"text\":\"real claude\"}]}}\n",
        ),
    )
    .unwrap();
    let xday = tmp.path().join("codex/sessions/2026/11/02");
    fs::create_dir_all(&xday).unwrap();
    let xid = "01234567-89ab-4cde-8012-3456789abcde";
    let xpath = xday.join(format!("rollout-2026-11-02-{xid}.jsonl"));
    fs::write(
        &xpath,
        format!(
            "{{\"type\":\"session_meta\",\"payload\":{{\"cwd\":\"/p/two\"}}}}\n\
             {{\"type\":\"response_item\",\"payload\":{{\"content\":\"{}\"}}}}\n\
             {{\"type\":\"event_msg\",\"payload\":{{\"type\":\"item_completed\",\"item\":{{\"type\":\"UserMessage\",\"content\":[{{\"type\":\"text\",\"text\":\"late codex\"}}]}}}}}}\n",
            "a".repeat(150_000)
        ),
    )
    .unwrap();

    let places = vec![
        place(&tmp.path().join("claude"), TranscriptHarness::Claude),
        place(&tmp.path().join("codex"), TranscriptHarness::Codex),
    ];
    let res = scan_transcripts(&places, 50, &HashMap::new());
    assert_eq!(res.len(), 2);
    assert_eq!(res[0].prompt.as_deref(), Some("real claude"));
    assert_eq!(res[1].id.as_deref(), Some(xid));
    assert_eq!(res[1].prompt.as_deref(), Some("late codex"));
    let cache: HashMap<_, _> = res.iter().map(|r| (r.path.clone(), (r.size, r.mtime))).collect();
    assert!(scan_transcripts(&places, 50, &cache).iter().all(|r| r.cached));
    assert!(describe_file(&tmp.path().join("missing.jsonl"), 10, TranscriptHarness::Claude).unreadable);
}
