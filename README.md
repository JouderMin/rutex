# rutex

[![License: MITNC-1.1](https://img.shields.io/badge/License-MITNC--1.1-red.svg)](https://github.com/the-shop/mitnc/blob/v1.1/LICENSE)

`rutex` is an independent Rust implementation of a TeX-style typesetting engine. It starts from TeX82 INITEX state, expands macros, lays out text and math using TFM metrics and Type 1 fonts, writes deterministic XDV, and can pass the result to `xdvipdfmx` for PDF conversion.

The project is under active development and is not yet a drop-in replacement for TeX or pdfTeX. The macro engine is available as a reusable workspace crate for tools such as a TeX language server.

## Quick Start

Prerequisites:

- Rust 1.85 or newer (the workspace uses the 2024 edition).
- `xdvipdfmx` for PDF output.
- Computer Modern TFM/PFB files, found through `--font-dir`, `RUTEX_FONT_PATH`, or the built-in TeX tree search.
- Optional TeX Live sources such as `plain.tex` and `hyphen.tex` when loading Plain TeX definitions.

Build and run the bundled sample:

```sh
cargo build --release --offline
cargo run --release --offline -- examples/hello.tex -o target/hello.pdf
```

Write XDV directly:

```sh
cargo run --release --offline -- --xdv examples/hello.tex -o target/hello.xdv
```

Common CLI options:

```sh
rutex INPUT.tex                          # XDV -> xdvipdfmx -> INPUT.pdf
rutex --xdv INPUT.tex -o OUTPUT.xdv      # Write XDV without PDF conversion
rutex --font-dir DIR --font-dir DIR2 ... # Add repeatable font directories
rutex --driver /path/to/xdvipdfmx ...    # Override the PDF driver
rutex --help
```

`RUTEX_FONT_PATH` adds font directories, `RUTEX_XDVIPDFMX` selects the driver, and `RUTEX_INPUT_PATH` extends `\input` search paths. Without `-o`, output is written next to the input with `.pdf` or `.xdv` appended.

## Workspace Layout

| Path | Responsibility |
| --- | --- |
| `src/` | Root crate: layout pipeline, Knuth–Plass line breaking, box construction, XDV adaptation, CLI |
| `crates/rutex-core/` | Shared scaled-point dimensions, modes, node lists, and diagnostics |
| `crates/rutex-fontdb/` | In-process TeX font database and file-search logic |
| `crates/rutex-macros/` | Lexer, macro expansion, group scopes, registers, conditionals, and semantic events |
| `crates/rutex-math/` | Math list model, styles, spacing, and delimiter data |
| `crates/rutex-xdv/` | Independent XDV document model and serializer |
| `crates/rutex-primitives/` | Queryable TeX82/eTeX/pdfTeX primitive compatibility matrix |
| `tests/` | Integration tests and test-only Plain TeX and hyphenation fixtures |
| `examples/` | Runnable TeX samples with explicit format preambles |

## Current Capabilities

The engine deliberately starts in TeX82 INITEX state. Documents or formats declare catcodes, layout parameters, fonts, math symbols, and output routines. There are no preset Plain macros, math families, page parameters, or hyphenation dictionary.

### Expansion and execution

- Group-scoped macros with up to nine delimited or undelimited arguments; `\def`, `\gdef`, `\edef`, `\xdef`, `\let`, `\global`, and basic `\expandafter`.
- `\long`, `\outer`, and `\protected` prefixes; `\noexpand`, `\unexpanded`, `\expanded`, `\futurelet`, `\uppercase`, `\lowercase`, and `\csname...\endcsname`.
- Numeric, character, box, mode, and definition conditionals, including `\if`, `\ifcat`, `\ifnum`, `\ifdim`, `\ifodd`, `\ifcase`, `\ifx`, `\ifdefined`, and `\ifcsname`.
- Count, dimension, glue, mu glue, token, and box registers with `*def` aliases, arithmetic, group restoration, `\the`, `\afterassignment`, and `\aftergroup`.
- Explicit groups with `\begingroup` and `\endgroup`, expandable space skipping with `\ignorespaces`, and scoped `\everypar`, `\everyhbox`, `\everyvbox`, `\everymath`, `\everydisplay`, and `\everycr` token lists.
- Lazy tokenization so `\catcode`, `\endlinechar`, active characters, and `^^` notation affect later input immediately.

### Paragraphs, spacing, and output

- `\indent` and `\noindent` start paragraphs explicitly. Implicit and explicit indentation take their width at insertion time.
- Knuth–Plass line breaking with four fitness classes, demerits, hyphen penalties, emergency stretch, forced breaks, per-line `\parshape`/hanging shapes, and `\looseness` retries.
- TFM-relative `em`/`ex` units, ordered `\baselineskip`/`\topskip`/`\splittopskip`, `\leftskip`, `\rightskip`, `\parfillskip`, and space-factor-aware `\spaceskip`/`\xspaceskip`.
- Knuth–Liang hyphenation from per-language `\patterns` and `\hyphenation` dictionaries selected by `\language`/`\setlanguage`, with `\lefthyphenmin`, `\righthyphenmin`, manual `\-`, and per-font `\hyphenchar`.
- Ordered glue including `fil`, `fill`, and `filll`; `\hskip`, `\vskip`, `\hfil`, `\hfill`, `\hfilneg`, `\hss`, `\vfil`, `\vfill`, `\vfilneg`, `\vss`, and `\penalty`.
- Horizontal and vertical alignments: `\halign`, `\valign`, `\cr`, `\crcr`, `\omit`, `\span`, `\noalign`, `\everycr`, and preamble-scoped `\tabskip`. Column and row dimensions include spanning entries and `to`/`spread` constraints; `\multispan` works through the same template scanner.
- Explicit `\hbox`, `\vbox`, `\vtop`, and math `\vcenter`; horizontal/vertical rules, `\kern`, raise/lower, moveleft/moveright, forced page breaks, and A4 pagination.
- Incremental `\output` execution: forced and natural page breaks hand box 255, `\outputpenalty`, insert boxes, `\insertpenalties`, and page marks to the output routine during expansion. `\deadcycles`/`\maxdeadcycles` fall back to shipping box 255, and Plain's `\plainoutput`, `\headline`, and `\footline` participate in this path.
- File streams and transcript output: `\jobname`, `\endinput`, `\openin`, `\read`, `\closein`, live `\ifeof`, `\openout`, `\write`, `\closeout`, and `\immediate`. Delayed file operations travel through boxes and execute only for shipped pages; `\write16` writes the transcript and `\write17`/`-1` write log-only entries.
- `\special` whatsits pass through paragraphs, boxes, pagination, and XDV as positioned `xxx` instructions. `\show` reports token meanings, `\errhelp` attaches TeX-style help to errors, and `Document.log` collects messages, warnings, log writes, and basic `\tracingcommands`/`\tracingmacros` output.
- Fully materialized box registers: `\setbox`, `\box`, `\copy`, `\unvbox`, `\unhbox`, `\unvcopy`, `\unhcopy`, `\lastbox`, `\wd`/`\ht`/`\dp` writes, `\boxmaxdepth`, and `\vsplit` using vertical penalty/glue breakpoints, depth limits, remainder top-skip, and split marks.
- Page inserts: `\insert` captures material by class, splits oversized material at its height limit, carries the remainder across pages with floating penalties, and exposes each page's material in its register before the output routine runs.
- Page placement parameters: `\maxdepth`, `\hoffset`, and `\voffset` affect published pages and XDV placement.
- Live paragraph and page state: `\prevgraf`, `\badness`, `\prevdepth`, `\pagegoal`, `\pagetotal`, `\pagedepth`, and page stretch/shrink queries.
- Node operations and extraction: `\lastskip`, `\lastkern`, `\lastpenalty`, `\lastnodetype`, `\unskip`, `\unkern`, `\unpenalty`, `\vadjust`, and horizontal/vertical `\leaders`, `\cleaders`, and `\xleaders`.
- Parallel paragraph breaking for larger documents, deferred hyphenation, cached shaping, reusable workspaces, and a `mimalloc` CLI allocator.

### Fonts and XDV

- Handwritten TFM parsing for design size, character metrics, fontdimens, ligatures, kerning programs, and extensible recipes.
- Handwritten Type 1 PFB parsing with FontName, FontBBox, ItalicAngle, built-in encoding, and segment validation.
- Logical names such as `cmr10` resolve in-process through `--font-dir`, `RUTEX_FONT_PATH`, environment configuration, `texmf.cnf`, and TeX Live database discovery. No external lookup executable is launched.
- `\font\name=family` and `at`/`scaled` sizing, ligature/kern shaping, TFM interword glue, and deterministic XDV with cached glyph movement and exact page-size specials.
- Character and font primitives: `\char`, `\accent`, `\fontname`, `\nullfont`, `\hyphenchar`, and writable/readable `\fontdimen` overrides scoped to each font size.
- `xdvipdfmx` embeds and subsets Type 1 fonts, emits Unicode maps for extraction/search, and compresses PDF streams.

### Mathematics

- Inline and display math lists with TeX atom classes and spacing using `\thinmuskip`, `\medmuskip`, and `\thickmuskip`.
- Math families assigned with `\textfont`, `\scriptfont`, and `\scriptscriptfont`; `\mathcode`, `\mathchardef`, `\delcode`, `\mathchoice`, and `\mathchar`.
- Superscripts, subscripts, fractions, `\overline`, `\underline`, growing `\radical`, extensible delimiters, `\left`/`\right`/`\middle`, and accents via `\mathaccent`.
- Generalized fractions: `\over`, `\atop`, `\above`, and the `withdelims` variants grow and center paired delimiters. Math alignments such as Plain-style `\eqalign` and `\displaylines` work inside display formulas, and `\mathsurround`, binary/relation penalties, delimiter sizing, null-delimiter, and script spacing parameters feed layout and read back with group scope.
- Materialized `\hbox`, `\vbox`, `\vtop`, and axis-centered `\vcenter` nodes inside inline or display formulas.
- Large operators, limits modes, equation numbers, short/long display glue, and TFM math fontdimens without Computer Modern fallback constants.

## Loading Plain TeX

`\input` searches relative to the including file, `RUTEX_INPUT_PATH`, `TEXINPUTS`, generic fallback directories, and the built-in TeX tree discovery. An installed `plain.tex` loads its definitions, including `\patterns` and `\hyphenation` from `\input hyphen`:

```tex
\input plain
Hello, plain world!
\bye
```


`\bye` expands to `\par\vfill\supereject\end`. The page builder fills the final page, seeds box 255, executes `\plainoutput`, and ships the headline, page body, and footline. `\eject`, custom `\headline` and `\footline` definitions, and custom `\output` routines work through the same path.

The page builder emits pages at forced and natural breaks, preserves the remainder, carries split insert material across pages, and reports split marks. Edge cases in insert ratios and every page-builder diagnostic threshold remain partial.

## Hyphenation and Looseness

English words are hyphenated only after a format installs patterns. Override individual words without changing the pattern dictionary:

```tex
\hyphenation{hy-phen-ation exam-ple}
\hsize=120pt
\looseness=1 Check the resulting paragraph line count.\par
```

`\hyphenation` entries persist for the run. `\lefthyphenmin`, `\righthyphenmin`, `\language=0`, and `\looseness` follow group scope; `\looseness` resets after each paragraph.

## Fonts

A logical name such as `cmr10` must resolve to both `cmr10.tfm` and `cmr10.pfb`. Missing or malformed fonts are errors, and there is no fallback face.

```tex
\catcode`\{=1 \catcode`\}=2 \catcode`\$=3 \catcode`\&=4
\catcode`\#=6 \catcode`\^=7 \catcode`\_=8 \catcode`\~=13
\hsize=360pt \vsize=8.9in \baselineskip=12pt \parindent=0pt
\font\tenrm=cmr10 \font\tenbf=cmbx10 \font\tenit=cmti10
\def\bf{\tenbf} \def\it{\tenit}
\font\body=cmr10 at 11pt
\body Computer Modern text with {\bf bold words} and {\it italic words}.
```

Font bindings and layout assignments are local to `{...}` groups. `RenderOptions` controls explicit font directories and built-in TeX tree search. The workspace embeds no font binaries.

## Mathematics Example

Math families have no implicit fonts. Formats or documents assign fonts and define symbols explicitly:

```tex
\mathchardef\alpha="010B
\mathchardef\beta="010C
\mathchardef\sum="1350
\mathchardef\infty="0231
\mathchardef\le="3214
\def\sqrt{\radical"270370 }
$\alpha+\sum_{i=1}^{n}\beta_i\le\infty$
$$\left\{{a\over b}\middle|\overline{\sqrt{x+y}}\right\}\eqno(1)$$
```

Display math centers a block on `\hsize`, supports `\eqno`/`\leqno`, and uses assignable `\abovedisplayskip`, `\belowdisplayskip`, and short-display variants. TFM next-larger chains and extensible recipes drive delimiter and radical growth.

## Primitive Compatibility Matrix

`crates/rutex-primitives` records the 551 named primitives registered by an INITEX pdfTeX 1.40.29 baseline: 322 TeX82, 70 eTeX, and 159 pdfTeX extensions. Plain TeX and LaTeX macros are excluded.

Current coverage is 220 `Supported`, 105 `Partial`, 6 `Internal`, and 220 `Missing`.

```rust
use rutex_primitives::{Coverage, lookup, summary};

assert_eq!(lookup("\\hsize").unwrap().coverage, Coverage::Supported);
assert_eq!(lookup("\\pdfoutput").unwrap().origin.to_string(), "pdfTeX");
println!("{:?}", summary());
```

The remaining insert ratio/diagnostic edges, interaction/error-help and detailed tracing behavior, math noads, Unicode math shaping, OpenType fonts, and additional TeX82/eTeX primitives remain future work.

## Development

Run the full validation suite from the repository root:

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --offline -- -D warnings
RUSTDOCFLAGS='-D warnings' cargo doc --workspace --no-deps --offline --quiet
cargo test --workspace --offline
```

Use `cargo test --workspace --offline <name>` for a focused test. For output changes, inspect the generated PDF with `pdfinfo`, `mutool`, or a desktop reader. Generated `target/`, TeX auxiliary files, XDV files, and example PDFs are ignored by Git; `Cargo.lock` is committed.

## License

This repository is licensed under the **MIT + No Capture License (MITNC-1.1)**, maintained by [the-shop/mitnc](https://github.com/the-shop/mitnc). See [LICENSE](LICENSE) for the complete terms and the definition of an Excluded Party.

MITNC-1.1 is a source-available license, not an OSI-approved open-source license. `NC` means **No Capture**, not NonCommercial: commercial use, modification, sublicensing, and resale are permitted for licensees that are not Excluded Parties. The `LICENSE` file preserves the required copyright-management and SPDX notices.
