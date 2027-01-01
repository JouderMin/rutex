use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use rutex::{DiagnosticLevel, Document, RenderOptions, boxes::HItem, typeset_in_dir_with_jobname};

const SETUP: &str = r"\catcode123=1 \catcode125=2 \catcode`\{=1 \catcode`\}=2
\hsize=200pt \vsize=400pt \baselineskip=12pt \parfillskip=0pt plus 1fil
\font\body=cmr10 \body";

fn temp_directory(label: &str) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let directory = std::env::temp_dir().join(format!(
        "rutex-{label}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ));
    fs::create_dir_all(&directory).unwrap();
    directory
}

fn typeset_in(directory: &Path, source: &str) -> rutex::Result<Document> {
    typeset_in_dir_with_jobname(
        &format!("{SETUP}\n{source}\n\\end"),
        Some(directory),
        Some("sample-job"),
        &RenderOptions::default(),
    )
}

fn messages(document: &Document) -> Vec<&str> {
    document
        .diagnostics
        .iter()
        .filter(|entry| entry.level == DiagnosticLevel::Message)
        .map(|entry| entry.message.as_str())
        .collect()
}

#[test]
fn jobname_and_endinput_follow_input_boundaries() {
    let directory = temp_directory("endinput");
    fs::write(
        directory.join("child.tex"),
        "child \\endinput same-line\nignored-next\n",
    )
    .unwrap();
    let document = typeset_in(
        &directory,
        r"\message{job=\jobname}
          before\input{child.tex} after",
    )
    .unwrap();
    assert_eq!(messages(&document), ["job=sample-job"]);
    let text: String = document
        .pages
        .iter()
        .flat_map(|page| &page.content.items)
        .filter_map(|item| match item {
            rutex::boxes::VItem::HBox(line) => Some(
                line.items
                    .iter()
                    .filter_map(|item| match item {
                        HItem::Glyph(glyph) => Some(char::from(glyph.code)),
                        _ => None,
                    })
                    .collect::<String>(),
            ),
            _ => None,
        })
        .collect();
    assert!(text.contains("beforechild"), "{text}");
    assert!(text.contains("same-line"), "{text}");
    assert!(text.contains("after"), "{text}");
    assert!(!text.contains("ignored-next"), "{text}");
}

#[test]
fn input_streams_read_lines_track_eof_and_close() {
    let directory = temp_directory("input-stream");
    fs::write(directory.join("lines.txt"), "alpha beta\ngamma\n").unwrap();
    let document = typeset_in(
        &directory,
        r"\openin0=lines.txt
          \ifeof0\message{open=true}\else\message{open=false}\fi
          \read0 to\a
          \ifeof0\message{one=true}\else\message{one=false}\fi
          \message{a=[\a]}
          \read0 to\b
          \ifeof0\message{two=true}\else\message{two=false}\fi
          \message{b=[\b]}
          \read0 to\c
          \ifeof0\message{three=true}\else\message{three=false}\fi
          \message{c=\meaning\c}
          \closein0
          \ifeof0\message{close=true}\else\message{close=false}\fi
          text",
    )
    .unwrap();
    let messages = messages(&document);
    assert_eq!(messages[0], "open=false");
    assert_eq!(messages[1], "one=false");
    assert!(messages[2].contains("alpha beta"), "{messages:?}");
    assert_eq!(messages[3], "two=false");
    assert!(messages[4].contains("gamma"), "{messages:?}");
    assert_eq!(messages[5], "three=true");
    assert!(messages[6].contains("\\par"), "{messages:?}");
    assert_eq!(messages[7], "close=true");
}

#[test]
fn missing_input_files_set_eof_and_report_a_warning() {
    let directory = temp_directory("missing-input");
    let document = typeset_in(
        &directory,
        r"\openin0=not-there.txt
          \ifeof0\message{eof=true}\else\message{eof=false}\fi
          text",
    )
    .unwrap();
    assert_eq!(messages(&document), ["eof=true"]);
    assert!(
        document
            .diagnostics
            .iter()
            .any(|entry| entry.level == DiagnosticLevel::Warning
                && entry.message.contains("cannot open input file"))
    );
}

#[test]
fn immediate_and_delayed_writes_observe_different_macro_values() {
    let directory = temp_directory("output-stream");
    let document = typeset_in(
        &directory,
        r"\immediate\openout1=immediate.txt
          \openout2=delayed.txt
          \count0=1
          \write2{delayed=\the\count0}
          \count0=2
          \immediate\write1{immediate=\the\count0}
          \closeout2
          \immediate\closeout1
          X",
    )
    .unwrap();
    assert!(!document.pages.is_empty());
    assert_eq!(
        fs::read_to_string(directory.join("immediate.txt")).unwrap(),
        "immediate=2\n"
    );
    assert_eq!(
        fs::read_to_string(directory.join("delayed.txt")).unwrap(),
        "delayed=1\n"
    );
}

#[test]
fn delayed_writes_run_when_a_page_ships_before_later_source_reads() {
    let directory = temp_directory("shipout-sync");
    let document = typeset_in(
        &directory,
        r"\output={\shipout\box255}
          \openout1=shipped.txt
          \write1{ready}
          A\par\vfill\penalty-10000
          \openin2=shipped.txt
          \read2 to\line
          \message{read=[\line]}
          B",
    )
    .unwrap();
    assert!(
        messages(&document)
            .iter()
            .any(|message| message.contains("read=[ready"))
    );
    assert!(!document.pages.is_empty());
}

#[test]
fn unshipped_boxes_do_not_execute_delayed_file_operations() {
    let directory = temp_directory("unshipped");
    typeset_in(
        &directory,
        r"\immediate\openout3=unshipped.txt
          \setbox0=\hbox{\write3{never}}
          \immediate\closeout3
          \setbox1=\hbox{\openout4=never-created.txt \write4{never}}
          X",
    )
    .unwrap();
    assert_eq!(
        fs::read_to_string(directory.join("unshipped.txt")).unwrap(),
        ""
    );
    assert!(!directory.join("never-created.txt").exists());
}

#[test]
fn specials_survive_layout_and_serialize_as_xdv_xxx_instructions() {
    let directory = temp_directory("special");
    let document = typeset_in(&directory, r"\special{top}A\special{inline}B").unwrap();
    let xdv = rutex::xdv::write_xdv(&document).unwrap();
    for payload in [b"top".as_slice(), b"inline".as_slice()] {
        let mut instruction = vec![239, payload.len() as u8];
        instruction.extend_from_slice(payload);
        assert!(
            xdv.windows(instruction.len())
                .any(|window| window == instruction),
            "missing special {payload:?}"
        );
    }
    let top = xdv.windows(3).position(|window| window == b"top").unwrap();
    let inline = xdv
        .windows(6)
        .position(|window| window == b"inline")
        .unwrap();
    assert!(top < inline);
}

#[test]
fn show_and_log_writes_are_recorded_without_becoming_terminal_messages() {
    let directory = temp_directory("diagnostics");
    let document = typeset_in(
        &directory,
        r"\def\foo{bar}
          \show\foo
          \immediate\write16{terminal-message}
          \immediate\write17{log-only}
          X",
    )
    .unwrap();
    let messages = messages(&document);
    assert!(
        messages
            .iter()
            .any(|message| message.contains("\\foo=macro"))
    );
    assert!(messages.contains(&"terminal-message"));
    assert!(!messages.contains(&"log-only"));
    assert!(document.log.contains("log-only"));
    assert!(
        document
            .diagnostics
            .iter()
            .any(|entry| entry.level == DiagnosticLevel::Log && entry.message == "log-only")
    );
}

#[test]
fn tracing_commands_and_macros_emit_transcript_entries() {
    let directory = temp_directory("tracing");
    let document = typeset_in(
        &directory,
        r"\def\foo{bar}
          \tracingmacros=1
          \foo
          \tracingmacros=0
          \tracingcommands=1
          \count0=1
          \tracingcommands=0
          X",
    )
    .unwrap();
    assert!(
        document
            .diagnostics
            .iter()
            .any(|entry| entry.message.starts_with("\\foo->"))
    );
    assert!(
        document
            .diagnostics
            .iter()
            .any(|entry| entry.message.contains(": \\count"))
    );
}

#[test]
fn errhelp_attaches_help_and_interactionmode_is_validated() {
    let directory = temp_directory("errhelp");
    let error = typeset_in(
        &directory,
        r"\errhelp{check the input}\errmessage{broken input} X",
    )
    .unwrap_err();
    assert_eq!(error.message(), "broken input");
    assert_eq!(error.help(), Some("check the input"));

    let document = typeset_in(
        &directory,
        r"\interactionmode=2 \message{mode=\the\interactionmode} X",
    )
    .unwrap();
    assert_eq!(messages(&document), ["mode=2"]);
    let invalid = typeset_in(&directory, r"\interactionmode=4 X").unwrap_err();
    assert!(invalid.message().contains("between 0 and 3"));
}

#[test]
fn file_stream_numbers_are_validated() {
    let directory = temp_directory("stream-errors");
    for (source, expected) in [
        (r"\openin16=x", "between 0 and 15"),
        (r"\openout16=x", "between 0 and 15"),
        (r"\closein16", "between 0 and 15"),
        (r"\closeout16", "between 0 and 15"),
        (r"\read16 to\x", "between 0 and 15"),
        (r"\immediate\write18{x}", "-1, 0 through 17"),
        (r"\immediate\write0{x}", "not open"),
        (r"\immediate\closeout0", "not open"),
    ] {
        let result = typeset_in(&directory, source);
        let error = match result {
            Ok(_) => panic!("{source}: expected an error ({expected})"),
            Err(error) => error,
        };
        assert!(
            error.message().contains(expected) || error.to_string().contains(expected),
            "{source}: {error}"
        );
    }
}
