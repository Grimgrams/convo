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

/// Any standalone archive file for an id, regardless of compression format.
fn standalone_archive(dir: &Path, id: &str) -> Option<PathBuf> {
    ["json.gz", "json.zst", "json.br"]
        .iter()
        .map(|ext| dir.join(format!("store/conversations/{id}.{ext}")))
        .find(|path| path.exists())
}

#[test]
fn format_flag_migrates_and_roundtrips() {
    let dir = temp_dir("format");
    let input = write_json(
        &dir,
        "conv.json",
        &json!({
            "id": "conv_fmt",
            "metadata": {"timestamp": "2026-12-15T22:00:00Z"},
            "turns": [
                {"role": "user", "content": "Which format should this archive use?"},
                {"role": "assistant", "content": "Whichever wins on size, brotli or zstd."}
            ],
            "summary": "Format switching",
            "keywords": ["format"]
        }),
    );

    let out = convo(
        &dir,
        &["save", "--input", input.to_str().unwrap(), "--format", "gzip", "--quiet"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(dir.join("store/conversations/conv_fmt.json.gz").exists());

    // Replacing with another format must remove the old file.
    let out = convo(
        &dir,
        &["save", "--replace", "--input", input.to_str().unwrap(), "--format", "brotli", "--json"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(!dir.join("store/conversations/conv_fmt.json.gz").exists());
    assert!(dir.join("store/conversations/conv_fmt.json.br").exists());

    // Reads and appends keep working on the brotli archive.
    let out = convo(&dir, &["show", "conv_fmt"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(parse_stdout(&out)["metadata"]["compression_used"], "brotli");

    let delta = write_json(
        &dir,
        "delta.json",
        &json!({
            "id": "conv_fmt",
            "metadata": {"timestamp": "2026-12-15T23:00:00Z"},
            "turns": [{"role": "user", "content": "An appended turn"}],
            "summary": "",
            "keywords": []
        }),
    );
    let out = convo(
        &dir,
        &["save", "--append", "--input", delta.to_str().unwrap(), "--json"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(parse_stdout(&out)["total_turns"].as_u64(), Some(3));
    assert!(dir.join("store/conversations/conv_fmt.json.br").exists());

    // zstd-dict without a dictionary is rejected.
    let out = convo(
        &dir,
        &["save", "--input", input.to_str().unwrap(), "--format", "zstd-dict"],
    );
    assert!(!out.status.success());
    assert!(stderr(&out).contains("requires a trained dictionary"), "{}", stderr(&out));

    let _ = fs::remove_dir_all(&dir);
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

#[test]
fn trains_dictionary_and_roundtrips_zstd_dict_archives() {
    let dir = temp_dir("dictionary");

    // Train needs at least MIN_DICTIONARY_SAMPLES archives.
    for i in 0..8 {
        let input = write_json(
            &dir,
            &format!("conv_{i}.json"),
            &json!({
                "id": format!("conv_dict_{i}"),
                "metadata": {"timestamp": "2026-12-15T22:00:00Z"},
                "turns": [
                    {"role": "user", "content": format!("Question {i} about compression dictionaries for conversation archives")},
                    {"role": "assistant", "content": format!("Answer {i}: a shared dictionary seeds the compression window with common sequences from the corpus")}
                ],
                "summary": format!("Sample conversation {i} about dictionary compression"),
                "keywords": ["compression", "dictionary"]
            }),
        );
        let out = convo(&dir, &["save", "--input", input.to_str().unwrap(), "--quiet"]);
        assert!(out.status.success(), "{}", stderr(&out));
    }

    let out = convo(&dir, &["reindex", "--train-dictionary", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let receipt = parse_stdout(&out);
    assert_eq!(receipt["dictionary_trained"], true);
    assert!(dir.join("store/dictionary").exists());

    // A new save now uses zstd-dict, and must round-trip through show/resume.
    let input = write_json(
        &dir,
        "conv_new.json",
        &json!({
            "id": "conv_dict_new",
            "metadata": {"timestamp": "2026-12-15T23:00:00Z"},
            "turns": [
                {"role": "user", "content": "This archive is compressed with the shared dictionary"},
                {"role": "assistant", "content": "It should decompress transparently on read"}
            ],
            "summary": "Dictionary-compressed archive",
            "keywords": ["dictionary"]
        }),
    );
    let out = convo(&dir, &["save", "--input", input.to_str().unwrap(), "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));

    let out = convo(&dir, &["show", "conv_dict_new"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let shown = parse_stdout(&out);
    assert_eq!(shown["metadata"]["compression_used"], "zstd-dict");

    let out = convo(&dir, &["resume", "conv_dict_new", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let resume = parse_stdout(&out);
    assert_eq!(resume["shown_turns"].as_u64(), Some(2));

    // Appending to a dictionary archive must preserve readability.
    let delta = write_json(
        &dir,
        "delta.json",
        &json!({
            "id": "conv_dict_new",
            "metadata": {"timestamp": "2026-12-15T23:30:00Z"},
            "turns": [{"role": "user", "content": "Appended turn"}],
            "summary": "",
            "keywords": []
        }),
    );
    let out = convo(
        &dir,
        &["save", "--append", "--input", delta.to_str().unwrap(), "--json"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let receipt = parse_stdout(&out);
    assert_eq!(receipt["status"], "updated");
    assert_eq!(receipt["total_turns"].as_u64(), Some(3));

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn search_index_prunes_and_stays_in_sync() {
    let dir = temp_dir("search-index");

    for (id, animal) in [("conv_kangaroo", "kangaroo"), ("conv_pangolin", "pangolin")] {
        let input = write_json(
            &dir,
            &format!("{id}.json"),
            &json!({
                "id": id,
                "metadata": {"timestamp": "2026-12-15T22:00:00Z"},
                "turns": [
                    {"role": "user", "content": format!("Tell me about the {animal}")},
                    {"role": "assistant", "content": format!("The {animal} is a distinctive animal")}
                ],
                "summary": format!("Facts about the {animal}"),
                "keywords": [animal]
            }),
        );
        let out = convo(&dir, &["save", "--input", input.to_str().unwrap(), "--quiet"]);
        assert!(out.status.success(), "{}", stderr(&out));
    }

    let out = convo(&dir, &["reindex", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert!(dir.join("store/search-index.json.zst").exists());

    let hit_ids = |out: &Output| -> Vec<String> {
        let value = parse_stdout(out);
        value["results"]
            .as_array()
            .unwrap()
            .iter()
            .map(|hit| hit["id"].as_str().unwrap().to_string())
            .collect()
    };

    let out = convo(&dir, &["search", "kangaroo", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    assert_eq!(hit_ids(&out), vec!["conv_kangaroo"]);

    // Appending must update the search index, otherwise the new turn is
    // invisible to pruned search.
    let delta = write_json(
        &dir,
        "delta.json",
        &json!({
            "id": "conv_pangolin",
            "metadata": {"timestamp": "2026-12-15T23:00:00Z"},
            "turns": [{"role": "user", "content": "Also compare it with a kangaroo"}],
            "summary": "",
            "keywords": []
        }),
    );
    let out = convo(
        &dir,
        &["save", "--append", "--input", delta.to_str().unwrap(), "--quiet"],
    );
    assert!(out.status.success(), "{}", stderr(&out));

    let out = convo(&dir, &["search", "kangaroo", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let mut ids = hit_ids(&out);
    ids.sort();
    assert_eq!(ids, vec!["conv_kangaroo", "conv_pangolin"]);

    // Without the search index, search falls back to a full scan and still
    // returns the same results.
    fs::remove_file(dir.join("store/search-index.json.zst")).unwrap();
    let out = convo(&dir, &["search", "kangaroo", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let mut ids = hit_ids(&out);
    ids.sort();
    assert_eq!(ids, vec!["conv_kangaroo", "conv_pangolin"]);

    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn rollup_packs_archives_and_keeps_them_readable() {
    let dir = temp_dir("rollup");

    for (id, animal) in [
        ("conv_roll_a", "axolotl"),
        ("conv_roll_b", "bilby"),
        ("conv_roll_c", "capybara"),
    ] {
        let input = write_json(
            &dir,
            &format!("{id}.json"),
            &json!({
                "id": id,
                "metadata": {"timestamp": "2026-12-15T22:00:00Z"},
                "turns": [
                    {"role": "user", "content": format!("Tell me about the {animal}")},
                    {"role": "assistant", "content": format!("The {animal} is a distinctive animal")}
                ],
                "summary": format!("Facts about the {animal}"),
                "keywords": [animal]
            }),
        );
        let out = convo(&dir, &["save", "--input", input.to_str().unwrap(), "--quiet"]);
        assert!(out.status.success(), "{}", stderr(&out));
    }
    let out = convo(&dir, &["reindex", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));

    // Dry run must not change anything.
    let out = convo(&dir, &["rollup", "--all", "--dry-run", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let receipt = parse_stdout(&out);
    assert_eq!(receipt["would_roll_up"].as_u64(), Some(3));
    assert!(standalone_archive(&dir, "conv_roll_a").is_some());

    // Roll up in blocks of two: three conversations -> two segments.
    let out = convo(&dir, &["rollup", "--all", "--block-size", "2", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let receipt = parse_stdout(&out);
    assert_eq!(receipt["rolled_up"].as_u64(), Some(3));
    assert_eq!(receipt["segments"].as_array().unwrap().len(), 2);
    assert!(standalone_archive(&dir, "conv_roll_a").is_none());

    // Everything is still listable, showable and searchable.
    let out = convo(&dir, &["list", "--limit", "0", "--json"]);
    assert_eq!(parse_stdout(&out)["total"].as_u64(), Some(3));

    for (id, animal) in [
        ("conv_roll_a", "axolotl"),
        ("conv_roll_b", "bilby"),
        ("conv_roll_c", "capybara"),
    ] {
        let out = convo(&dir, &["show", id]);
        assert!(out.status.success(), "{}", stderr(&out));
        assert_eq!(parse_stdout(&out)["id"], id);

        let out = convo(&dir, &["search", animal, "--json"]);
        assert!(out.status.success(), "{}", stderr(&out));
        let value = parse_stdout(&out);
        assert_eq!(value["total"].as_u64(), Some(1), "{animal}");
        assert_eq!(value["results"][0]["id"], id);
    }

    // Appending to a rolled-up conversation materializes it back.
    let delta = write_json(
        &dir,
        "delta.json",
        &json!({
            "id": "conv_roll_a",
            "metadata": {"timestamp": "2026-12-16T00:00:00Z"},
            "turns": [{"role": "user", "content": "One more axolotl fact"}],
            "summary": "",
            "keywords": []
        }),
    );
    let out = convo(
        &dir,
        &["save", "--append", "--input", delta.to_str().unwrap(), "--json"],
    );
    assert!(out.status.success(), "{}", stderr(&out));
    let receipt = parse_stdout(&out);
    assert_eq!(receipt["status"], "updated");
    assert_eq!(receipt["total_turns"].as_u64(), Some(3));
    assert!(standalone_archive(&dir, "conv_roll_a").is_some());

    // Reindexing must not resurrect the stale segment copy as a duplicate.
    let out = convo(&dir, &["reindex", "--json"]);
    assert!(out.status.success(), "{}", stderr(&out));
    let out = convo(&dir, &["list", "--limit", "0", "--json"]);
    assert_eq!(parse_stdout(&out)["total"].as_u64(), Some(3));

    let _ = fs::remove_dir_all(&dir);
}
