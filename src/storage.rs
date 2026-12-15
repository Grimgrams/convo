use crate::model::{Conversation, IndexEntry};
use flate2::write::GzEncoder;
use flate2::Compression;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

// --- Paths ---

pub fn data_dir() -> Result<PathBuf, io::Error> {
    if let Ok(dir) = std::env::var("CONVO_DIR") {
        return Ok(PathBuf::from(dir));
    }
    let home = std::env::var("HOME").map_err(|_| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "HOME is not set; set CONVO_DIR instead",
        )
    })?;
    Ok(PathBuf::from(home).join(".convo"))
}

pub fn conversations_dir(root: &Path) -> PathBuf {
    root.join("conversations")
}

fn index_path(root: &Path) -> PathBuf {
    root.join("index.json")
}

pub fn sanitize_id(id: &str) -> Result<(), io::Error> {
    let valid = !id.is_empty()
        && id != "."
        && id != ".."
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    if valid {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid conversation id {id:?}: use letters, digits, '-', '_' or '.'"),
        ))
    }
}

// --- Compression ---

pub fn compress_conversation(conversation: &Conversation) -> Result<(Vec<u8>, usize), io::Error> {
    let json_bytes = serde_json::to_vec(conversation)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let original_size = json_bytes.len();

    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&json_bytes)?;
    let compressed = encoder.finish()?;

    Ok((compressed, original_size))
}

pub fn decompress_conversation(compressed_data: &[u8]) -> Result<Conversation, io::Error> {
    let mut decoder = flate2::read::GzDecoder::new(compressed_data)?;
    let mut decompressed_bytes = Vec::new();
    decoder.read_to_end(&mut decompressed_bytes)?;

    serde_json::from_slice(&decompressed_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}

fn conversation_path(id: &str) -> Result<PathBuf, io::Error> {
    sanitize_id(id)?;
    let root = data_dir()?;
    Ok(conversations_dir(&root).join(format!("{id}.json.gz")))
}

pub fn try_load_conversation(id: &str) -> Result<Option<Conversation>, io::Error> {
    let path = conversation_path(id)?;
    match fs::read(&path) {
        Ok(compressed) => decompress_conversation(&compressed).map(Some),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn load_conversation(id: &str) -> Result<Conversation, io::Error> {
    try_load_conversation(id)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("conversation {id} not found"),
        )
    })
}

// --- Atomic writes & index ---

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), io::Error> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn load_index(root: &Path) -> Result<Vec<IndexEntry>, io::Error> {
    match fs::read(index_path(root)) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

pub fn save_index(root: &Path, entries: &[IndexEntry]) -> Result<(), io::Error> {
    fs::create_dir_all(root)?;
    let bytes = serde_json::to_vec_pretty(entries)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    atomic_write(&index_path(root), &bytes)
}
