# convo

Conversation memory for LLM agents: compressed JSON archives with
full-text search, matching snippets, and budgeted resume blocks.

`convo` is built to be called by an agent, not a human. Commands are
non-interactive, read JSON from stdin or a file, write data to stdout, and keep
diagnostics on stderr. List/context commands support `--json`, and `resume`
takes a character budget so the caller controls context size.

## Install

```sh
cargo install --path .
# or:
cargo build --release
cp target/release/convo ~/.local/bin/
```

## Usage

```sh
convo schema                                  # JSON Schema for conversation input
convo save --input conversation.json          # create a new archive
convo save --append --input delta.json        # append new turns
convo save --replace --input conversation.json

convo list --limit 20                         # recent archives
convo search gzip compression                 # full-text search + snippets
convo search "resume budget" --json           # structured results
convo resume <id> --last 20 --max-chars 16000 # context block
convo show <id> --compact                     # full record as JSON
convo reindex                                 # rebuild index from archives
```

`save` also reads JSON from stdin when `--input` is omitted. Use `--input -`
to force stdin. `0` means unlimited for `--limit`, `--last`, and `--max-chars`.

### Why it is agent-first

- **Content search, not just metadata.** `search` scans turn text, summaries,
  ids, and keywords. Results include the matching turns and a compact snippet.
- **Bounded context.** `resume` defaults to the last 20 turns and a 16,000
  character transcript budget. Long turns are truncated with a visible marker.
- **Safe updates.** A plain `save` refuses to overwrite an existing id. Use
  `--append` for new turns or `--replace` for a deliberate full replacement.
- **Structured output.** `--json` is available on `save`, `list`, `search`,
  `resume`, and `reindex`. `show` always returns JSON; `--compact` removes
  whitespace.
- **Self-describing input.** `convo schema` prints the exact JSON Schema the
  saver accepts.
- **No interactive prompts or colour.** Failures go to stderr; data goes to
  stdout.

### Update semantics

`save --append` compares the stored tail with the incoming head and skips the
largest duplicate overlap. Appending the full transcript is safe; appending only
the new turns is cheaper. An append with no new turns and no metadata changes
returns `unchanged`.

The original `metadata.timestamp` is preserved on append. The append time is
stored in `metadata.updated_at` and used for recency ordering.

## Conversation JSON

```json
{
  "id": "conv_2026-12-15_example",
  "metadata": { "timestamp": "2026-12-15T21:00:00Z" },
  "turns": [
    { "role": "user", "content": "..." },
    { "role": "assistant", "content": "..." }
  ],
  "summary": "One-paragraph recall summary: goal, decisions, state, open threads.",
  "keywords": ["topic", "project"]
}
```

- `id`: required; letters, digits, `-`, `_`, and `.` only.
- `metadata.timestamp`: required; ISO 8601 UTC.
- `turns`: required; at least one turn for a new or replaced conversation.
  Roles are `user` and `assistant`.
- `summary`: required; keep it useful for a future agent that has no transcript.
- `keywords`: optional; concrete nouns and project names work best.
- `total_turns`, `original_size_bytes`, `compression_used`, and `updated_at`
  are CLI-managed. Omit them; they are overwritten on save.

Run `convo schema` for the machine-readable version.

## Storage layout

```text
~/.convo/
├── conversations/
│   ├── <id>.json.gz     # legacy gzip archive
│   └── <id>.json.zst    # current zstd archive (default for new saves)
└── index.json.gz         # gzip-compressed compact JSON index
```

Set `CONVO_DIR` to use a different root. The index stores metadata only, so
`list` stays cheap. `search` decompresses archives when it needs turn content;
use `--metadata-only` to skip that. If `index.json.gz` is lost or stale, run
`convo reindex` to rebuild it from the archive files.

The index is written as gzip-compressed compact JSON (`index.json.gz`). A
legacy plain `index.json` is still readable if present, but new writes use the
compressed form.

## Compression

Archives support two on-disk formats, auto-detected by magic bytes so mixed
archives coexist transparently:

| Format | Extension | Default level | Notes |
|--------|-----------|---------------|-------|
| gzip   | `.json.gz` | 6             | Legacy format; still fully supported |
| zstd   | `.json.zst` | 9             | Default for new archives; faster decode |

### Format selection

- **New conversations** are written with the default format (zstd).
- **Append / replace** preserves the existing archive's format, so an old
  gzip archive stays gzip even after appending new turns.
- **`reindex`** does not recompress archives; it reads whatever format is on
  disk. To migrate old gzip archives to zstd, replace each archive with a
  fresh `save --replace`.

The `metadata.compression_used` field records which format each archive uses
(`"gzip"` or `"zstd"`).

### Compression ratios (real data)

On a sample conversation archive (6,087 bytes uncompressed):

```
gzip-6: 2,477 bytes (40.7% of original)
zstd-9: 2,482 bytes (40.8% of original)
zstd-22: 2,439 bytes (40.1% of original)
```

Per-file zstd matches gzip on single-archive ratio. The larger win as the
corpus grows is cross-archive redundancy (shared JSON keys, role tags, project
vocabulary), which is not yet exploited. See "Compression roadmap" below.

## Compression roadmap

The archive compression work is split into phases:

| Phase | Status | Change | Benefit |
|-------|--------|--------|---------|
| 1 | ✅ Done | Compress `index.json` → `index.json.gz` (compact JSON + gzip) | ~55% smaller index |
| 2 | ✅ Done | Archives: zstd + gzip, auto-detect, backward compatible | New archives use zstd; old gzip archives still load |
| 2b | Planned | Shared zstd dictionary trained on the corpus | Exploits cross-archive redundancy |
| 3 | Planned | Persistent inverted index for search | Avoid decompressing non-matching archives |
| 4 | Planned | Solid rollups for old, read-only conversations | Best ratio for historical data |

Phase 2b is the next step: training a zstd dictionary from a sample of your
archives and using it for all new zstd writes. Because the dictionary is
versioned and stored alongside the index, old archives continue to decompress
without it.

## Agent skill

An OpenCode skill is bundled at `.opencode/skills/convo/`. It teaches an agent
when to save, how to append deltas, how to search before asking the user to
repeat context, and how to build a budgeted resume block.
