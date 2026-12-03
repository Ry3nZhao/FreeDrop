# freedrop-ime

The engine of the FreeDrop keyboard on Android (design: `docs/IME-DESIGN.md`).

- `compile` / `freedrop-dictc`: compiles rime-ice `*.dict.yaml` files into one binary dictionary (`lexicon`).
- `lexicon`: the memory-mapped dictionary (readings → words, plus continuations for prediction).
- `decoder`: letters → candidates (whole sentences, abbreviations, unfinished syllables), spelling
  correction, the probability of each next letter, prediction.
- `user`: what the keyboard learns on the device (only word counts and word pairs).

## The dictionary

The words come from [rime-ice](https://github.com/iDvel/rime-ice) (GPL-3.0-only). The files and the
commit they are taken from are pinned, with their SHA-256, in `dict/source.json`.
`apps/desktop/scripts/android-build.mjs` downloads them (once; they are cached under `target/rime-ice/`),
checks the hashes and runs

    cargo run --release -p freedrop-ime --bin freedrop-dictc -- OUT.lex FILES...

to produce `pinyin.lex`, which goes into the APK's assets. To update the dictionary, change the commit
and hashes in `dict/source.json`.

To try the engine on a compiled dictionary:

    cargo run --release -p freedrop-ime --example try -- path/to/pinyin.lex nihao bjdx
