use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, PartialEq, Clone)]
#[serde(deny_unknown_fields)]
pub struct Turn {
    pub role: String,
    pub content: String,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct ConversationMetadata {
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    #[serde(default)]
    pub total_turns: usize,
    #[serde(default)]
    pub original_size_bytes: usize,
    #[serde(default)]
    pub compression_used: String,
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Conversation {
    pub id: String,
    pub metadata: ConversationMetadata,
    pub turns: Vec<Turn>,
    pub summary: String,
    #[serde(default)]
    pub keywords: Vec<String>,
}

/// Lightweight record kept in index.json so `list` and `search` never
/// have to decompress a conversation just to read its metadata.
#[derive(Serialize, Deserialize, Debug, Clone)]
pub struct IndexEntry {
    pub id: String,
    pub timestamp: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
    pub total_turns: usize,
    pub summary: String,
    pub keywords: Vec<String>,
    pub file: String,
    pub original_size_bytes: usize,
    pub compressed_size_bytes: usize,
}

impl IndexEntry {
    /// Last activity: the append time when present, otherwise creation time.
    pub fn activity_timestamp(&self) -> &str {
        self.updated_at.as_deref().unwrap_or(&self.timestamp)
    }
}
