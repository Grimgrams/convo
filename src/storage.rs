use crate::model::{Conversation, IndexEntry};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

// Compression format used for an archive on disk.
//
// Format selection:
//   - New conversations are written with CompressionFormat::DEFAULT (zstd).
//   - Append / replace preserves the existing archive's format, so an old
//     gzip archive stays gzip even after appending new turns.
//   - reindex does not recompress; it reads whatever format is on disk.
//   - Both formats coexist transparently; detect() inspects magic bytes.
//
// Backward compatibility:
//   - Old .json.gz archives load, search, and append without modification.
//   - The metadata.compression_used field records each archive's format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompressionFormat {
    Gzip,
    Zstd,
    ZstdDict,
    Brotli,
}

impl CompressionFormat {
    /// Detect the format from the first bytes of a compressed blob.
    ///
    /// Zstd frames compressed with or without a dictionary share the same magic
    /// bytes, so both are reported as `CompressionFormat::Zstd`. The caller
    /// should attempt decompression without a dictionary first, then with one.
    ///
    /// Brotli has no magic bytes and is never returned here; callers fall back
    /// to brotli when nothing else matches.
    pub fn detect(data: &[u8]) -> Option<CompressionFormat> {
        if data.len() >= 2 && data[0] == 0x1f && data[1] == 0x8b {
            return Some(CompressionFormat::Gzip);
        }
        if data.len() >= 4
            && data[0] == 0x28
            && data[1] == 0xb5
            && data[2] == 0x2f
            && data[3] == 0xfd
        {
            return Some(CompressionFormat::Zstd);
        }
        None
    }

    pub fn extension(self) -> &'static str {
        match self {
            CompressionFormat::Gzip => "json.gz",
            CompressionFormat::Zstd | CompressionFormat::ZstdDict => "json.zst",
            CompressionFormat::Brotli => "json.br",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            CompressionFormat::Gzip => "gzip",
            CompressionFormat::Zstd => "zstd",
            CompressionFormat::ZstdDict => "zstd-dict",
            CompressionFormat::Brotli => "brotli",
        }
    }
}

// --- Paths ---

pub fn data_dir() -> Result<PathBuf, io::Error> {
    if let Ok(dir) = std::env::var("CONVO_DIR") {
        if !dir.trim().is_empty() {
            return Ok(PathBuf::from(dir));
        }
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

/// Dictionary file used for zstd dictionary compression.
pub fn dictionary_path(root: &Path) -> PathBuf {
    root.join("dictionary")
}

/// Primary index file: compact JSON, gzip-compressed.
fn index_path(root: &Path) -> PathBuf {
    root.join("index.json.gz")
}

/// Legacy plain-text index, kept for backward compatibility.
fn index_path_plain(root: &Path) -> PathBuf {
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

pub fn conversation_path(root: &Path, id: &str, format: CompressionFormat) -> Result<PathBuf, io::Error> {
    sanitize_id(id)?;
    Ok(conversations_dir(root).join(archive_file_name(id, format)))
}

/// Directory holding solid rollup segments.
pub fn segments_dir(root: &Path) -> PathBuf {
    root.join("segments")
}

/// True when an index entry's file points into a rollup segment.
pub fn is_segment_file(file: &str) -> bool {
    file.starts_with("segments/")
}

/// Archive file name (no directory) for a conversation id.
pub fn archive_file_name(id: &str, format: CompressionFormat) -> String {
    format!("{id}.{}", format.extension())
}

/// Strip a known archive extension from a file name, returning the id.
pub fn archive_id(file_name: &str) -> Option<&str> {
    for extension in [".json.gz", ".json.zst", ".json.br"] {
        if let Some(id) = file_name.strip_suffix(extension) {
            return Some(id);
        }
    }
    None
}

/// Find an existing archive file for an id, trying the legacy gzip extension
/// first, then zstd, then brotli. Returns None if none exists.
pub fn find_conversation_path(root: &Path, id: &str) -> Result<Option<(PathBuf, CompressionFormat)>, io::Error> {
    sanitize_id(id)?;
    for format in [
        CompressionFormat::Gzip,
        CompressionFormat::Zstd,
        CompressionFormat::Brotli,
    ] {
        let path = conversation_path(root, id, format)?;
        if path.exists() {
            return Ok(Some((path, format)));
        }
    }
    Ok(None)
}

// --- Compression ---

/// Compress a conversation into the requested format.
///
/// `dictionary` is optional zstd dictionary data; required for `ZstdDict`.
///
/// Returns (compressed_bytes, original_uncompressed_size, format_used).
pub fn compress_conversation(
    conversation: &Conversation,
    format: CompressionFormat,
    dictionary: Option<&[u8]>,
) -> Result<(Vec<u8>, usize, CompressionFormat), io::Error> {
    let json_bytes = serde_json::to_vec(conversation)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    let original_size = json_bytes.len();

    let compressed = match format {
        CompressionFormat::Gzip => {
            let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
            encoder.write_all(&json_bytes)?;
            encoder.finish()?
        }
        CompressionFormat::Zstd => {
            let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 9)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            encoder.write_all(&json_bytes)?;
            encoder.finish().map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, e)
            })?
        }
        CompressionFormat::ZstdDict => {
            let dict = dictionary.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "zstd-dict format requires a dictionary",
                )
            })?;
            let mut encoder = zstd::stream::write::Encoder::with_dictionary(
                Vec::new(),
                9,
                dict,
            )
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            encoder.write_all(&json_bytes)?;
            encoder.finish().map_err(|e| {
                io::Error::new(io::ErrorKind::InvalidData, e)
            })?
        }
        CompressionFormat::Brotli => brotli_compress(&json_bytes, 11)?,
    };

    Ok((compressed, original_size, format))
}

/// Compress with brotli at the given quality (11 = maximum).
fn brotli_compress(data: &[u8], quality: u32) -> io::Result<Vec<u8>> {
    let mut writer = brotli::CompressorWriter::new(Vec::new(), 4096, quality, 22);
    writer.write_all(data)?;
    writer.flush()?;
    Ok(writer.into_inner())
}

/// One brotli decompression attempt.
fn brotli_decompress(data: &[u8]) -> io::Result<Vec<u8>> {
    let mut decoder = brotli::Decompressor::new(data, 4096);
    let mut buf = Vec::new();
    decoder.read_to_end(&mut buf)?;
    Ok(buf)
}

/// One zstd decompression attempt, optionally with a dictionary.
fn zstd_decompress(data: &[u8], dictionary: Option<&[u8]>) -> io::Result<Vec<u8>> {
    // An empty dictionary is equivalent to no dictionary and keeps the
    // decoder type identical across both cases.
    let mut decoder =
        zstd::stream::read::Decoder::with_dictionary(data, dictionary.unwrap_or(&[]))?;
    let mut buf = Vec::new();
    decoder.read_to_end(&mut buf)?;
    Ok(buf)
}

/// Decompress a conversation archive, auto-detecting the format.
///
/// `dictionary` is optional zstd dictionary data; used if the frame requires it.
///
/// Returns (decompressed_conversation, detected_format).
///
/// Gzip and zstd are recognized by magic bytes; zstd frames are tried without
/// a dictionary first, then with one. Anything else is attempted as brotli,
/// which has no magic bytes of its own.
pub fn decompress_conversation(
    compressed_data: &[u8],
    dictionary: Option<&[u8]>,
) -> Result<(Conversation, CompressionFormat), io::Error> {
    let (decompressed_bytes, actual_format) = match CompressionFormat::detect(compressed_data) {
        Some(CompressionFormat::Gzip) => {
            let mut decoder = GzDecoder::new(compressed_data)?;
            let mut buf = Vec::new();
            decoder.read_to_end(&mut buf)?;
            (buf, CompressionFormat::Gzip)
        }
        // detect() reports zstd-family frames as Zstd (dict and non-dict share
        // magic bytes); try without a dictionary first, then with one.
        Some(CompressionFormat::Zstd) => {
            // Try plain zstd first (handles archives written without a dictionary).
            // The dictionary mismatch error surfaces during read, not at
            // decoder creation, so the whole attempt must be retried.
            match zstd_decompress(compressed_data, None) {
                Ok(buf) => (buf, CompressionFormat::Zstd),
                Err(_) => {
                    // Plain decompression failed; this may be a zstd-dict frame.
                    // Retry with the shared dictionary if available.
                    let dict = dictionary.ok_or_else(|| {
                        io::Error::new(
                            io::ErrorKind::InvalidData,
                            "zstd archive requires a dictionary that is not available",
                        )
                    })?;
                    let buf = zstd_decompress(compressed_data, Some(dict))?;
                    (buf, CompressionFormat::ZstdDict)
                }
            }
        }
        // No known magic: brotli (or garbage, which the decoder rejects).
        _ => (brotli_decompress(compressed_data)?, CompressionFormat::Brotli),
    };

    let conversation = serde_json::from_slice(&decompressed_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    Ok((conversation, actual_format))
}

/// Try loading a conversation by id, returning None if it does not exist.
///
/// Standalone archives are checked first; conversations rolled up into a
/// segment are found through the index.
///
/// `dictionary` is optional zstd dictionary data used for decompression.
pub fn try_load_conversation(
    id: &str,
    dictionary: Option<&[u8]>,
) -> Result<Option<(Conversation, CompressionFormat)>, io::Error> {
    let root = data_dir()?;
    if let Some((path, _format)) = find_conversation_path(&root, id)? {
        let compressed = fs::read(&path)?;
        return decompress_conversation(&compressed, dictionary).map(Some);
    }

    // Maybe the conversation lives inside a rollup segment.
    let index = load_index(&root)?;
    match index
        .iter()
        .find(|entry| entry.id == id && is_segment_file(&entry.file))
    {
        Some(entry) => load_from_segment(&root, entry, dictionary).map(Some),
        None => Ok(None),
    }
}

/// Load a conversation named by an index entry, without touching index.json.
///
/// Use this in loops that already hold the index (for example search).
pub fn load_entry_conversation(
    root: &Path,
    entry: &IndexEntry,
    dictionary: Option<&[u8]>,
) -> Result<(Conversation, CompressionFormat), io::Error> {
    if is_segment_file(&entry.file) {
        return load_from_segment(root, entry, dictionary);
    }

    let path = conversations_dir(root).join(&entry.file);
    let compressed = match fs::read(&path) {
        Ok(compressed) => compressed,
        // The index may name an old extension after a manual rewrite; fall
        // back to whatever archive exists for this id.
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let (fallback, _fmt) = find_conversation_path(root, &entry.id)?.ok_or(e)?;
            fs::read(fallback)?
        }
        Err(e) => return Err(e),
    };
    decompress_conversation(&compressed, dictionary)
}

/// Load a conversation from a rollup segment by finding it by id.
fn load_from_segment(
    root: &Path,
    entry: &IndexEntry,
    dictionary: Option<&[u8]>,
) -> Result<(Conversation, CompressionFormat), io::Error> {
    let path = root.join(&entry.file);
    let compressed = fs::read(&path)?;
    let (raw, format) = decompress_segment(&compressed, dictionary)?;

    for line in raw.split(|byte| *byte == b'\n') {
        if line.is_empty() {
            continue;
        }
        let conversation: Conversation = serde_json::from_slice(line)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        if conversation.id == entry.id {
            return Ok((conversation, format));
        }
    }

    Err(io::Error::new(
        io::ErrorKind::NotFound,
        format!("conversation {} not found in segment {}", entry.id, entry.file),
    ))
}

/// Decompress a segment frame, trying without then with the dictionary.
pub fn decompress_segment(
    compressed: &[u8],
    dictionary: Option<&[u8]>,
) -> Result<(Vec<u8>, CompressionFormat), io::Error> {
    match zstd_decompress(compressed, None) {
        Ok(raw) => Ok((raw, CompressionFormat::Zstd)),
        Err(_) => {
            let dict = dictionary.ok_or_else(|| {
                io::Error::new(
                    io::ErrorKind::InvalidData,
                    "segment requires a dictionary that is not available",
                )
            })?;
            let raw = zstd_decompress(compressed, Some(dict))?;
            Ok((raw, CompressionFormat::ZstdDict))
        }
    }
}

/// Compress conversations into a solid segment frame: one JSON document per
/// line, all in a single zstd frame so cross-conversation redundancy is shared.
///
/// Returns (compressed_bytes, uncompressed_jsonl_size).
pub fn compress_segment(
    conversations: &[Conversation],
    dictionary: Option<&[u8]>,
) -> Result<(Vec<u8>, usize), io::Error> {
    let mut raw = Vec::new();
    for conversation in conversations {
        serde_json::to_writer(&mut raw, conversation)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        raw.push(b'\n');
    }

    let mut encoder = zstd::stream::write::Encoder::with_dictionary(
        Vec::new(),
        19,
        dictionary.unwrap_or(&[]),
    )
    .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    encoder.write_all(&raw)?;
    let compressed = encoder
        .finish()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    Ok((compressed, raw.len()))
}

/// Load a conversation by id.
///
/// `dictionary` is optional zstd dictionary data used for decompression.
pub fn load_conversation(
    id: &str,
    dictionary: Option<&[u8]>,
) -> Result<(Conversation, CompressionFormat), io::Error> {
    try_load_conversation(id, dictionary)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("conversation {id} not found"),
        )
    })
}

/// Load the zstd dictionary from `$CONVO_DIR/dictionary`, if it exists.
pub fn load_dictionary(root: &Path) -> Result<Option<Vec<u8>>, io::Error> {
    let path = dictionary_path(root);
    match fs::read(&path) {
        Ok(data) => Ok(Some(data)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

/// Minimum number of archives before dictionary training is attempted.
pub const MIN_DICTIONARY_SAMPLES: usize = 8;

/// Train a zstd dictionary from the raw JSON of all existing archives.
///
/// Returns the dictionary bytes (max `max_size` bytes).
pub fn train_dictionary(root: &Path, max_size: usize) -> Result<Vec<u8>, io::Error> {
    let dir = conversations_dir(root);
    let mut samples: Vec<Vec<u8>> = Vec::new();
    // Existing archives may have been written with a dictionary; use it if
    // present so they can be decompressed while gathering samples.
    let existing_dictionary = load_dictionary(root)?;

    match fs::read_dir(&dir) {
        Ok(read_dir) => {
            for item in read_dir.flatten() {
                let path = item.path();
                let file_name = match path.file_name().and_then(|name| name.to_str()) {
                    Some(name) => name,
                    None => continue,
                };
                let id = match archive_id(file_name) {
                    Some(id) => id,
                    None => continue,
                };

                match try_load_conversation(id, existing_dictionary.as_deref()) {
                    Ok(Some((conversation, _fmt))) => {
                        let raw = serde_json::to_vec(&conversation)
                            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
                        samples.push(raw);
                    }
                    Ok(None) => continue,
                    Err(_) => continue,
                }
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    }

    if samples.is_empty() {
        return Ok(Vec::new());
    }

    // The zstd trainer is unreliable on tiny corpora (it fails with
    // "Src size is incorrect" below roughly 8 samples), so wait until the
    // corpus is meaningful before training.
    if samples.len() < MIN_DICTIONARY_SAMPLES {
        return Ok(Vec::new());
    }

    // zstd training fails when the dictionary is larger than the sample data,
    // so shrink it for small corpora. 16 KiB is plenty for thousands of turns.
    let total: usize = samples.iter().map(Vec::len).sum();
    let effective_size = max_size.min(total / 2).max(256);
    if total < effective_size {
        return Ok(Vec::new());
    }

    zstd::dict::from_samples(&samples, effective_size)
}

// --- Atomic writes & index ---

/// Write the index as gzip-compressed compact JSON to `index.json.gz`.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), io::Error> {
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

/// Load the index, preferring `index.json.gz` and falling back to legacy
/// plain `index.json` for backward compatibility.
pub fn load_index(root: &Path) -> Result<Vec<IndexEntry>, io::Error> {
    let gz_path = index_path(root);
    let plain_path = index_path_plain(root);

    // Prefer the compressed index; fall back to the legacy plain index.
    if gz_path.exists() {
        let compressed = fs::read(&gz_path)?;
        let mut decoder = GzDecoder::new(&compressed[..])?;
        let mut decompressed = Vec::new();
        decoder.read_to_end(&mut decompressed)?;
        return serde_json::from_slice(&decompressed)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e));
    }

    match fs::read(&plain_path) {
        Ok(bytes) => serde_json::from_slice(&bytes)
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e),
    }
}

/// Save the index as gzip-compressed compact JSON to `index.json.gz`.
pub fn save_index(root: &Path, entries: &[IndexEntry]) -> Result<(), io::Error> {
    fs::create_dir_all(root)?;
    let bytes = serde_json::to_vec(entries)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
    encoder.write_all(&bytes)?;
    let compressed = encoder.finish()?;

    atomic_write(&index_path(root), &compressed)?;
    Ok(())
}

// --- Search index ---

/// Current on-disk search index format version.
pub const SEARCH_INDEX_VERSION: u32 = 1;

/// Per-conversation token sets, used to prune archives before decompressing
/// them during search. Tokens are lowercase maximal alphanumeric runs.
#[derive(Serialize, Deserialize, Debug, Default)]
pub struct SearchIndex {
    #[serde(default)]
    pub version: u32,
    /// Fingerprint of the main index this was built from, so a stale search
    /// index (for example after an interrupted save) is never trusted.
    #[serde(default)]
    pub fingerprint: u64,
    /// conversation id -> sorted unique tokens
    #[serde(default)]
    pub conversations: BTreeMap<String, Vec<String>>,
}

/// FNV-1a fingerprint of the metadata that changes when an archive changes.
pub fn index_fingerprint(entries: &[IndexEntry]) -> u64 {
    const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
    const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;

    let mut sorted: Vec<&IndexEntry> = entries.iter().collect();
    sorted.sort_by(|a, b| a.id.cmp(&b.id));

    let mut hash = FNV_OFFSET;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(FNV_PRIME);
        }
        hash ^= 0xff;
        hash = hash.wrapping_mul(FNV_PRIME);
    };
    for entry in sorted {
        feed(entry.id.as_bytes());
        feed(entry.timestamp.as_bytes());
        feed(entry.updated_at.as_deref().unwrap_or("").as_bytes());
        feed(entry.total_turns.to_string().as_bytes());
        feed(entry.compressed_size_bytes.to_string().as_bytes());
    }
    hash
}

pub fn search_index_path(root: &Path) -> PathBuf {
    root.join("search-index.json.zst")
}

/// Split text into lowercase maximal alphanumeric runs.
pub fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|token| !token.is_empty())
        .map(|token| token.to_lowercase())
        .collect()
}

/// Every token a conversation can match against: id, summary, keywords and
/// turn contents (the same haystack `search` scans).
pub fn conversation_tokens(conversation: &Conversation) -> Vec<String> {
    let mut tokens = BTreeSet::new();
    tokens.extend(tokenize(&conversation.id));
    tokens.extend(tokenize(&conversation.summary));
    for keyword in &conversation.keywords {
        tokens.extend(tokenize(keyword));
    }
    for turn in &conversation.turns {
        tokens.extend(tokenize(&turn.content));
    }
    tokens.into_iter().collect()
}

pub fn load_search_index(root: &Path) -> Result<Option<SearchIndex>, io::Error> {
    match fs::read(search_index_path(root)) {
        Ok(bytes) => {
            let raw = zstd_decompress(&bytes, None)?;
            let index = serde_json::from_slice(&raw)
                .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
            Ok(Some(index))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

pub fn save_search_index(root: &Path, index: &SearchIndex) -> Result<(), io::Error> {
    fs::create_dir_all(root)?;
    let raw = serde_json::to_vec(index)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    let mut encoder = zstd::stream::write::Encoder::new(Vec::new(), 9)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
    encoder.write_all(&raw)?;
    let compressed = encoder
        .finish()
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    atomic_write(&search_index_path(root), &compressed)?;
    Ok(())
}

/// Candidate conversation ids for a query, or None when the search index
/// cannot be trusted to be exact (missing, stale, or the query uses characters
/// outside the token alphabet). A correct implementation must never prune a
/// conversation that the full scan would match.
///
/// Terms are matched as substrings of tokens, mirroring `search`'s substring
/// semantics: for ASCII alphanumeric terms, any occurrence in the haystack lies
/// inside a single token.
pub fn search_candidates(
    search_index: &SearchIndex,
    entries: &[IndexEntry],
    terms: &[String],
) -> Option<BTreeSet<String>> {
    if search_index.version != SEARCH_INDEX_VERSION {
        return None;
    }
    // A term with non-alphanumeric characters could span token boundaries, so
    // the token index cannot prove a miss.
    if !terms
        .iter()
        .all(|term| term.chars().all(|c| c.is_ascii_alphanumeric()))
    {
        return None;
    }
    // The index must describe exactly the archives in the main index, and
    // must have been built from the current version of them.
    let entry_ids: BTreeSet<&String> = entries.iter().map(|entry| &entry.id).collect();
    let indexed_ids: BTreeSet<&String> = search_index.conversations.keys().collect();
    if entry_ids != indexed_ids {
        return None;
    }
    if search_index.fingerprint != index_fingerprint(entries) {
        return None;
    }

    let mut candidates: Option<BTreeSet<String>> = None;
    for term in terms {
        let matching: BTreeSet<String> = search_index
            .conversations
            .iter()
            .filter(|(_, tokens)| tokens.iter().any(|token| token.contains(term.as_str())))
            .map(|(id, _)| id.clone())
            .collect();
        candidates = Some(match candidates {
            Some(existing) => existing.intersection(&matching).cloned().collect(),
            None => matching,
        });
    }
    candidates
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_safe_ids() {
        for id in ["conv_001", "conv-2026-12-15", "a.b_c"] {
            assert!(sanitize_id(id).is_ok(), "{id}");
        }
    }

    #[test]
    fn rejects_path_like_ids() {
        for id in ["", ".", "..", "../x", "a/b", "a b"] {
            assert!(sanitize_id(id).is_err(), "{id}");
        }
    }

    #[test]
    fn builds_archive_path() {
        let path = conversation_path(
            Path::new("/tmp/convo"),
            "conv_001",
            CompressionFormat::Gzip,
        )
        .unwrap();
        assert_eq!(path, Path::new("/tmp/convo/conversations/conv_001.json.gz"));

        let zst_path = conversation_path(
            Path::new("/tmp/convo"),
            "conv_001",
            CompressionFormat::Zstd,
        )
        .unwrap();
        assert_eq!(zst_path, Path::new("/tmp/convo/conversations/conv_001.json.zst"));
    }

    #[test]
    fn detects_compression_format() {
        assert_eq!(
            CompressionFormat::detect(&[0x1f, 0x8b]),
            Some(CompressionFormat::Gzip)
        );
        assert_eq!(
            CompressionFormat::detect(&[0x28, 0xb5, 0x2f, 0xfd]),
            Some(CompressionFormat::Zstd)
        );
        assert_eq!(CompressionFormat::detect(&[0x00, 0x00]), None);
    }

    fn sample_conversation() -> Conversation {
        Conversation {
            id: "conv_dict_test".to_string(),
            metadata: crate::model::ConversationMetadata {
                timestamp: "2026-12-15T22:00:00Z".to_string(),
                updated_at: None,
                total_turns: 2,
                original_size_bytes: 0,
                compression_used: String::new(),
            },
            turns: vec![
                crate::model::Turn {
                    role: "user".to_string(),
                    content: "How does dictionary compression work for conversation archives?"
                        .to_string(),
                },
                crate::model::Turn {
                    role: "assistant".to_string(),
                    content: "A trained dictionary seeds the compression window with common \
                              sequences so small archives compress better."
                        .to_string(),
                },
            ],
            summary: "Discussion of dictionary compression.".to_string(),
            keywords: vec!["compression".to_string(), "dictionary".to_string()],
        }
    }

    #[test]
    fn trains_a_dictionary_from_samples() {
        let samples: Vec<Vec<u8>> = (0..40)
            .map(|i| {
                format!(
                    r#"{{"id":"conv_{i}","turns":[{{"role":"user","content":"common boilerplate number {i} about compression dictionaries"}}]}}"#
                )
                .into_bytes()
            })
            .collect();
        let dict = zstd::dict::from_samples(&samples, 1024).expect("dictionary training");
        assert!(!dict.is_empty());
    }

    #[test]
    fn dictionary_roundtrip_and_fallback() {
        let samples: Vec<Vec<u8>> = (0..40)
            .map(|i| {
                format!(
                    r#"{{"id":"conv_{i}","turns":[{{"role":"user","content":"common boilerplate number {i} about compression dictionaries"}}]}}"#
                )
                .into_bytes()
            })
            .collect();
        let dict = zstd::dict::from_samples(&samples, 1024).expect("dictionary training");

        let conversation = sample_conversation();
        let (compressed, original_size, format) =
            compress_conversation(&conversation, CompressionFormat::ZstdDict, Some(&dict))
                .expect("compress");
        assert_eq!(format, CompressionFormat::ZstdDict);
        assert!(original_size > 0);

        let (loaded, detected) =
            decompress_conversation(&compressed, Some(&dict)).expect("decompress");
        assert_eq!(detected, CompressionFormat::ZstdDict);
        assert_eq!(loaded.id, conversation.id);
        assert_eq!(loaded.turns, conversation.turns);

        // A dictionary-compressed frame must not silently decode without the
        // dictionary; it should fail instead of returning garbage.
        assert!(decompress_conversation(&compressed, None).is_err());
    }

    #[test]
    fn plain_zstd_still_decodes_when_dictionary_is_available() {
        let conversation = sample_conversation();
        let (compressed, _, _) =
            compress_conversation(&conversation, CompressionFormat::Zstd, None)
                .expect("compress");
        let (loaded, detected) = decompress_conversation(&compressed, Some(b"unused-dictionary"))
            .expect("decompress");
        assert_eq!(detected, CompressionFormat::Zstd);
        assert_eq!(loaded.turns, conversation.turns);
    }

    #[test]
    fn brotli_roundtrip() {
        let conversation = sample_conversation();
        let (compressed, _, format) =
            compress_conversation(&conversation, CompressionFormat::Brotli, None)
                .expect("compress");
        assert_eq!(format, CompressionFormat::Brotli);

        // Brotli has no magic bytes; decompression falls back to it.
        let (loaded, detected) =
            decompress_conversation(&compressed, None).expect("decompress");
        assert_eq!(detected, CompressionFormat::Brotli);
        assert_eq!(loaded.turns, conversation.turns);
    }

    #[test]
    fn archive_id_strips_every_known_extension() {
        assert_eq!(archive_id("conv_a.json.gz"), Some("conv_a"));
        assert_eq!(archive_id("conv_a.json.zst"), Some("conv_a"));
        assert_eq!(archive_id("conv_a.json.br"), Some("conv_a"));
        assert_eq!(archive_id("conv_a.txt"), None);
    }

    fn sample_entry(id: &str) -> IndexEntry {
        IndexEntry {
            id: id.to_string(),
            timestamp: "2026-12-15T22:00:00Z".to_string(),
            updated_at: None,
            total_turns: 2,
            summary: format!("summary for {id}"),
            keywords: vec!["search".to_string()],
            file: format!("{id}.json.zst"),
            original_size_bytes: 100,
            compressed_size_bytes: 50,
        }
    }

    fn sample_search_index(entries: &[IndexEntry]) -> SearchIndex {
        let mut conversations = BTreeMap::new();
        for entry in entries {
            conversations.insert(
                entry.id.clone(),
                tokenize(&format!("{} {} {}", entry.id, entry.summary, "compression archive")),
            );
        }
        SearchIndex {
            version: SEARCH_INDEX_VERSION,
            fingerprint: index_fingerprint(entries),
            conversations,
        }
    }

    #[test]
    fn tokenizes_lowercase_alphanumeric_runs() {
        assert_eq!(
            tokenize("Gzip-6: 2,477 bytes (40.7% of original)"),
            vec!["gzip", "6", "2", "477", "bytes", "40", "7", "of", "original"]
        );
    }

    #[test]
    fn conversation_tokens_cover_the_search_haystack() {
        let tokens = conversation_tokens(&sample_conversation());
        for expected in ["conv", "dict", "test", "compression", "dictionary", "archives"] {
            assert!(tokens.contains(&expected.to_string()), "missing {expected}");
        }
    }

    #[test]
    fn search_candidates_prunes_by_token_substring() {
        let entries = vec![sample_entry("conv_alpha"), sample_entry("conv_beta")];
        let search_index = sample_search_index(&entries);

        // "compress" is a substring of the token "compression" in both.
        let both = search_candidates(
            &search_index,
            &entries,
            &["compress".to_string()],
        )
        .expect("candidates");
        assert_eq!(both.len(), 2);

        // "alpha" only appears in conv_alpha's id.
        let alpha =
            search_candidates(&search_index, &entries, &["alpha".to_string()]).expect("candidates");
        assert_eq!(alpha.into_iter().collect::<Vec<_>>(), vec!["conv_alpha"]);

        // Multiple terms intersect.
        let none = search_candidates(
            &search_index,
            &entries,
            &["alpha".to_string(), "beta".to_string()],
        )
        .expect("candidates");
        assert!(none.is_empty());
    }

    #[test]
    fn search_candidates_fall_back_when_unprovable() {
        let entries = vec![sample_entry("conv_alpha"), sample_entry("conv_beta")];
        let search_index = sample_search_index(&entries);

        // A term with punctuation could span token boundaries.
        assert!(search_candidates(&search_index, &entries, &["a/b".to_string()]).is_none());

        // A stale fingerprint means the token sets may not match the archives.
        let mut stale = sample_search_index(&entries);
        stale.fingerprint = 0;
        assert!(search_candidates(&stale, &entries, &["alpha".to_string()]).is_none());

        // A conversation missing from the search index means it cannot be trusted.
        let mut missing = sample_search_index(&entries);
        missing.conversations.remove("conv_beta");
        assert!(search_candidates(&missing, &entries, &["alpha".to_string()]).is_none());

        // An unknown version is ignored.
        let mut old = sample_search_index(&entries);
        old.version = 0;
        assert!(search_candidates(&old, &entries, &["alpha".to_string()]).is_none());
    }
}
