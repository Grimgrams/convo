use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{SystemTime, UNIX_EPOCH};

fn temp_dir(name: &str) -> PathBuf {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    let dir =
        std::env::temp_dir().join(format!("convo-test-{name}-{}-{nonce}", std::process::id()));
    fs::create_dir_all(&dir).unwrap();
    dir
}

fn convo(dir: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_convo"))
        .args(args)
        .env("CONVO_DIR", dir.join("store"))
        .output()
        .unwrap()
}

fn write_json(dir: &Path, name: &str, value: &Value) -> PathBuf {
    let path = dir.join(name);
    fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    path
}

fn parse_stdout(output: &Output) -> Value {
    serde_json::from_slice(&output.stdout).unwrap_or_else(|err| {
        panic!(
            "invalid JSON output: {err}\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        )
    })
}

fn stderr(output: &Output) -> String {
    String::from_utf8_lossy(&output.stderr).to_string()
}

#[test]
fn save_search_resume_roundtrip() {
    let dir = temp_dir("roundtrip");
    let input = write_json(
        &dir,
        "conv.json",
        &json!({
            "id": "conv_test",
            "metadata": {"timestamp": "2026-12-15T22:00:00Z"},
            "turns": [
                {"role": "user", "content": "We use gzip compression for archives."},
                {"role": "assistant", "content": "Search should scan turn content and return snippets."}
            ],
            "summary": "Designed an agent-first archive with gzip and content search.",
            "keywords": ["gzip", "search"]
        }),
    );

    let out = convo(
        &dir,
        &["save", "--input", input.to_str().unwrap(), "--json"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let receipt = parse_stdout(&out);
    assert_eq!(receipt["status"], "saved");
    assert_eq!(receipt["total_turns"].as_u64(), Some(2));

    // A plain save must not overwrite an existing archive.
    let out = convo(&dir, &["save", "--input", input.to_str().unwrap()]);
    assert!(!out.status.success());
    assert!(stderr(&out).contains("already exists"), "{}", stderr(&out));

    // Search scans turn content and identifies the matching turn.
    let out = convo(&dir, &["search", "snippets", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let results = parse_stdout(&out);
    assert_eq!(results["total"].as_u64(), Some(1));
    assert_eq!(results["results"][0]["id"], "conv_test");
    assert_eq!(
        results["results"][0]["snippets"][0]["turn"].as_u64(),
        Some(2)
    );

    // A metadata-only search must miss a content-only term.
    let out = convo(&dir, &["search", "snippets", "--metadata-only", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let results = parse_stdout(&out);
    assert_eq!(results["total"].as_u64(), Some(0));

    // Resume is bounded and reports what was omitted.
    let out = convo(
        &dir,
        &[
            "resume",
            "conv_test",
            "--last",
            "1",
            "--max-chars",
            "200",
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let resume = parse_stdout(&out);
    assert_eq!(resume["total_turns"].as_u64(), Some(2));
    assert_eq!(resume["shown_turns"].as_u64(), Some(1));
    assert_eq!(resume["omitted_turns"].as_u64(), Some(1));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn append_preserves_timestamp_and_skips_duplicates() {
    let dir = temp_dir("append");
    let first = write_json(
        &dir,
        "first.json",
        &json!({
            "id": "conv_append",
            "metadata": {"timestamp": "2026-12-15T22:00:00Z"},
            "turns": [
                {"role": "user", "content": "first"},
                {"role": "assistant", "content": "second"}
            ],
            "summary": "initial summary",
            "keywords": ["initial"]
        }),
    );
    let out = convo(
        &dir,
        &["save", "--input", first.to_str().unwrap(), "--quiet"],
    );
    assert!(out.status.success(), "{}", stderr(&out));

    let delta = write_json(
        &dir,
        "delta.json",
        &json!({
            "id": "conv_append",
            "metadata": {"timestamp": "2026-12-15T22:30:00Z"},
            "turns": [
                {"role": "assistant", "content": "second"},
                {"role": "user", "content": "third"}
            ],
            "summary": "",
            "keywords": []
        }),
    );
    let out = convo(
        &dir,
        &[
            "save",
            "--append",
            "--input",
            delta.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let receipt = parse_stdout(&out);
    assert_eq!(receipt["status"], "updated");
    assert_eq!(receipt["added_turns"].as_u64(), Some(1));
    assert_eq!(receipt["skipped_duplicates"].as_u64(), Some(1));
    assert_eq!(receipt["total_turns"].as_u64(), Some(3));

    let out = convo(&dir, &["show", "conv_append", "--compact"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let conversation = parse_stdout(&out);
    assert_eq!(
        conversation["metadata"]["timestamp"],
        "2026-12-15T22:00:00Z"
    );
    assert_eq!(
        conversation["metadata"]["updated_at"],
        "2026-12-15T22:30:00Z"
    );
    assert_eq!(conversation["metadata"]["total_turns"].as_u64(), Some(3));
    assert_eq!(conversation["summary"], "initial summary");
    assert_eq!(conversation["keywords"][0], "initial");

    // Re-appending the same delta is idempotent.
    let out = convo(
        &dir,
        &[
            "save",
            "--append",
            "--input",
            delta.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let receipt = parse_stdout(&out);
    assert_eq!(receipt["status"], "unchanged");
    assert_eq!(receipt["added_turns"].as_u64(), Some(0));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn reindex_rebuilds_a_missing_index() {
    let dir = temp_dir("reindex");
    let input = write_json(
        &dir,
        "conv.json",
        &json!({
            "id": "conv_reindex",
            "metadata": {"timestamp": "2026-12-15T22:00:00Z"},
            "turns": [
                {"role": "user", "content": "hello"},
                {"role": "assistant", "content": "hi"}
            ],
            "summary": "reindex test",
            "keywords": ["reindex"]
        }),
    );
    let out = convo(
        &dir,
        &["save", "--input", input.to_str().unwrap(), "--quiet"],
    );
    assert!(out.status.success(), "{}", stderr(&out));

    fs::remove_file(dir.join("store/index.json.gz")).unwrap();
    let out = convo(&dir, &["list", "--json"]);
    let list = parse_stdout(&out);
    assert_eq!(list["total"].as_u64(), Some(0));

    let out = convo(&dir, &["reindex", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let receipt = parse_stdout(&out);
    assert_eq!(receipt["reindexed"].as_u64(), Some(1));

    let out = convo(&dir, &["list", "--json"]);
    let list = parse_stdout(&out);
    assert_eq!(list["total"].as_u64(), Some(1));
    assert_eq!(list["conversations"][0]["id"], "conv_reindex");

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn resume_truncates_the_newest_turn_when_needed() {
    let dir = temp_dir("truncate");
    let long = "memory detail ".repeat(200);
    let input = write_json(
        &dir,
        "long.json",
        &json!({
            "id": "conv_long",
            "metadata": {"timestamp": "2026-12-15T23:00:00Z"},
            "turns": [
                {"role": "user", "content": "keep this"},
                {"role": "assistant", "content": long}
            ],
            "summary": "long memory",
            "keywords": ["long"]
        }),
    );
    let out = convo(
        &dir,
        &["save", "--input", input.to_str().unwrap(), "--quiet"],
    );
    assert!(out.status.success(), "{}", stderr(&out));

    let out = convo(
        &dir,
        &[
            "resume",
            "conv_long",
            "--last",
            "1",
            "--max-chars",
            "220",
            "--json",
        ],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let resume = parse_stdout(&out);
    assert_eq!(resume["truncated"], true);
    assert_eq!(resume["shown_turns"].as_u64(), Some(1));
    let content = resume["turns"][0]["content"].as_str().unwrap();
    assert!(content.contains("[truncated]"), "{content}");
    assert!(
        content.chars().count() <= 220,
        "{}",
        content.chars().count()
    );

    let _ = fs::remove_dir_all(&dir);
}
