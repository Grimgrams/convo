mod commands;
mod model;
mod storage;

use std::io;

fn print_usage() {
    println!(
        "convo {} - conversation memory for LLM agents",
        env!("CARGO_PKG_VERSION")
    );
    println!();
    println!("USAGE");
    println!("  convo save [--append|--replace] [--input <file>] [--format gzip|zstd|zstd-dict|brotli] [--json] [--quiet]");
    println!("  convo list [--limit N|--all] [--json]");
    println!("  convo search <terms...> [--limit N] [--snippets N] [--metadata-only] [--json]");
    println!("  convo show <id> [--compact]");
    println!("  convo resume <id> [--last N|--all] [--max-chars N] [--json]");
    println!("  convo reindex [--train-dictionary] [--json]");
    println!("  convo rollup (--older-than <ISO8601> | --all) [--block-size N] [--dry-run] [--json]");
    println!("  convo schema [--compact]");
    println!("  convo help | --version");
    println!();
    println!("AGENT NOTES");
    println!("  - save reads JSON from stdin when --input is omitted; --input - also reads stdin.");
    println!("  - Existing ids are protected: use --append or --replace.");
    println!("  - search scans turn content and returns matching snippets.");
    println!("  - resume defaults to the last 20 turns and a 16000-char transcript budget.");
    println!("  - 0 means unlimited for --limit, --last, and --max-chars.");
    println!("  - --json is available on save, list, search, resume, and reindex.");
    println!("  - run `convo schema` for the exact input JSON schema.");
    println!();
    println!("STORAGE");
    println!("  $CONVO_DIR or ~/.convo");
    println!("  conversations/<id>.json.zst (zstd) or <id>.json.gz (legacy gzip)");
    println!("  index.json.gz, optional dictionary (trained by reindex --train-dictionary)");
}

/// Turn `--flag=value` into `--flag value` so command parsers only need one form.
fn normalize_args(args: Vec<String>) -> Vec<String> {
    let mut normalized = Vec::new();
    for arg in args {
        if let Some((name, value)) = arg.split_once('=') {
            if name.starts_with("--") {
                normalized.push(name.to_string());
                normalized.push(value.to_string());
                continue;
            }
        }
        normalized.push(arg);
    }
    normalized
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), io::Error> {
    let args = normalize_args(std::env::args().skip(1).collect());

    match args.first().map(String::as_str) {
        Some("save") => commands::save(&args[1..]),
        Some("list") => commands::list(&args[1..]),
        Some("search") => commands::search(&args[1..]),
        Some("show") => commands::show(&args[1..]),
        Some("resume") => commands::resume(&args[1..]),
        Some("reindex") => commands::reindex(&args[1..]),
        Some("rollup") => commands::rollup(&args[1..]),
        Some("schema") => commands::schema(&args[1..]),
        Some("-h" | "--help" | "help") => {
            print_usage();
            Ok(())
        }
        Some("-V" | "--version" | "version") => {
            println!("convo {}", env!("CARGO_PKG_VERSION"));
            Ok(())
        }
        Some(other) if other.starts_with('-') => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown option: {other}\nrun `convo help` for usage"),
        )),
        Some(other) => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("unknown command: {other}\nrun `convo help` for usage"),
        )),
        None => {
            print_usage();
            Ok(())
        }
    }
}
