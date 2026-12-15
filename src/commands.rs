use crate::model::{Conversation, IndexEntry, Turn};
use crate::storage;
use std::fs;
use std::io::{self, Read};

fn read_input(input: Option<&str>) -> Result<Vec<u8>, io::Error> {
    match input {
        Some(path) => fs::read(path),
        None => {
            let mut buf = Vec::new();
            io::stdin().read_to_end(&mut buf)?;
            if buf.is_empty() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "no input: pass --input <file.json> or pipe JSON on stdin",
                ));
            }
            Ok(buf)
        }
    }
}

fn print_entry(entry: &IndexEntry) {
    println!(
        "{}  {}  turns={}  {} B compressed",
        entry.id, entry.timestamp, entry.total_turns, entry.compressed_size_bytes
    );
    println!("    summary:  {}", entry.summary);
    if !entry.keywords.is_empty() {
        println!("    keywords: {}", entry.keywords.join(", "));
    }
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

pub fn save(args: &[String]) -> Result<(), io::Error> {
    let mut input: Option<String> = None;
    let mut append = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--append" | "-a" => append = true,
            "--input" | "-i" => {
                i += 1;
                let value = args.get(i).ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidInput, "--input requires a path")
                })?;
                input = Some(value.clone());
            }
            other => {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("unknown argument: {other}"),
                ))
            }
        }
        i += 1;
    }

    let raw = read_input(input.as_deref())?;
    let mut conversation: Conversation = serde_json::from_slice(&raw)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    storage::sanitize_id(&conversation.id)?;

    let mut updated = false;
    let mut added_turns = 0;
    let mut skipped_turns = 0;

    if append {
        if let Some(existing) = storage::try_load_conversation(&conversation.id)? {
            let overlap = overlap_len(&existing.turns, &conversation.turns);
            skipped_turns = overlap;

            let mut merged = existing.turns;
            let new_turns = conversation.turns.split_off(overlap);
            added_turns = new_turns.len();
            merged.extend(new_turns);
            conversation.turns = merged;

            if conversation.summary.trim().is_empty() {
                conversation.summary = existing.summary;
            }
            if conversation.keywords.is_empty() {
                conversation.keywords = existing.keywords;
            }
            updated = true;
        }
    }

    conversation.metadata.total_turns = conversation.turns.len();
    conversation.metadata.compression_used = "gzip".to_string();

    // Converge so stored metadata matches the real uncompressed size.
    conversation.metadata.original_size_bytes = 0;
    loop {
        let size = serde_json::to_vec(&conversation)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?
            .len();
        if size == conversation.metadata.original_size_bytes {
            break;
        }
        conversation.metadata.original_size_bytes = size;
    }

    let (compressed, original_size) = storage::compress_conversation(&conversation)?;

    let root = storage::data_dir()?;
    let conv_dir = storage::conversations_dir(&root);
    fs::create_dir_all(&conv_dir)?;

    let file_name = format!("{}.json.gz", conversation.id);
    let path = conv_dir.join(&file_name);
    storage::atomic_write(&path, &compressed)?;

    let entry = IndexEntry {
        id: conversation.id.clone(),
        timestamp: conversation.metadata.timestamp.clone(),
        total_turns: conversation.metadata.total_turns,
        summary: conversation.summary.clone(),
        keywords: conversation.keywords.clone(),
        file: file_name,
        original_size_bytes: original_size,
        compressed_size_bytes: compressed.len(),
    };

    let mut index = storage::load_index(&root)?;
    index.retain(|existing| existing.id != entry.id);
    index.push(entry);
    index.sort_by(|a, b| b.timestamp.cmp(&a.timestamp));
    storage::save_index(&root, &index)?;

    if updated {
        let mut note = if added_turns == 0 {
            "no new turns".to_string()
        } else {
            format!("+{} turns", added_turns)
        };
        if skipped_turns > 0 {
            note.push_str(&format!(", {} duplicate(s) skipped", skipped_turns));
        }
        println!(
            "updated {} ({}; total {}; {} -> {} bytes) at {}",
            conversation.id,
            note,
            conversation.metadata.total_turns,
            original_size,
            compressed.len(),
            path.display()
        );
    } else {
        println!(
            "saved {} ({} -> {} bytes) at {}",
            conversation.id,
            original_size,
            compressed.len(),
            path.display()
        );
    }
    Ok(())
}

pub fn list() -> Result<(), io::Error> {
    let root = storage::data_dir()?;
    let index = storage::load_index(&root)?;

    if index.is_empty() {
        println!("no conversations saved in {}", root.display());
        return Ok(());
    }

    for entry in &index {
        print_entry(entry);
    }
    Ok(())
}

pub fn search(args: &[String]) -> Result<(), io::Error> {
    let query = args.first().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: convo search <query>",
        )
    })?;
    let root = storage::data_dir()?;
    let index = storage::load_index(&root)?;
    let needle = query.to_lowercase();
    let needle = needle.as_str();

    let matches: Vec<&IndexEntry> = index
        .iter()
        .filter(|entry| {
            entry.id.to_lowercase().contains(needle)
                || entry.summary.to_lowercase().contains(needle)
                || entry
                    .keywords
                    .iter()
                    .any(|keyword| keyword.to_lowercase().contains(needle))
        })
        .collect();

    if matches.is_empty() {
        println!("no conversations matching {query:?}");
        return Ok(());
    }

    for entry in matches {
        print_entry(entry);
    }
    Ok(())
}

pub fn show(args: &[String]) -> Result<(), io::Error> {
    let id = args.first().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: convo show <id>",
        )
    })?;
    let conversation = storage::load_conversation(id)?;

    let pretty = serde_json::to_string_pretty(&conversation)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    println!("{pretty}");
    Ok(())
}

/// Number of most recent turns included in a resume block.
const RESUME_TAIL_TURNS: usize = 10;

pub fn resume(args: &[String]) -> Result<(), io::Error> {
    let id = args.first().ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "usage: convo resume <id>",
        )
    })?;
    let conversation = storage::load_conversation(id)?;

    println!("## Resuming conversation `{}`", conversation.id);
    println!();
    println!("**When:** {}", conversation.metadata.timestamp);
    println!("**Summary:** {}", conversation.summary);
    if !conversation.keywords.is_empty() {
        println!("**Keywords:** {}", conversation.keywords.join(", "));
    }
    println!();

    let total = conversation.turns.len();
    let start = total.saturating_sub(RESUME_TAIL_TURNS);
    if start > 0 {
        println!("_Earlier {} turn(s) omitted._", start);
        println!();
    }

    println!("### Transcript");
    println!();
    for turn in &conversation.turns[start..] {
        println!("**{}:** {}", turn.role, turn.content);
        println!();
    }

    println!("Continue the conversation from here.");
    Ok(())
}
