# Repository Guidelines

## Project Structure & Module Organization

`rutex` is a Rust 2024 workspace. The root crate in `src/` owns layout, line breaking, boxes, XDV adaptation, and the CLI. `crates/` separates core types, font discovery, macro expansion, math, XDV serialization, and the primitive matrix. `tests/` holds integration tests plus Plain TeX and hyphenation fixtures; `examples/` holds runnable samples.

Expansion streams semantics into `LayoutAccumulator`; shared captures and query providers return materialized box metrics and live paragraph/page state to macro expansion. Materialized box registers, node extraction, leaders, motion, `\vadjust`, `\vsplit` marks, and classed page inserts bridge expansion and layout. Installed `\output` routines run when forced or natural page breaks become ready, receive box 255 and insert registers, and ship captured boxes. `src/xdv.rs` writes XDV; `src/main.rs` runs `xdvipdfmx` by default.

Never commit `target/`, TeX outputs, probe artifacts, or generated example PDFs/XDV; `.gitignore` covers them.

## Build, Test, and Development Commands

Run from the repository root:

```sh
cargo check --workspace --offline
cargo build --release --offline
cargo run --release --offline -- examples/hello.tex -o target/hello.pdf
cargo test --workspace --offline
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --offline
```

## Coding Style & Naming Conventions

Use `rustfmt` defaults: four-space indentation, `snake_case` for functions/modules, `UpperCamelCase` for types/traits, and `SCREAMING_SNAKE_CASE` for constants. Document public items; workspace crates warn on missing documentation. Run `cargo fmt` and Clippy before submitting.

## Testing Guidelines

Use Rust's built-in test framework. Name tests for observable behavior, such as `plain_bye_fills_and_ships_the_final_page`. Cover parser failures, mode transitions, diagnostics, box dimensions, output, and deterministic XDV. There is no coverage threshold. Run `cargo test --workspace --offline` or `cargo test <name>`. Inspect changed PDF output with a real reader.

## Commit & Pull Request Guidelines

Use concise, imperative commit subjects such as `Add custom output routine execution`, with a body explaining motivation when needed. Keep each pull request focused. Summarize behavior changes, list validation commands and results, link relevant issues, and include sample output or screenshots for user-visible changes.

## Configuration & Licensing

The engine starts in INITEX state: documents and formats supply catcodes, layout parameters, fonts, math symbols, and output routines. Fonts resolve through `--font-dir`, `RUTEX_FONT_PATH`, and the in-process font database; no font binaries are bundled. Fontdimen overrides are keyed by font face and requested size; hyphenation patterns and exceptions are isolated by language. Keep dimensions in scaled points through XDV. The repository uses [MITNC-1.1](https://github.com/the-shop/mitnc), a source-available license; `NC` means No Capture, not NonCommercial. Preserve `LICENSE`, its notices, and all upstream notices. Do not add incompatible code or assets; see `LICENSE` for Excluded Parties and conditions.
