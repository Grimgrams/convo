use crate::model::{Conversation, IndexEntry, Turn};
use crate::storage;
use serde::Serialize;
use serde_json::{json, Value};
use std::fs;
use std::io::{self, Read};

const SNIPPET_CHARS: usize = 240;
const DEFAULT_LIST_LIMIT: usize = 20;
const DEFAULT_SEARCH_LIMIT: usize = 10;
const DEFAULT_SEARCH_SNIPPETS: usize = 2;
const DEFAULT_RESUME_TURNS: usize = 20;
const DEFAULT_RESUME_MAX_CHARS: usize = 16_000;
const MIN_RESUME_MAX_CHARS: usize = 200;
const TRUNCATION_SUFFIX: &str = " … [truncated]";

fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}

fn invalid_data(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}

fn parse_value(args: &[String], i: &mut usize, flag: &str) -> Result<String, io::Error> {
    *i += 1;
    args.get(*i)
        .cloned()
        .ok_or_else(|| invalid(format!("{flag} requires a value")))
}

fn parse_usize(value: &str, flag: &str) -> Result<usize, io::Error> {
    value.parse::<usize>().map_err(|_| {
        invalid(format!(
            "{flag} requires a non-negative integer, got {value:?}"
        ))
    })
}

fn read_input(input: Option<&str>) -> Result<Vec<u8>, io::Error> {
    match input {
        Some("-") | None => {
            let mut buf = Vec::new();
            io::stdin().read_to_end(&mut buf)?;
            if buf.is_empty() {
                return Err(invalid(
                    "no input: pass --input <file.json>, use --input -, or pipe JSON on stdin",
                ));
            }
            Ok(buf)
        }
        Some(path) => fs::read(path),
    }
}

fn normalize_conversation(conversation: &mut Conversation) {
    conversation.metadata.timestamp = conversation.metadata.timestamp.trim().to_string();
    conversation.summary = conversation.summary.trim().to_string();
    conversation.metadata.updated_at = None;

    for turn in &mut conversation.turns {
        turn.role = turn.role.trim().to_lowercase();
    }

    let mut keywords = Vec::new();
    for keyword in conversation.keywords.drain(..) {
        let keyword = keyword.trim().to_string();
        if keyword.is_empty() {
            continue;
        }
        if !keywords
            .iter()
            .any(|existing: &String| existing.eq_ignore_ascii_case(&keyword))
        {
            keywords.push(keyword);
        }
    }
    conversation.keywords = keywords;
}

fn validate_conversation(
    conversation: &Conversation,
    require_content: bool,
) -> Result<(), io::Error> {
    storage::sanitize_id(&conversation.id)?;

    if conversation.metadata.timestamp.is_empty() {
        return Err(invalid_data(
            "metadata.timestamp is required (ISO 8601 UTC)",
        ));
    }

    if require_content {
        if conversation.turns.is_empty() {
            return Err(invalid_data("turns must contain at least one turn"));
        }
        if conversation.summary.is_empty() {
            return Err(invalid_data(
                "summary is required for a new or replaced conversation",
            ));
        }
    }

    for (index, turn) in conversation.turns.iter().enumerate() {
        if turn.role != "user" && turn.role != "assistant" {
            return Err(invalid_data(format!(
                "turn {}: role must be \"user\" or \"assistant\"",
                index + 1
            )));
        }
        if turn.content.trim().is_empty() {
            return Err(invalid_data(format!(
                "turn {}: content must not be empty",
                index + 1
            )));
        }
    }

    Ok(())
}

/// Largest k where the last k stored turns equal the first k incoming turns.
fn overlap_len(existing: &[Turn], incoming: &[Turn]) -> usize {
    let max = existing.len().min(incoming.len());
    for k in (1..=max).rev() {
        if existing[existing.len() - k..] == incoming[..k] {
            return k;
        }
    }
    0
}

fn emit_save_report(report: &SaveReport, json_out: bool, quiet: bool) {
    if quiet {
        return;
    }
    if json_out {
        println!("{}", report.to_json());
    } else {
        report.print_text();
    }
}

struct SaveReport {
    id: String,
    status: &'static str,
    total_turns: usize,
    added_turns: usize,
    skipped_duplicates: usize,
    original_size_bytes: usize,
    compressed_size_bytes: usize,
    path: String,
}

impl SaveReport {
    fn print_text(&self) {
        match self.status {
            "unchanged" => println!(
                "unchanged {} ({} turns; no new data)",
                self.id, self.total_turns
            ),
            "updated" => {
                let mut note = if self.added_turns == 0 {
                    "no new turns".to_string()
                } else {
                    format!("+{} turns", self.added_turns)
                };
                if self.skipped_duplicates > 0 {
                    note.push_str(&format!(
                        ", {} duplicate(s) skipped",
                        self.skipped_duplicates
                    ));
                }
                println!(
                    "updated {} ({}; total {}; {} -> {} bytes) at {}",
                    self.id,
                    note,
                    self.total_turns,
                    self.original_size_bytes,
                    self.compressed_size_bytes,
                    self.path
                );
            }
            _ => println!(
                "{} {} ({} turns; {} -> {} bytes) at {}",
                self.status,
                self.id,
                self.total_turns,
                self.original_size_bytes,
                self.compressed_size_bytes,
                self.path
            ),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "id": self.id,
            "status": self.status,
            "total_turns": self.total_turns,
            "added_turns": self.added_turns,
            "skipped_duplicates": self.skipped_duplicates,
            "original_size_bytes": self.original_size_bytes,
            "compressed_size_bytes": self.compressed_size_bytes,
            "path": self.path,
        })
    }
}

pub fn save(args: &[String]) -> Result<(), io::Error> {
    let mut input: Option<String> = None;
    let mut append = false;
    let mut replace = false;
    let mut json_out = false;
    let mut quiet = false;
    let mut forced_format: Option<storage::CompressionFormat> = None;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--append" | "-a" => append = true,
            "--replace" | "-r" => replace = true,
            "--json" => json_out = true,
            "--quiet" | "-q" => quiet = true,
            "--input" | "-i" => input = Some(parse_value(args, &mut i, "--input")?),
            "--format" => {
                let value = parse_value(args, &mut i, "--format")?;
                forced_format = Some(match value.as_str() {
                    "gzip" => storage::CompressionFormat::Gzip,
                    "zstd" => storage::CompressionFormat::Zstd,
                    "zstd-dict" => storage::CompressionFormat::ZstdDict,
                    "brotli" => storage::CompressionFormat::Brotli,
                    other => {
                        return Err(invalid(format!(
                            "--format must be gzip, zstd, zstd-dict or brotli, got {other:?}"
                        )))
                    }
                });
            }
            other => return Err(invalid(format!("unknown argument: {other}"))),
        }
        i += 1;
    }

    if append && replace {
        return Err(invalid("--append and --replace are mutually exclusive"));
    }
    if json_out && quiet {
        return Err(invalid("--json and --quiet are mutually exclusive"));
    }

    let raw = read_input(input.as_deref())?;
    let mut conversation: Conversation = serde_json::from_slice(&raw)
        .map_err(|e| invalid_data(format!("invalid conversation JSON: {e}")))?;

    normalize_conversation(&mut conversation);
    storage::sanitize_id(&conversation.id)?;

    let root = storage::data_dir()?;
    let dictionary = storage::load_dictionary(&root)?;
    let existing = storage::try_load_conversation(&conversation.id, dictionary.as_deref())?;
    let existing_format = existing.as_ref().map(|(_, format)| *format);

    // Determine the format to write: an explicit --format wins. Otherwise
    // keep gzip/brotli archives as they are, keep zstd archives zstd (upgrading
    // to zstd-dict when a dictionary appears), and for new conversations pick
    // zstd-dict when a dictionary exists, else brotli (measured best without
    // one).
    let write_format = match forced_format {
        Some(format) => format,
        None => match existing_format {
            Some(storage::CompressionFormat::Gzip) => storage::CompressionFormat::Gzip,
            Some(storage::CompressionFormat::Brotli) => storage::CompressionFormat::Brotli,
            Some(storage::CompressionFormat::Zstd | storage::CompressionFormat::ZstdDict) => {
                if dictionary.is_some() {
                    storage::CompressionFormat::ZstdDict
                } else {
                    storage::CompressionFormat::Zstd
                }
            }
            None => {
                if dictionary.is_some() {
                    storage::CompressionFormat::ZstdDict
                } else {
                    storage::CompressionFormat::Brotli
                }
            }
        },
    };
    if write_format == storage::CompressionFormat::ZstdDict && dictionary.is_none() {
        return Err(invalid(
            "--format zstd-dict requires a trained dictionary (run `convo reindex --train-dictionary`)",
        ));
    }
    let path = storage::conversation_path(&root, &conversation.id, write_format)?;
    // When the format changes the file extension may change too; the old file
    // is removed after the new one is written.
    let old_path = match existing_format {
        Some(format) => Some(storage::conversation_path(&root, &conversation.id, format)?),
        None => None,
    };

    // Appending to an existing archive may carry only a summary/keyword update,
    // but a new conversation still needs real content.
    validate_conversation(&conversation, !(append && existing.is_some()))?;

    if existing.is_some() && !append && !replace {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "conversation {} already exists; use --append to add turns or --replace to overwrite",
                conversation.id
            ),
        ));
    }

    let mut status = if existing.is_some() {
        "replaced"
    } else {
        "saved"
    };
    let mut added_turns = if existing.is_none() {
        conversation.turns.len()
    } else {
        0
    };
    let mut skipped_duplicates = 0;

    if append {
        if let Some((existing, _fmt)) = existing {
            let existing_updated_at = existing.metadata.updated_at.clone();
            let incoming_timestamp = conversation.metadata.timestamp.clone();

            let overlap = overlap_len(&existing.turns, &conversation.turns);
            skipped_duplicates = overlap;
            let new_turns = conversation.turns.split_off(overlap);
            added_turns = new_turns.len();
            let mut merged = existing.turns;
            merged.extend(new_turns);
            conversation.turns = merged;

            let summary_changed =
                !conversation.summary.is_empty() && conversation.summary != existing.summary;
            let keywords_changed =
                !conversation.keywords.is_empty() && conversation.keywords != existing.keywords;

            if conversation.summary.is_empty() {
                conversation.summary = existing.summary;
            }
            if conversation.keywords.is_empty() {
                conversation.keywords = existing.keywords;
            }

            let content_changed = added_turns > 0 || summary_changed || keywords_changed;
            conversation.metadata.timestamp = existing.metadata.timestamp;
            if content_changed {
                conversation.metadata.updated_at = Some(incoming_timestamp);
                status = "updated";
            } else {
                conversation.metadata.updated_at = existing_updated_at;
                status = "unchanged";
            }
        }
    }

    conversation.metadata.total_turns = conversation.turns.len();
    conversation.metadata.compression_used = write_format.name().to_string();

    // Converge so stored metadata matches the real uncompressed size.
    conversation.metadata.original_size_bytes = 0;
    loop {
        let size = serde_json::to_vec(&conversation)
            .map_err(|e| invalid_data(e.to_string()))?
            .len();
        if size == conversation.metadata.original_size_bytes {
            break;
        }
        conversation.metadata.original_size_bytes = size;
    }

    let (compressed, original_size, _fmt) = storage::compress_conversation(
        &conversation,
        write_format,
        dictionary.as_deref(),
    )?;

    fs::create_dir_all(storage::conversations_dir(&root))?;
    storage::atomic_write(&path, &compressed)?;
    // If the format (and therefore extension) changed, drop the old file.
    if let Some(old_path) = &old_path {
        if old_path != &path {
            fs::remove_file(old_path)?;
        }
    }

    let entry = IndexEntry {
        id: conversation.id.clone(),
        timestamp: conversation.metadata.timestamp.clone(),
        updated_at: conversation.metadata.updated_at.clone(),
        total_turns: conversation.metadata.total_turns,
        summary: conversation.summary.clone(),
        keywords: conversation.keywords.clone(),
        file: storage::archive_file_name(&conversation.id, write_format),
        original_size_bytes: original_size,
        compressed_size_bytes: compressed.len(),
    };

    let mut index = storage::load_index(&root)?;
    index.retain(|existing| existing.id != entry.id);
    index.push(entry);
    index.sort_by(|a, b| b.activity_timestamp().cmp(a.activity_timestamp()));
    storage::save_index(&root, &index)?;

    // Keep an existing search index in sync; it is created by `reindex`.
    if let Some(mut search_index) = storage::load_search_index(&root)? {
        search_index.conversations.insert(
            conversation.id.clone(),
            storage::conversation_tokens(&conversation),
        );
        search_index.version = storage::SEARCH_INDEX_VERSION;
        search_index.fingerprint = storage::index_fingerprint(&index);
        storage::save_search_index(&root, &search_index)?;
    }

    let report = SaveReport {
        id: conversation.id.clone(),
        status,
        total_turns: conversation.metadata.total_turns,
        added_turns,
        skipped_duplicates,
        original_size_bytes: original_size,
        compressed_size_bytes: compressed.len(),
        path: path.display().to_string(),
    };
    emit_save_report(&report, json_out, quiet);
    Ok(())
}

pub fn reindex(args: &[String]) -> Result<(), io::Error> {
    let mut json_out = false;
    let mut train_dictionary = false;
    for arg in args {
        match arg.as_str() {
            "--json" => json_out = true,
            "--train-dictionary" => train_dictionary = true,
            other => return Err(invalid(format!("unknown argument: {other}"))),
        }
    }

    let root = storage::data_dir()?;
    let dir = storage::conversations_dir(&root);
    let mut entries = Vec::new();
    let mut skipped = 0usize;
    let mut trained = false;

    // Optionally train a new dictionary from existing archives.
    if train_dictionary {
        match storage::train_dictionary(&root, 16_384) {
            Ok(dict) if !dict.is_empty() => {
                fs::create_dir_all(&root)?;
                fs::write(storage::dictionary_path(&root), &dict)?;
                trained = true;
            }
            Ok(_) => eprintln!(
                "note: not enough archives to train a dictionary (need at least {})",
                storage::MIN_DICTIONARY_SAMPLES
            ),
            Err(err) => eprintln!("warning: dictionary training failed: {err}"),
        }
    }

    // Load after training so freshly trained dictionaries are used.
    let dictionary = storage::load_dictionary(&root)?;

    let mut search_index = storage::SearchIndex {
        version: storage::SEARCH_INDEX_VERSION,
        fingerprint: 0,
        conversations: Default::default(),
    };

    match fs::read_dir(&dir) {
        Ok(read_dir) => {
            for item in read_dir {
                let path = item?.path();
                let file_name = match path.file_name().and_then(|name| name.to_str()) {
                    Some(name) => name.to_string(),
                    None => continue,
                };
                let id = match storage::archive_id(&file_name) {
                    Some(id) => id,
                    None => continue,
                };

                match storage::load_conversation(id, dictionary.as_deref()) {
                    Ok((conversation, _fmt)) => {
                        if conversation.id != id {
                            eprintln!(
                                "warning: skipping {file_name}: internal id {} does not match file name",
                                conversation.id
                            );
                            skipped += 1;
                            continue;
                        }
                        let compressed_size_bytes = fs::metadata(&path)
                            .map(|meta| meta.len() as usize)
                            .unwrap_or(0);
                        search_index.conversations.insert(
                            conversation.id.clone(),
                            storage::conversation_tokens(&conversation),
                        );
                        entries.push(IndexEntry {
                            id: conversation.id.clone(),
                            timestamp: conversation.metadata.timestamp.clone(),
                            updated_at: conversation.metadata.updated_at.clone(),
                            total_turns: conversation.turns.len(),
                            summary: conversation.summary.clone(),
                            keywords: conversation.keywords.clone(),
                            file: file_name,
                            original_size_bytes: conversation.metadata.original_size_bytes,
                            compressed_size_bytes,
                        });
                    }
                    Err(err) => {
                        eprintln!("warning: skipping {file_name}: {err}");
                        skipped += 1;
                    }
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }

    // Rollup segments hold conversations whose standalone files were removed.
    // Standalone archives win when an id appears in both (a rolled-up
    // conversation that was appended to gets materialized back).
    let mut seen_ids: std::collections::BTreeSet<String> =
        entries.iter().map(|entry| entry.id.clone()).collect();
    match fs::read_dir(storage::segments_dir(&root)) {
        Ok(read_dir) => {
            for item in read_dir {
                let path = item?.path();
                let file_name = match path.file_name().and_then(|name| name.to_str()) {
                    Some(name) if name.ends_with(".jsonl.zst") => name.to_string(),
                    _ => continue,
                };
                let relative = format!("segments/{file_name}");
                let compressed = fs::read(&path)?;
                let segment_size = compressed.len();
                let (raw, _fmt) = match storage::decompress_segment(
                    &compressed,
                    dictionary.as_deref(),
                ) {
                    Ok(decoded) => decoded,
                    Err(err) => {
                        eprintln!("warning: skipping {relative}: {err}");
                        skipped += 1;
                        continue;
                    }
                };

                for line in raw.split(|byte| *byte == b'\n') {
                    if line.is_empty() {
                        continue;
                    }
                    let conversation: Conversation = match serde_json::from_slice(line) {
                        Ok(conversation) => conversation,
                        Err(err) => {
                            eprintln!("warning: skipping a record in {relative}: {err}");
                            skipped += 1;
                            continue;
                        }
                    };
                    if !seen_ids.insert(conversation.id.clone()) {
                        // A standalone archive (or an earlier segment) already
                        // covers this id; keep that copy.
                        continue;
                    }
                    search_index.conversations.insert(
                        conversation.id.clone(),
                        storage::conversation_tokens(&conversation),
                    );
                    entries.push(IndexEntry {
                        id: conversation.id.clone(),
                        timestamp: conversation.metadata.timestamp.clone(),
                        updated_at: conversation.metadata.updated_at.clone(),
                        total_turns: conversation.turns.len(),
                        summary: conversation.summary.clone(),
                        keywords: conversation.keywords.clone(),
                        file: relative.clone(),
                        original_size_bytes: conversation.metadata.original_size_bytes,
                        compressed_size_bytes: segment_size,
                    });
                }
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        Err(err) => return Err(err),
    }
    entries.sort_by(|a, b| b.activity_timestamp().cmp(a.activity_timestamp()));
    storage::save_index(&root, &entries)?;
    search_index.fingerprint = storage::index_fingerprint(&entries);
    storage::save_search_index(&root, &search_index)?;

    if json_out {
        println!(
            "{}",
            json!({
                "reindexed": entries.len(),
                "skipped": skipped,
                "index": root.join("index.json.gz").display().to_string(),
                "search_index": storage::search_index_path(&root).display().to_string(),
                "dictionary_trained": trained,
                "dictionary": if storage::dictionary_path(&root).exists() {
                    Some(storage::dictionary_path(&root).display().to_string())
                } else {
                    None
                },
            })
        );
    } else {
        println!(
            "reindexed {} conversation(s) at {} ({} skipped)",
            entries.len(),
            root.display(),
            skipped
        );
        if trained {
            println!(
                "trained dictionary at {}",
                storage::dictionary_path(&root).display()
            );
        }
    }
    Ok(())
}

fn print_entry(entry: &IndexEntry) {
    print!(
        "{}  {}  turns={}  {}B",
        entry.id, entry.timestamp, entry.total_turns, entry.compressed_size_bytes
    );
    if let Some(updated) = &entry.updated_at {
        print!("  updated={updated}");
    }
    println!();
    println!("  summary: {}", entry.summary);
    if !entry.keywords.is_empty() {
        println!("  keywords: {}", entry.keywords.join(", "));
    }
}

/// Pack old conversations into solid segments, deleting the originals.
///
/// Segment entries stay readable through the index; appending to one
/// materializes it back into a standalone archive.
pub fn rollup(args: &[String]) -> Result<(), io::Error> {
    let mut older_than: Option<String> = None;
    let mut all = false;
    let mut block_size = 64usize;
    let mut dry_run = false;
    let mut json_out = false;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--all" => all = true,
            "--older-than" => older_than = Some(parse_value(args, &mut i, "--older-than")?),
            "--block-size" => {
                let value = parse_value(args, &mut i, "--block-size")?;
                block_size = parse_usize(&value, "--block-size")?;
            }
            "--dry-run" => dry_run = true,
            "--json" => json_out = true,
            other => return Err(invalid(format!("unknown argument: {other}"))),
        }
        i += 1;
    }

    if block_size == 0 {
        return Err(invalid("--block-size must be at least 1"));
    }
    if !all && older_than.is_none() {
        return Err(invalid(
            "usage: convo rollup (--older-than <ISO8601 UTC> | --all) [--block-size N] [--dry-run] [--json]",
        ));
    }
    // Timestamps are ISO 8601 UTC strings, so lexicographic order is chronological.
    let cutoff = older_than.unwrap_or_else(|| "9999".to_string());

    let root = storage::data_dir()?;
    let dictionary = storage::load_dictionary(&root)?;
    let mut index = storage::load_index(&root)?;

    // Candidates: standalone conversations older than the cutoff, oldest first.
    let mut selected: Vec<IndexEntry> = index
        .iter()
        .filter(|entry| {
            !storage::is_segment_file(&entry.file) && entry.activity_timestamp() < cutoff.as_str()
        })
        .cloned()
        .collect();
    selected.sort_by(|a, b| a.activity_timestamp().cmp(b.activity_timestamp()));

    if selected.is_empty() {
        if json_out {
            println!("{}", json!({"rolled_up": 0, "segments": []}));
        } else {
            println!("nothing to roll up");
        }
        return Ok(());
    }

    if dry_run {
        if json_out {
            println!(
                "{}",
                json!({
                    "would_roll_up": selected.len(),
                    "conversations": selected.iter().map(|entry| &entry.id).collect::<Vec<_>>(),
                })
            );
        } else {
            for entry in &selected {
                println!(
                    "would roll up {} ({})",
                    entry.id,
                    entry.activity_timestamp()
                );
            }
        }
        return Ok(());
    }

    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| io::Error::new(io::ErrorKind::Other, e))?
        .as_millis();

    let mut rolled_up = 0usize;
    let mut segments: Vec<String> = Vec::new();

    for (block_index, block) in selected.chunks(block_size).enumerate() {
        // Load everything first so a failure cannot lose data.
        let mut loaded = Vec::with_capacity(block.len());
        for entry in block {
            match storage::load_entry_conversation(&root, entry, dictionary.as_deref()) {
                Ok((conversation, _fmt)) => loaded.push(conversation),
                Err(err) => eprintln!("warning: skipping {}: {err}", entry.id),
            }
        }
        if loaded.is_empty() {
            continue;
        }

        let (compressed, _raw_len) = storage::compress_segment(&loaded, dictionary.as_deref())?;
        let file_name = format!("seg-{now}-{block_index}.jsonl.zst");
        let relative = format!("segments/{file_name}");
        let segment_path = storage::segments_dir(&root).join(&file_name);
        fs::create_dir_all(storage::segments_dir(&root))?;
        storage::atomic_write(&segment_path, &compressed)?;

        // Verify the segment reads back before removing the originals.
        let written = fs::read(&segment_path)?;
        let (raw, _fmt) = storage::decompress_segment(&written, dictionary.as_deref())?;
        let mut found: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for line in raw.split(|byte| *byte == b'\n') {
            if line.is_empty() {
                continue;
            }
            let conversation: Conversation = serde_json::from_slice(line)
                .map_err(|e| invalid_data(format!("segment {relative} is corrupt: {e}")))?;
            found.insert(conversation.id);
        }
        let expected: std::collections::BTreeSet<String> =
            loaded.iter().map(|conversation| conversation.id.clone()).collect();
        if found != expected {
            return Err(invalid_data(format!(
                "segment verification failed for {relative}; originals were kept"
            )));
        }

        // Only now remove the originals and repoint the index.
        for conversation in &loaded {
            if let Some((path, _fmt)) =
                storage::find_conversation_path(&root, &conversation.id)?
            {
                fs::remove_file(path)?;
            }
        }
        let segment_size = written.len();
        let ids: std::collections::BTreeSet<&String> =
            loaded.iter().map(|conversation| &conversation.id).collect();
        for entry in index.iter_mut() {
            if ids.contains(&entry.id) {
                entry.file = relative.clone();
                entry.compressed_size_bytes = segment_size;
            }
        }
        segments.push(relative);
        rolled_up += loaded.len();
    }

    storage::save_index(&root, &index)?;

    // Entries changed size and location, so refresh the search index fingerprint.
    if let Some(mut search_index) = storage::load_search_index(&root)? {
        search_index.fingerprint = storage::index_fingerprint(&index);
        storage::save_search_index(&root, &search_index)?;
    }

    if json_out {
        println!(
            "{}",
            json!({"rolled_up": rolled_up, "segments": segments})
        );
    } else {
        println!(
            "rolled up {rolled_up} conversation(s) into {} segment(s)",
            segments.len()
        );
        for segment in &segments {
            println!("  {segment}");
        }
    }
    Ok(())
}

pub fn list(args: &[String]) -> Result<(), io::Error> {
    let mut limit = Some(DEFAULT_LIST_LIMIT);
    let mut json_out = false;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_out = true,
            "--all" => limit = None,
            "--limit" => {
                let value = parse_value(args, &mut i, "--limit")?;
                let n = parse_usize(&value, "--limit")?;
                limit = if n == 0 { None } else { Some(n) };
            }
            other => return Err(invalid(format!("unknown argument: {other}"))),
        }
        i += 1;
    }

    let root = storage::data_dir()?;
    let mut index = storage::load_index(&root)?;
    index.sort_by(|a, b| b.activity_timestamp().cmp(a.activity_timestamp()));

    let total = index.len();
    let shown = limit.map_or(total, |n| n.min(total));
    let visible = &index[..shown];

    if json_out {
        println!(
            "{}",
            json!({
                "total": total,
                "shown": shown,
                "conversations": visible,
            })
        );
        return Ok(());
    }

    if index.is_empty() {
        println!("no conversations saved in {}", root.display());
        if storage::conversations_dir(&root).is_dir() {
            println!("if archives exist, run `convo reindex`");
        }
        return Ok(());
    }

    for entry in visible {
        print_entry(entry);
    }
    if shown < total {
        eprintln!("showing {shown} of {total}; use --limit 0 for all");
    }
    Ok(())
}

#[derive(Serialize)]
struct SearchTurn {
    turn: usize,
    role: String,
    snippet: String,
}

#[derive(Serialize)]
struct SearchHit {
    id: String,
    timestamp: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    updated_at: Option<String>,
    total_turns: usize,
    summary: String,
    keywords: Vec<String>,
    matched_in: Vec<String>,
    turn_matches: usize,
    snippets: Vec<SearchTurn>,
}

fn search_terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    for raw in query.split_whitespace() {
        let term: String = raw
            .trim_matches(|c: char| {
                !c.is_alphanumeric() && !matches!(c, '_' | '-' | '.' | '+' | '#')
            })
            .to_lowercase();
        if !term.is_empty() && !terms.contains(&term) {
            terms.push(term);
        }
    }
    terms
}

fn snippet_for(content: &str, terms: &[String], max_chars: usize) -> String {
    let lower = content.to_lowercase();
    let match_byte = terms
        .iter()
        .filter_map(|term| lower.find(term))
        .min()
        .unwrap_or(0);

    let total_chars = content.chars().count();
    let mut match_char = content
        .char_indices()
        .take_while(|(byte, _)| *byte < match_byte)
        .count();
    if match_char >= total_chars {
        match_char = total_chars.saturating_sub(1);
    }

    let mut start = match_char.saturating_sub(max_chars / 3);
    let end = (start + max_chars).min(total_chars);
    if end - start < max_chars {
        start = end.saturating_sub(max_chars);
    }

    let mut snippet: String = content.chars().skip(start).take(end - start).collect();
    snippet = snippet.split_whitespace().collect::<Vec<_>>().join(" ");
    if start > 0 {
        snippet.insert_str(0, "… ");
    }
    if end < total_chars {
        snippet.push_str(" …");
    }
    snippet
}

pub fn search(args: &[String]) -> Result<(), io::Error> {
    let mut limit = Some(DEFAULT_SEARCH_LIMIT);
    let mut snippet_limit = DEFAULT_SEARCH_SNIPPETS;
    let mut metadata_only = false;
    let mut json_out = false;
    let mut query_parts = Vec::new();
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_out = true,
            "--metadata-only" => metadata_only = true,
            "--limit" => {
                let value = parse_value(args, &mut i, "--limit")?;
                let n = parse_usize(&value, "--limit")?;
                limit = if n == 0 { None } else { Some(n) };
            }
            "--snippets" => {
                let value = parse_value(args, &mut i, "--snippets")?;
                snippet_limit = parse_usize(&value, "--snippets")?;
            }
            other if other.starts_with('-') => {
                return Err(invalid(format!("unknown argument: {other}")));
            }
            other => query_parts.push(other.to_string()),
        }
        i += 1;
    }

    if query_parts.is_empty() {
        return Err(invalid(
            "usage: convo search <terms...> [--limit N] [--snippets N] [--metadata-only] [--json]",
        ));
    }

    let query = query_parts.join(" ");
    let terms = search_terms(&query);
    if terms.is_empty() {
        return Err(invalid("search query must contain at least one term"));
    }

    let root = storage::data_dir()?;
    let dictionary = storage::load_dictionary(&root)?;
    let index = storage::load_index(&root)?;
    if index.is_empty() && storage::conversations_dir(&root).is_dir() {
        eprintln!("hint: index is empty; run `convo reindex`");
    }

    // Prune archives that cannot match before decompressing them. The search
    // index is exact for ASCII alphanumeric terms and falls back to a full
    // scan otherwise (see storage::search_candidates).
    let candidates: Option<std::collections::BTreeSet<String>> = if metadata_only {
        None
    } else {
        match storage::load_search_index(&root)? {
            Some(search_index) => storage::search_candidates(&search_index, &index, &terms),
            None => None,
        }
    };

    let mut scored: Vec<(usize, SearchHit)> = Vec::new();

    for entry in &index {
        if let Some(candidates) = &candidates {
            if !candidates.contains(&entry.id) {
                continue;
            }
        }

        let mut haystack = format!(
            "{}\n{}\n{}\n",
            entry.id.to_lowercase(),
            entry.summary.to_lowercase(),
            entry.keywords.join("\n").to_lowercase()
        );

        let mut matched_in = Vec::new();
        if terms
            .iter()
            .any(|term| entry.id.to_lowercase().contains(term))
        {
            matched_in.push("id".to_string());
        }
        if terms
            .iter()
            .any(|term| entry.summary.to_lowercase().contains(term))
        {
            matched_in.push("summary".to_string());
        }
        if entry.keywords.iter().any(|keyword| {
            let keyword = keyword.to_lowercase();
            terms.iter().any(|term| keyword.contains(term))
        }) {
            matched_in.push("keywords".to_string());
        }

        // (turn index, number of distinct query terms, role, content)
        let mut turn_matches: Vec<(usize, usize, String, String)> = Vec::new();
        if !metadata_only {
            match storage::load_entry_conversation(&root, entry, dictionary.as_deref()) {
                Ok((loaded, _fmt)) => {
                    for (turn_index, turn) in loaded.turns.iter().enumerate() {
                        let lower = turn.content.to_lowercase();
                        haystack.push_str(&lower);
                        haystack.push('\n');
                        let term_count = terms
                            .iter()
                            .filter(|term| lower.contains(term.as_str()))
                            .count();
                        if term_count > 0 {
                            turn_matches.push((
                                turn_index,
                                term_count,
                                turn.role.clone(),
                                turn.content.clone(),
                            ));
                        }
                    }
                }
                Err(err) => {
                    eprintln!("warning: skipping {}: {err}", entry.id);
                    continue;
                }
            }
        }

        if !terms.iter().all(|term| haystack.contains(term)) {
            continue;
        }
        if !turn_matches.is_empty() {
            matched_in.push("turns".to_string());
        }

        // Show the turns with the most query terms first, then chronological.
        turn_matches.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));

        let turn_match_count = turn_matches.len();
        let score = turn_match_count + matched_in.len();
        let snippets = turn_matches
            .iter()
            .take(snippet_limit)
            .map(|(turn_index, _, role, content)| SearchTurn {
                turn: turn_index + 1,
                role: role.clone(),
                snippet: snippet_for(content, &terms, SNIPPET_CHARS),
            })
            .collect();

        scored.push((
            score,
            SearchHit {
                id: entry.id.clone(),
                timestamp: entry.timestamp.clone(),
                updated_at: entry.updated_at.clone(),
                total_turns: entry.total_turns,
                summary: entry.summary.clone(),
                keywords: entry.keywords.clone(),
                matched_in,
                turn_matches: turn_match_count,
                snippets,
            },
        ));
    }

    scored.sort_by(|a, b| {
        b.0.cmp(&a.0).then_with(|| {
            let a_time = a.1.updated_at.as_deref().unwrap_or(&a.1.timestamp);
            let b_time = b.1.updated_at.as_deref().unwrap_or(&b.1.timestamp);
            b_time.cmp(a_time)
        })
    });

    let total = scored.len();
    let shown = limit.map_or(total, |n| n.min(total));
    scored.truncate(shown);
    let results: Vec<SearchHit> = scored.into_iter().map(|(_, hit)| hit).collect();

    if json_out {
        println!(
            "{}",
            json!({
                "query": query,
                "total": total,
                "shown": shown,
                "results": results,
            })
        );
        return Ok(());
    }

    if results.is_empty() {
        println!("no conversations matching {query:?}");
        return Ok(());
    }
    if shown < total {
        eprintln!("showing {shown} of {total}; use --limit 0 for all");
    }

    for (hit_index, hit) in results.iter().enumerate() {
        if hit_index > 0 {
            println!();
        }
        print!(
            "{}  {}  turns={}  turn_matches={}",
            hit.id, hit.timestamp, hit.total_turns, hit.turn_matches
        );
        if let Some(updated) = &hit.updated_at {
            print!("  updated={updated}");
        }
        println!();
        println!("  summary: {}", hit.summary);
        if !hit.keywords.is_empty() {
            println!("  keywords: {}", hit.keywords.join(", "));
        }
        println!("  matched: {}", hit.matched_in.join(", "));
        for snippet in &hit.snippets {
            println!(
                "  [turn {} {}] {}",
                snippet.turn, snippet.role, snippet.snippet
            );
        }
    }
    Ok(())
}

pub fn show(args: &[String]) -> Result<(), io::Error> {
    let mut id: Option<String> = None;
    let mut compact = false;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--compact" => compact = true,
            "--pretty" => compact = false,
            "--json" => {}
            other if other.starts_with('-') => {
                return Err(invalid(format!("unknown argument: {other}")));
            }
            other => {
                if id.is_some() {
                    return Err(invalid("usage: convo show <id> [--compact]"));
                }
                id = Some(other.to_string());
            }
        }
        i += 1;
    }

    let id = id.ok_or_else(|| invalid("usage: convo show <id> [--compact]"))?;
    let root = storage::data_dir()?;
    let dictionary = storage::load_dictionary(&root)?;
    let (conversation, _fmt) = storage::load_conversation(&id, dictionary.as_deref())?;
    let output = if compact {
        serde_json::to_string(&conversation)
    } else {
        serde_json::to_string_pretty(&conversation)
    }
    .map_err(|e| invalid_data(e.to_string()))?;
    println!("{output}");
    Ok(())
}

fn truncate_chars(content: &str, max_chars: usize) -> String {
    let total = content.chars().count();
    if total <= max_chars {
        return content.to_string();
    }

    let keep = max_chars.saturating_sub(TRUNCATION_SUFFIX.chars().count());
    let mut out: String = content.chars().take(keep).collect();
    out.push_str(TRUNCATION_SUFFIX);
    out
}

/// Select the newest turns within both the turn count and character budget.
/// Returns the selected turns in chronological order and whether the newest
/// turn itself had to be truncated.
fn build_resume_turns(turns: &[Turn], last: usize, max_chars: usize) -> (Vec<Turn>, bool) {
    let total = turns.len();
    let last = if last == 0 { total } else { last.min(total) };
    let start = total.saturating_sub(last);
    let candidates = &turns[start..];

    let mut selected_rev = Vec::new();
    let mut used = 0;
    let mut truncated = false;

    for turn in candidates.iter().rev() {
        let cost = turn.content.chars().count() + turn.role.chars().count() + 4;
        if max_chars > 0 && used + cost > max_chars {
            if selected_rev.is_empty() {
                let available = max_chars
                    .saturating_sub(turn.role.chars().count() + 4)
                    .max(1);
                selected_rev.push(Turn {
                    role: turn.role.clone(),
                    content: truncate_chars(&turn.content, available),
                });
                truncated = true;
            }
            break;
        }
        selected_rev.push(turn.clone());
        used += cost;
    }

    selected_rev.reverse();
    (selected_rev, truncated)
}

pub fn resume(args: &[String]) -> Result<(), io::Error> {
    let mut id: Option<String> = None;
    let mut last = DEFAULT_RESUME_TURNS;
    let mut max_chars = DEFAULT_RESUME_MAX_CHARS;
    let mut json_out = false;
    let mut i = 0;

    while i < args.len() {
        match args[i].as_str() {
            "--json" => json_out = true,
            "--all" => last = 0,
            "--last" => {
                let value = parse_value(args, &mut i, "--last")?;
                last = parse_usize(&value, "--last")?;
            }
            "--max-chars" => {
                let value = parse_value(args, &mut i, "--max-chars")?;
                max_chars = parse_usize(&value, "--max-chars")?;
            }
            other if other.starts_with('-') => {
                return Err(invalid(format!("unknown argument: {other}")));
            }
            other => {
                if id.is_some() {
                    return Err(invalid(
                        "usage: convo resume <id> [--last N] [--max-chars N] [--json]",
                    ));
                }
                id = Some(other.to_string());
            }
        }
        i += 1;
    }

    if max_chars != 0 && max_chars < MIN_RESUME_MAX_CHARS {
        return Err(invalid(format!(
            "--max-chars must be 0 (unlimited) or at least {MIN_RESUME_MAX_CHARS}"
        )));
    }

    let id =
        id.ok_or_else(|| invalid("usage: convo resume <id> [--last N] [--max-chars N] [--json]"))?;
    let root = storage::data_dir()?;
    let dictionary = storage::load_dictionary(&root)?;
    let (conversation, _fmt) = storage::load_conversation(&id, dictionary.as_deref())?;

    let total_turns = conversation.turns.len();
    let (turns, truncated) = build_resume_turns(&conversation.turns, last, max_chars);
    let shown_turns = turns.len();
    let omitted_turns = total_turns.saturating_sub(shown_turns);

    if json_out {
        println!(
            "{}",
            json!({
                "id": &conversation.id,
                "timestamp": &conversation.metadata.timestamp,
                "updated_at": &conversation.metadata.updated_at,
                "summary": &conversation.summary,
                "keywords": &conversation.keywords,
                "total_turns": total_turns,
                "shown_turns": shown_turns,
                "omitted_turns": omitted_turns,
                "max_chars": max_chars,
                "truncated": truncated,
                "turns": &turns,
            })
        );
        return Ok(());
    }

    println!("conversation: {}", conversation.id);
    println!("timestamp: {}", conversation.metadata.timestamp);
    if let Some(updated) = &conversation.metadata.updated_at {
        println!("updated: {updated}");
    }
    println!("turns: {total_turns} total, {shown_turns} shown, {omitted_turns} omitted");
    if max_chars > 0 {
        println!("budget: {max_chars} chars");
    }
    println!("summary: {}", conversation.summary);
    if !conversation.keywords.is_empty() {
        println!("keywords: {}", conversation.keywords.join(", "));
    }
    println!();
    println!("transcript:");
    for turn in &turns {
        println!("[{}] {}", turn.role, turn.content);
        println!();
    }
    if truncated {
        println!(
            "note: newest turn truncated to fit the budget; run `convo show {}` for the full record.",
            conversation.id
        );
    }
    Ok(())
}

fn conversation_schema() -> Value {
    json!({
        "$schema": "https://json-schema.org/draft/2020-12/schema",
        "title": "convo conversation",
        "description": "One archived conversation. The convo CLI fills in metadata.total_turns, metadata.original_size_bytes, metadata.compression_used, and metadata.updated_at.",
        "type": "object",
        "additionalProperties": false,
        "required": ["id", "metadata", "turns", "summary"],
        "properties": {
            "id": {
                "type": "string",
                "pattern": "^[A-Za-z0-9._-]+$",
                "description": "Stable archive id, e.g. conv_2026-12-15_topic."
            },
            "metadata": {
                "type": "object",
                "additionalProperties": false,
                "required": ["timestamp"],
                "properties": {
                    "timestamp": {
                        "type": "string",
                        "description": "ISO 8601 UTC timestamp for when the conversation started or was archived."
                    },
                    "updated_at": {
                        "type": "string",
                        "description": "CLI-managed: timestamp of the last append. Omit."
                    },
                    "total_turns": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "CLI-managed: total turns after save. Omit."
                    },
                    "original_size_bytes": {
                        "type": "integer",
                        "minimum": 0,
                        "description": "CLI-managed: uncompressed JSON size. Omit."
                    },
                    "compression_used": {
                        "type": "string",
                        "description": "CLI-managed: compression format. Omit."
                    }
                }
            },
            "turns": {
                "type": "array",
                "minItems": 1,
                "description": "User turns verbatim; assistant turns condensed to substantive answers. Omit tool calls and intermediate chatter. On append, an empty array is allowed for a summary-only update.",
                "items": {
                    "type": "object",
                    "additionalProperties": false,
                    "required": ["role", "content"],
                    "properties": {
                        "role": {
                            "type": "string",
                            "enum": ["user", "assistant"]
                        },
                        "content": {
                            "type": "string",
                            "minLength": 1
                        }
                    }
                }
            },
            "summary": {
                "type": "string",
                "minLength": 1,
                "description": "One-paragraph recall summary: goal, decisions, work state, open threads. Required for a new or replaced conversation; empty on append preserves the stored summary."
            },
            "keywords": {
                "type": "array",
                "items": {"type": "string"},
                "description": "Optional search tags. Prefer concrete nouns and project names."
            }
        }
    })
}

pub fn schema(args: &[String]) -> Result<(), io::Error> {
    let mut compact = false;
    for arg in args {
        match arg.as_str() {
            "--compact" => compact = true,
            "--json" => {}
            other => return Err(invalid(format!("unknown argument: {other}"))),
        }
    }

    let schema = conversation_schema();
    let output = if compact {
        serde_json::to_string(&schema)
    } else {
        serde_json::to_string_pretty(&schema)
    }
    .map_err(|e| invalid_data(e.to_string()))?;
    println!("{output}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(role: &str, content: &str) -> Turn {
        Turn {
            role: role.to_string(),
            content: content.to_string(),
        }
    }

    #[test]
    fn overlap_detects_tail_prefix() {
        let existing = vec![turn("user", "a"), turn("assistant", "b"), turn("user", "c")];
        let incoming = vec![
            turn("assistant", "b"),
            turn("user", "c"),
            turn("assistant", "d"),
        ];
        assert_eq!(overlap_len(&existing, &incoming), 2);
    }

    #[test]
    fn overlap_ignores_disjoint_turns() {
        let existing = vec![turn("user", "a")];
        let incoming = vec![turn("user", "b")];
        assert_eq!(overlap_len(&existing, &incoming), 0);
    }

    #[test]
    fn snippet_is_centered_and_compact() {
        let content = format!("{}needle{}", "alpha ".repeat(100), " omega".repeat(100));
        let snippet = snippet_for(&content, &["needle".to_string()], 120);
        assert!(snippet.contains("needle"));
        assert!(snippet.chars().count() <= 130);
    }

    #[test]
    fn snippet_handles_unicode() {
        let content = format!("{}needle{}", "é".repeat(100), "é".repeat(100));
        let snippet = snippet_for(&content, &["needle".to_string()], 80);
        assert!(snippet.contains("needle"));
    }

    #[test]
    fn search_terms_dedupe_case_insensitively() {
        assert_eq!(
            search_terms("Gzip, gzip  compression?"),
            vec!["gzip".to_string(), "compression".to_string()]
        );
    }

    #[test]
    fn resume_respects_last_count() {
        let turns = vec![turn("user", "a"), turn("assistant", "b"), turn("user", "c")];
        let (selected, truncated) = build_resume_turns(&turns, 2, 0);
        assert_eq!(selected.len(), 2);
        assert!(!truncated);
        assert_eq!(selected[0].content, "b");
        assert_eq!(selected[1].content, "c");
    }

    #[test]
    fn resume_truncates_newest_turn_to_budget() {
        let turns = vec![turn("user", &"x".repeat(1000))];
        let (selected, truncated) = build_resume_turns(&turns, 0, 200);
        assert_eq!(selected.len(), 1);
        assert!(truncated);
        assert!(selected[0].content.chars().count() <= 200);
        assert!(selected[0].content.contains("[truncated]"));
    }

    #[test]
    fn schema_is_valid() {
        let value = conversation_schema();
        assert!(value.get("properties").is_some());
        assert!(serde_json::to_string(&value).is_ok());
    }
}
