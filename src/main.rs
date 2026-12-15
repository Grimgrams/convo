mod commands;
mod model;
mod storage;

use std::io;

fn print_usage() {
    println!("convo - gzip-compressed conversation archive");
    println!();
    println!("USAGE:");
    println!("  convo save [--append] [--input <file.json>]  save or append JSON");
    println!("  convo list                                   list saved conversations");
    println!("  convo search <query>                         find by id, summary, or keyword");
    println!("  convo show <id>                              print one conversation as JSON");
    println!("  convo resume <id>                            print a context block to continue a chat");
    println!();
    println!("Storage: $CONVO_DIR, or ~/.convo");
    println!();
    println!("Conversation JSON:");
    println!("  {{");
    println!("    \"id\": \"conv_001\",");
    println!("    \"metadata\": {{ \"timestamp\": \"2026-12-15T10:00:00Z\" }},");
    println!("    \"turns\": [ {{ \"role\": \"user\", \"content\": \"...\" }} ],");
    println!("    \"summary\": \"...\",");
    println!("    \"keywords\": [\"...\"]");
    println!("  }}");
}

fn main() {
    if let Err(err) = run() {
        eprintln!("error: {err}");
        std::process::exit(1);
    }
}

fn run() -> Result<(), io::Error> {
    let args: Vec<String> = std::env::args().skip(1).collect();

    match args.first().map(String::as_str) {
        Some("save") => commands::save(&args[1..]),
        Some("list") => commands::list(),
        Some("search") => commands::search(&args[1..]),
        Some("show") => commands::show(&args[1..]),
        Some("resume") => commands::resume(&args[1..]),
        Some("-h" | "--help" | "help") => {
            print_usage();
            Ok(())
        }
        _ => {
            print_usage();
            Ok(())
        }
    }
}
