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
}

impl CompressionFormat {
    /// Default format for newly written archives.
    pub const DEFAULT: CompressionFormat = CompressionFormat::Zstd;

    /// Detect the format from the first bytes of a compressed blob.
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
            CompressionFormat::Zstd => "json.zst",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            CompressionFormat::Gzip => "gzip",
            CompressionFormat::Zstd => "zstd",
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
/// Returns (compressed_bytes, original_uncompressed_size, format_used).
pub fn compress_conversation(
    conversation: &Conversation,
    format: CompressionFormat,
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
    };

    Ok((compressed, original_size, format))
}

/// Decompress a conversation archive, auto-detecting the format from magic bytes.
///
/// Returns (decompressed_conversation, detected_format).
pub fn decompress_conversation(compressed_data: &[u8]) -> Result<(Conversation, CompressionFormat), io::Error> {
    let format = CompressionFormat::detect(compressed_data)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "unrecognized archive format"))?;

    let decompressed_bytes = match format {
        CompressionFormat::Gzip => {
            let mut decoder = GzDecoder::new(compressed_data)?;
            let mut buf = Vec::new();
            decoder.read_to_end(&mut buf)?;
            buf
        }
        CompressionFormat::Zstd => {
            let mut decoder = zstd::stream::read::Decoder::new(compressed_data)?;
            let mut buf = Vec::new();
            decoder.read_to_end(&mut buf)?;
            buf
        }
    };

    let conversation = serde_json::from_slice(&decompressed_bytes)
        .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;

    Ok((conversation, format))
}

pub fn try_load_conversation(id: &str) -> Result<Option<(Conversation, CompressionFormat)>, io::Error> {
    let root = data_dir()?;
    let Some((path, _format)) = find_conversation_path(&root, id)? else {
        return Ok(None);
    };
    let compressed = fs::read(&path)?;
    decompress_conversation(&compressed).map(Some)
}

pub fn load_conversation(id: &str) -> Result<(Conversation, CompressionFormat), io::Error> {
    try_load_conversation(id)?.ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            format!("conversation {id} not found"),
        )
    })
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
}
