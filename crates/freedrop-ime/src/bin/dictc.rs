//! freedrop-dictc: compiles rime-ice dictionary files into the keyboard's binary dictionary.
//!
//! Usage: freedrop-dictc OUT.lex FILE.dict.yaml...   (in import order; earlier files win)

use std::time::Instant;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 {
        eprintln!("usage: freedrop-dictc OUT.lex FILE.dict.yaml...");
        std::process::exit(2);
    }
    let start = Instant::now();
    let mut c = freedrop_ime::compile::Compiler::new();
    for f in &args[1..] {
        let text = std::fs::read_to_string(f).unwrap_or_else(|e| {
            eprintln!("{f}: {e}");
            std::process::exit(1)
        });
        if let Err(e) = c.add_yaml(&text) {
            eprintln!("{f}: {e}");
            std::process::exit(1);
        }
    }
    let (bytes, stats) = c.build().unwrap_or_else(|e| {
        eprintln!("{e}");
        std::process::exit(1)
    });
    let lex = freedrop_ime::Lexicon::from_bytes(bytes.clone()).expect("output reads back");
    std::fs::write(&args[0], &bytes).unwrap_or_else(|e| {
        eprintln!("{}: {e}", args[0]);
        std::process::exit(1)
    });
    println!(
        "{}: {} bytes, {} syllables, {} readings, {} entries ({} lines, {} annotated, {} without a reading, {} with an unknown syllable) in {:.1?}",
        args[0],
        bytes.len(),
        lex.syllables().len(),
        lex.n_readings(),
        lex.n_entries(),
        stats.lines,
        stats.annotated,
        stats.unannotatable,
        stats.bad_reading,
        start.elapsed()
    );
}
