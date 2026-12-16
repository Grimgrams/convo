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
convo reindex                                 # rebuild index + search index
convo reindex --train-dictionary              # also train the zstd dictionary
convo rollup --older-than 2026-06-01           # pack old archives into segments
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
├── segments/
│   └── seg-<ts>-<n>.jsonl.zst  # solid rollup segments (old conversations)
├── index.json.gz         # gzip-compressed compact JSON index
├── search-index.json.zst # optional per-conversation token sets for search
└── dictionary            # optional trained zstd dictionary
```

Set `CONVO_DIR` to use a different root. The index stores metadata only, so
`list` stays cheap. `search` decompresses archives when it needs turn content;
use `--metadata-only` to skip that. If `index.json.gz` is lost or stale, run
`convo reindex` to rebuild it from the archive files.

The index is written as gzip-compressed compact JSON (`index.json.gz`). A
legacy plain `index.json` is still readable if present, but new writes use the
compressed form.

## Search index

`reindex` also builds `search-index.json.zst`: a map from conversation id to
the sorted set of tokens in that conversation (id, summary, keywords, turns).
`search` uses it to prune archives before decompressing them: a conversation
whose tokens cannot contain every query term is skipped without any I/O.

The index is exact for ASCII-alphanumeric terms (tokens are maximal
alphanumeric runs, so a substring match always lies inside one token). It is
ignored, and search falls back to a full scan, when:

- a query term contains punctuation (`a/b`, `config.rs`) and could span tokens,
- the token index is missing (run `reindex`),
- the index is stale: its id set or fingerprint does not match `index.json.gz`.

`save` keeps an existing search index in sync, so appends are searchable
immediately. Measured on 100 archives of ~1.2 MB total, search drops from
~14 ms to ~5 ms; the gain grows with corpus size since only candidates are
decompressed. The search index itself was ~4 KB for that corpus.

## Rollup segments

`rollup` packs old conversations into solid zstd segments under `segments/`
and deletes the individual archive files. Because a segment is one zstd frame
spanning many conversations, it shares redundancy across all of them:

```sh
convo rollup --older-than 2026-06-01            # pack everything older
convo rollup --all --block-size 64              # pack everything, 64 per segment
convo rollup --all --dry-run                    # preview only
```

How it stays safe and usable:

- `--older-than` compares ISO 8601 UTC timestamps lexicographically against
  each conversation's last activity (`updated_at` or `timestamp`).
- Each segment is written, read back, and verified before any original is
  deleted. If verification fails the originals are kept.
- Index entries point into the segment, so `list`, `show`, `resume`, and
  `search` work unchanged.
- `reindex` scans segments too; a standalone archive always wins over a stale
  segment copy.
- Appending to a rolled-up conversation materializes it back into a standalone
  archive; the old segment copy is then ignored.

Block size bounds the decompression cost of reading one conversation from a
segment (one block is decompressed). In a 100-archive test, rollup shrank
400 KB of archives to 120 KB segments (70% smaller).

## Compression

Archives support three on-disk formats, auto-detected on read so mixed
archives coexist transparently:

| Format | Extension | Default level | Notes |
|--------|-----------|---------------|-------|
| gzip   | `.json.gz` | 6             | Legacy format; still fully supported |
| zstd   | `.json.zst` | 9            | Fast decode; dictionary-capable |
| brotli | `.json.br` | 11            | Smallest without a dictionary |

### Format selection

- **New conversations** use zstd with the shared dictionary when one exists
  (`zstd-dict`), otherwise brotli, which measured smallest without one.
- **Append / replace** keeps gzip and brotli archives in their format. Zstd
  archives stay zstd and pick up the dictionary once one exists.
- **`--format gzip|zstd|zstd-dict|brotli`** forces a format. When the format
  changes the extension, the old file is removed after the new one is written,
  which makes `save --replace --format ...` a migration tool.
- **`reindex`** does not recompress archives; it reads whatever format is on
  disk.

The `metadata.compression_used` field records which format each archive uses
(`"gzip"`, `"zstd"`, `"zstd-dict"`, or `"brotli"`). Brotli has no magic bytes,
so it is recognized as the fallback when the gzip/zstd magic does not match.

### Shared dictionary

A zstd dictionary captures byte sequences common across all conversations
(JSON scaffolding, role tags, recurring phrases), which shrinks each archive
because per-file compression starts from that shared knowledge instead of
scratch.

```sh
convo reindex --train-dictionary    # train from existing archives
```

Training needs at least 8 archives. The dictionary is written to
`$CONVO_DIR/dictionary` and used automatically by later saves. Decompression
tries without the dictionary first and retries with it, so archives written
before (or after) training keep working. Delete the dictionary file to revert
to plain zstd for new archives.

### Compression ratios (real data)

On a sample conversation archive (6,087 bytes uncompressed):

```
gzip-9:    2,514 bytes (41.3% of original)
zstd-19:   2,444 bytes (40.1% of original)
xz-9e:     2,540 bytes (41.7% of original)
brotli-11: 2,014 bytes (33.1% of original)
```

Brotli finds roughly 18% more than zstd on conversation text. With a shared
dictionary (trained from a small corpus, on a 2,964-byte conversation):

```
gzip:       751 bytes
zstd:       734 bytes
brotli-11:  598 bytes
zstd-dict:  508 bytes   (smallest with a dictionary)
```

## Compression roadmap

The archive compression work is split into phases:

| Phase | Status | Change | Benefit |
|-------|--------|--------|---------|
| 1 | ✅ Done | Compress `index.json` → `index.json.gz` (compact JSON + gzip) | ~55% smaller index |
| 2 | ✅ Done | Archives: zstd + gzip, auto-detect, backward compatible | New archives use zstd; old gzip archives still load |
| 2b | ✅ Done | Shared zstd dictionary trained on the corpus | Exploits cross-archive redundancy |
| 3 | ✅ Done | Persistent search index (per-conversation token sets) | Avoids decompressing non-matching archives |
| 4 | ✅ Done | Solid rollup segments for old conversations | Best ratio for historical data |
| 5 | ✅ Done | Brotli format (quality 11) + `--format` flag | ~18% smaller than zstd; baseline for research |

## Agent skill

An OpenCode skill is bundled at `.opencode/skills/convo/`. It teaches an agent
when to save, how to append deltas, how to search before asking the user to
repeat context, and how to build a budgeted resume block.
