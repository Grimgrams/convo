use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, PartialEq)]
pub struct Turn {
    pub role: String,
    pub content: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct ConversationMetadata {
    pub timestamp: String,
    #[serde(default)]
    pub total_turns: usize,
    #[serde(default)]
    pub original_size_bytes: usize,
    #[serde(default)]
    pub compression_used: String,
}

#[derive(Serialize, Deserialize, Debug)]
pub struct Conversation {
    pub id: String,
    pub metadata: ConversationMetadata,
    pub turns: Vec<Turn>,
    pub summary: String,
    #[serde(default)]
    pub keywords: Vec<String>,
}

/// Lightweight record kept in index.json so `list` and `search` never
/// have to decompress a conversation.
#[derive(Serialize, Deserialize, Debug)]
pub struct IndexEntry {
    pub id: String,
    pub timestamp: String,
    pub total_turns: usize,
    pub summary: String,
    pub keywords: Vec<String>,
    pub file: String,
    pub original_size_bytes: usize,
    pub compressed_size_bytes: usize,
}
