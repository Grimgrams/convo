# convo

Gzip-compressed conversation archive with fast search and resume.

`convo` stores each chat as a gzip-compressed JSON file plus a lightweight
`index.json`, so past conversations can be listed and searched without
decompressing every archive.

## Install

```sh
cargo build --release
cp target/release/convo ~/.local/bin/
```

## Usage

```sh
convo save --input conversation.json     # create or replace
convo save --append --input delta.json   # append new turns (duplicates skipped)
convo list                               # list archives
convo search <query>                     # search id, summary, keywords
convo show <id>                          # full JSON
convo resume <id>                        # paste-ready context block
```

`save` also reads JSON from stdin. Data lives in `~/.convo/` and can be
overridden with `CONVO_DIR`.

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

The CLI fills in `total_turns`, `original_size_bytes`, and `compression_used`.
See `convo --help` for the command reference.

## Storage layout

```text
~/.convo/
├── conversations/
│   └── <id>.json.gz
└── index.json
```

## Agent skill

An OpenCode skill is bundled at `.opencode/skills/conversation-archive/`.
It teaches an agent to author conversation JSON, archive sessions with
`convo save --append`, and recall them with `search`, `show`, and `resume`.
