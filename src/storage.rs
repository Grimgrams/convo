use crate::model::{Conversation, IndexEntry};
use flate2::read::GzDecoder;
use flate2::write::GzEncoder;
use flate2::Compression;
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
}

impl CompressionFormat {
    /// Default format for newly written archives: zstd with dictionary if one
    /// exists, otherwise plain zstd.
    pub fn default_for_dictionary(dictionary: Option<&[u8]>) -> CompressionFormat {
        if dictionary.is_some() {
            CompressionFormat::ZstdDict
        } else {
            CompressionFormat::Zstd
        }
    }

    /// Detect the format from the first bytes of a compressed blob.
    ///
    /// Zstd frames compressed with or without a dictionary share the same magic
    /// bytes, so both are reported as `CompressionFormat::Zstd`. The caller
    /// should attempt decompression without a dictionary first, then with one.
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
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            CompressionFormat::Gzip => "gzip",
            CompressionFormat::Zstd => "zstd",
            CompressionFormat::ZstdDict => "zstd-dict",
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
    Ok(conversations_dir(root).join(format!("{id}.{}", format.extension())))
}

/// Find an existing archive file for an id, trying the legacy gzip extension
/// first, then the current zstd extension. Returns None if neither exists.
pub fn find_conversation_path(root: &Path, id: &str) -> Result<Option<(PathBuf, CompressionFormat)>, io::Error> {
    sanitize_id(id)?;
    let gz_path = conversation_path(root, id, CompressionFormat::Gzip)?;
    if gz_path.exists() {
        return Ok(Some((gz_path, CompressionFormat::Gzip)));
    }
    let zst_path = conversation_path(root, id, CompressionFormat::Zstd)?;
    if zst_path.exists() {
        return Ok(Some((zst_path, CompressionFormat::Zstd)));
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
    };

    Ok((compressed, original_size, format))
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

/// Decompress a conversation archive, auto-detecting the format from magic bytes.
///
/// `dictionary` is optional zstd dictionary data; used if the frame requires it.
///
/// Returns (decompressed_conversation, detected_format).
///
/// Decompression strategy for zstd frames: try without a dictionary first
/// (handles old plain-zstd archives), then with a dictionary (handles
/// zstd-dict archives). Gzip frames are always decompressed without a dictionary.
pub fn decompress_conversation(
    compressed_data: &[u8],
    dictionary: Option<&[u8]>,
) -> Result<(Conversation, CompressionFormat), io::Error> {
    let format = CompressionFormat::detect(compressed_data)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unrecognized archive format"))?;

    let (decompressed_bytes, actual_format) = match format {
        CompressionFormat::Gzip => {
            let mut decoder = GzDecoder::new(compressed_data)?;
            let mut buf = Vec::new();
            decoder.read_to_end(&mut buf)?;
            (buf, CompressionFormat::Gzip)
        }
        // detect() reports zstd-family frames as Zstd (dict and non-dict share
        // magic bytes); try without a dictionary first, then with one.
        CompressionFormat::Zstd | CompressionFormat::ZstdDict => {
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
    };

    let conversation = serde_json::from_slice(&decompressed_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    Ok((conversation, actual_format))
}

/// Try loading a conversation by id, returning None if it does not exist.
///
/// `dictionary` is optional zstd dictionary data used for decompression.
pub fn try_load_conversation(
    id: &str,
    dictionary: Option<&[u8]>,
) -> Result<Option<(Conversation, CompressionFormat)>, io::Error> {
    let root = data_dir()?;
    let Some((path, _format)) = find_conversation_path(&root, id)? else {
        return Ok(None);
    };
    let compressed = fs::read(&path)?;
    decompress_conversation(&compressed, dictionary).map(Some)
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
                    Some(name)
                        if name.ends_with(".json.gz") || name.ends_with(".json.zst") =>
                    {
                        name
                    }
                    _ => continue,
                };
                let id = file_name
                    .trim_end_matches(".json.gz")
                    .trim_end_matches(".json.zst");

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
}
