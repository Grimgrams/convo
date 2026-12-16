---
name: Conversation Archive
description: Save, update, search, and resume past chat conversations with the convo CLI (gzip + JSON archive under ~/.convo). Use when the user asks to remember, archive, recall, or resume a conversation, or when you need context from an earlier session.
---

# Conversation Archive

`convo` is conversation memory for LLM agents. It stores each chat as one
gzip-compressed JSON file plus a metadata index. You author the conversation
JSON; the CLI validates it, compresses it, names it, and updates the index.
Never write `.gz` bytes or edit `index.json` by hand.

## Tool

Command: `convo` (on PATH). If it is not installed, install it from a checkout
of the convo repository:

```sh
cargo install --path .
# or, manually:
cargo build --release
cp target/release/convo ~/.local/bin/
```

Storage root: `~/.convo/` (override with `CONVO_DIR=/path`):
- `conversations/<id>.json.gz` — one conversation per file
- `index.json` — metadata used by `list` and `search`

## Agent behaviour

- Search the archive before asking the user to repeat prior context. Use
  concrete nouns and project names from the prompt as search terms.
- Save or append when the user says to remember something, when work is
  declared done, or when the session is clearly wrapping up. Do not ask for
  permission unless the content is sensitive.
- If a session is already archived, append only the turns added since the last
  save. Boundary duplicates are skipped automatically.
- Prefer `--json` when you need to parse a result. Prefer text output when you
  are reading it directly.
- Treat `resume` as a bounded context block, not a full transcript.

## Conversation JSON

Run `convo schema` for the exact schema. A minimal input:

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

- `id`: required; letters, digits, `-`, `_`, `.` only. Use
  `conv_YYYY-MM-DD_<slug>`.
- `metadata.timestamp`: required; ISO 8601 UTC. On append, the stored original
  timestamp is preserved and the incoming timestamp becomes `updated_at`.
- `turns`: required; at least one turn for a new or replaced conversation.
  Roles must be `user` or `assistant`. Roles are normalised to lowercase.
- `summary`: required for a new or replaced conversation. On append, an empty
  summary keeps the stored one. Write what a future agent needs: goal,
  decisions, work state, open threads.
- `keywords`: optional. On append, an empty list keeps the stored keywords.
- `total_turns`, `original_size_bytes`, `compression_used`, `updated_at`: omit;
  the CLI fills them in.

Keep user turns verbatim. Condense assistant turns to their substantive
answers. Omit tool calls, diffs, and intermediate chatter unless the user asks
for a verbatim record.

## Commands

| Task | Command |
| --- | --- |
| Input schema | `convo schema [--compact]` |
| Save new | `convo save --input <file.json>` |
| Append new turns | `convo save --append --input <file.json>` |
| Replace deliberately | `convo save --replace --input <file.json>` |
| List recent | `convo list [--limit N\|--all] [--json]` |
| Search content | `convo search <terms...> [--limit N] [--snippets N] [--metadata-only] [--json]` |
| Full JSON | `convo show <id> [--compact]` |
| Resume context | `convo resume <id> [--last N\|--all] [--max-chars N] [--json]` |
| Rebuild index | `convo reindex [--json]` |

`save` reads JSON from stdin when `--input` is omitted (`--input -` also reads
stdin). Add `--json` for a structured receipt or `--quiet` to suppress it;
those two flags are mutually exclusive.

`0` means unlimited for `--limit`, `--last`, and `--max-chars`.

### Save semantics

- Existing ids are protected. A plain `save` on an existing id fails; use
  `--append` or `--replace`.
- `--append` may carry only new turns, or only a summary/keyword update with an
  empty `turns` array.
- `--append` skips the largest contiguous duplicate overlap between the stored
  tail and the incoming head. Re-sending the full transcript is safe.
- If `--append` finds no new turns and no summary/keyword change, it returns
  `unchanged`. Do not retry.
- `--replace` is a deliberate full overwrite; it does not preserve the old
  summary or keywords.

### Search semantics

- All whitespace-separated terms must appear somewhere in the conversation
  (id, summary, keywords, or turn text).
- Matching is case-insensitive.
- Results are ranked by the number of matching turns and metadata fields, then
  by recency. Each result includes up to `--snippets` matching turns (default 2)
  with a short snippet.
- `--metadata-only` searches only id, summary, and keywords, avoiding
  decompression. Use it for fast index lookups; it will miss content-only
  matches.
- If an archive cannot be read, `search` warns on stderr and continues.

### Resume semantics

- Defaults: last 20 turns and a 16,000-character transcript budget.
- `--last N` limits the number of turns; `--last 0` or `--all` includes all.
- `--max-chars N` caps the transcript; `0` is unlimited. The budget is applied
  from the newest turn backwards. If the newest turn alone exceeds it, that turn
  is truncated and marked `[truncated]`.
- The header reports total, shown, and omitted turn counts.
- Use `convo show <id>` if you need the full record after a truncated resume.

## Workflows

### Archive the current session

1. Build the JSON: `conv_YYYY-MM-DD_<slug>`, current UTC timestamp, turns,
   summary, keywords.
2. If the session was archived earlier, send only the turns added since then
   and use `--append`. Include a fresh summary only if it changed.
3. Run the save and check the receipt:
   - `saved` / `updated` — new archive or new turns.
   - `unchanged` — the archive already had this data.
4. Use `convo list --limit 5` to confirm the archive appears.

### Recall and resume

1. Run `convo search <terms...>` with keywords from the user's request. Read the
   matching turn snippets first.
2. If the snippet is enough, answer directly. If not, run
   `convo resume <id> --last 10 --max-chars 8000` for recent context, or
   `convo show <id>` for the full JSON.
3. To continue in a new chat, use the `resume` output as context. It includes
   the summary, keywords, and selected recent turns.

### Inspect and verify

- `convo list --json` returns `{total, shown, conversations}`.
- `convo search ... --json` returns `{query, total, shown, results}`.
- `convo resume ... --json` returns the header fields plus `turns`.
- `convo show <id> --compact` returns the full conversation as one-line JSON.
- If `list` shows nothing but archive files exist, run `convo reindex`.

## Rules

- No manual gzip or index edits; always use the CLI.
- Plain `save` never overwrites; use `--replace` when that is what you mean.
- Search before asking the user to re-explain prior context.
- The archive is for recall, not auditing — condensed assistant turns are
  intended.
- Only run `gzip -t` on an archive if corruption is suspected.
