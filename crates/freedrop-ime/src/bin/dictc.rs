//! freedrop-dictc: compiles rime-ice dictionary files into the keyboard's binary dictionary.
//!
//! Usage:
//!   freedrop-dictc OUT.lex FILE.dict.yaml...            one file from all inputs
//!   freedrop-dictc --layer OUT1.lex FILE... --layer OUT2.lex FILE...
//!                                                       layers: each OUT holds what its own
//!                                                       files add to the layers before it
//! Files are read in the order given; earlier files win on duplicates.

use std::time::Instant;

fn fail(msg: &str) -> ! {
    eprintln!("{msg}");
    std::process::exit(2)
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // (output, files)
    let mut groups: Vec<(String, Vec<String>)> = Vec::new();
    if args.first().map(String::as_str) == Some("--layer") {
        let mut it = args.into_iter();
        while let Some(a) = it.next() {
            if a == "--layer" {
                let out = it
                    .next()
                    .unwrap_or_else(|| fail("--layer needs an output file"));
                groups.push((out, Vec::new()));
            } else {
                groups.last_mut().unwrap().1.push(a);
            }
        }
    } else if args.len() >= 2 {
        groups.push((args[0].clone(), args[1..].to_vec()));
    }
    if groups.is_empty() || groups.iter().any(|g| g.1.is_empty()) {
        fail(
            "usage: freedrop-dictc OUT.lex FILE.dict.yaml...\n       freedrop-dictc --layer OUT.lex FILE... [--layer OUT.lex FILE...]",
        );
    }

    let start = Instant::now();
    let mut c = freedrop_ime::compile::Compiler::new();
    let mut ends = Vec::new();
    let mut n = 0;
    for (_, files) in &groups {
        for f in files {
            let text = std::fs::read_to_string(f).unwrap_or_else(|e| fail(&format!("{f}: {e}")));
            if let Err(e) = c.add_yaml(&text) {
                fail(&format!("{f}: {e}"));
            }
            n += 1;
        }
        ends.push(n);
    }
    let (layers, stats) = c
        .build_layers(&ends)
        .unwrap_or_else(|e| fail(&e.to_string()));
    for ((out, _), bytes) in groups.iter().zip(layers) {
        let len = bytes.len();
        let lex = freedrop_ime::Lexicon::from_bytes(bytes.clone()).expect("output reads back");
        std::fs::write(out, &bytes).unwrap_or_else(|e| fail(&format!("{out}: {e}")));
        println!(
            "{out}: {len} bytes, {} readings, {} entries",
            lex.n_readings(),
            lex.n_entries()
        );
    }
    println!(
        "{} lines, {} words, {} annotated, {} without a reading, {} with an unknown syllable, in {:.1?}",
        stats.lines,
        stats.words,
        stats.annotated,
        stats.unannotatable,
        stats.bad_reading,
        start.elapsed()
    );
}
