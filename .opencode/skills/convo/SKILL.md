---
name: Conversation Archive
description: Save, update, search, and resume past chat conversations with the convo CLI (gzip + JSON archive under ~/.convo). Use when the user asks to archive or export the current chat, update a stored conversation, or find and resume an earlier session.
---

# Conversation Archive

Archive a chat as one gzip-compressed JSON file, indexed for fast recall. You author the conversation JSON; the CLI validates, compresses, names, and indexes it. Never write `.gz` bytes or edit `index.json` by hand.

## Tool

Command: `convo` (on PATH). If it is not installed, install it from a checkout of the convo repository:

```sh
cargo install --path .
# or, manually:
cargo build --release
cp target/release/convo ~/.local/bin/
```

Storage root: `~/.convo/` (override with `CONVO_DIR=/path`):
- `conversations/<id>.json.gz` — one conversation per file
- `index.json` — metadata used by `list` and `search`

## Conversation JSON

```json
{
  "id": "conv_2026-12-15_example",
  "metadata": { "timestamp": "2026-12-15T21:00:00Z" },
  "turns": [
    { "role": "user", "content": "..." },
    { "role": "assistant", "content": "..." }
  ],
  "summary": "One-paragraph recall summary.",
  "keywords": ["topic", "project"]
}
```

- `id`: required; letters, digits, `-`, `_`, `.` only.
- `metadata.timestamp`: required; ISO 8601 UTC.
- `total_turns`, `original_size_bytes`, `compression_used`: omit; the CLI fills them in.
- `keywords`: optional.
- User turns verbatim; assistant turns condensed to the substantive answer. Leave out tool calls, diffs, and intermediate chatter unless the user asks for a verbatim record.

## Commands

| Task | Command |
| --- | --- |
| Save new (full JSON) | `convo save --input <file.json>` |
| Append only new turns | `convo save --append --input <file.json>` |
| List | `convo list` |
| Search | `convo search <query>` |
| Full JSON | `convo show <id>` |
| Resume block | `convo resume <id>` |

`save` also reads JSON from stdin if `--input` is omitted.

Append semantics:
- Appends only turns not already stored; boundary duplicates (largest stored-tail / incoming-head overlap) are skipped and reported.
- Empty `summary` keeps the stored summary; empty `keywords` keeps the stored keywords.
- A missing id creates the conversation.

## Workflows

### Archive the current session

1. Build the JSON: id like `conv_YYYY-MM-DD_<slug>`, current UTC timestamp, turns, summary, keywords.
2. If the session was archived earlier, send only the turns added since then and use `--append`.
3. Run the save, then `list` to confirm the turn count and summary. Report the archive path and sizes.

### Recall and resume

1. `search <topic>` — case-insensitive over id, summary, keywords.
2. `show <id>` for the full transcript, or `resume <id>` for a compact block with summary, keywords, and the last 10 turns.
3. To continue in a new chat, paste the `resume` output as context.

## Rules

- No manual gzip or index edits; always use the CLI.
- Full replacement: plain `save` with the same id.
- The archive is for recall, not auditing — condensed assistant turns are intended.
- Only run `gzip -t` on the archive if corruption is suspected.
