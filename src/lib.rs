//! A small, independent Rust implementation of TeX-style typesetting.
//!
//! The crate provides a TeX82-style engine with macro expansion, group scopes,
//! scaled-point boxes, Knuth-Plass line breaking, and TFM/Type 1 output in XDV
//! for conversion by `xdvipdfmx`. It starts in INITEX state: formats or
//! documents declare catcodes, layout parameters, fonts, and math macros.
//! Paragraph construction supports format-supplied Knuth-Liang patterns and
//! `\\looseness` retries. It is implemented from published layout ideas rather
//! than translated TeX source.

#![warn(missing_docs)]

use std::path::Path;

pub mod boxes;
pub mod fonts;
mod hyphenation;
pub mod layout;
pub mod linebreak;
pub mod xdv;

pub use fonts::{FontCatalog, FontError, FontFace, FontId, RenderOptions};
pub use layout::Document;
pub use rutex_core::{
    BoxKind, BoxNode, Diagnostic, DiagnosticLevel, DiagnosticSink, Mode, ModeStack, Node, NodeList,
};
pub use rutex_fontdb::FontSearcher;
pub use rutex_macros::{Error, Position, Result, expand, lexer};
pub use rutex_primitives as primitives;

/// Typesets source into pages and the font catalog needed to serialize them.
///
/// This is the full compilation pipeline before XDV serialization. Font
/// files are resolved lazily from the supplied options when selected by the
/// document. The core starts without a current font; source must declare and
/// select fonts before using text or math.
pub fn typeset(source: &str, options: &RenderOptions) -> Result<Document> {
    typeset_in_dir(source, None, options)
}

/// Typesets source, resolving `\input` relative to `base_dir` first.
pub fn typeset_in_dir(
    source: &str,
    base_dir: Option<&Path>,
    options: &RenderOptions,
) -> Result<Document> {
    let mut diagnostics = DiagnosticSink::new();
    let mut accumulator = layout::LayoutAccumulator::new(options);
    let mut session = expand::expand_source_in_dir_with_session(
        source,
        base_dir,
        &mut |event| accumulator.push(&event),
        &mut diagnostics,
    )?;
    let uses_output_routine = session.has_output_routine();
    let current_font = accumulator.current_font();
    let preliminary = accumulator.finish()?;
    let mut collected = diagnostics.into_entries();
    let mut document = if uses_output_routine {
        let mut output = layout::LayoutAccumulator::new(options);
        output.inherit_output_state(preliminary.fonts.clone(), preliminary.mag, current_font);
        let mut output_diagnostics = DiagnosticSink::new();
        for page in &preliminary.pages {
            let content = layout::vbox_to_box_node(
                &page.content,
                BoxKind::Vertical,
                rutex_core::Scaled::ZERO,
                rutex_core::Scaled::ZERO,
                page.content.width,
            );
            output.seed_box_register(255, content.clone());
            session.set_box_register(255, content);
            session
                .run_output_routine(&mut |event| output.push(&event), &mut output_diagnostics)?;
        }
        let mut shipped = output.finish_shipped()?;
        shipped
            .diagnostics
            .extend(output_diagnostics.into_entries());
        collected.extend(preliminary.diagnostics);
        shipped
    } else {
        preliminary
    };
    collected.append(&mut document.diagnostics);
    collected.sort_by_key(|diagnostic| (diagnostic.position.line, diagnostic.position.column));
    document.diagnostics = collected;
    Ok(document)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEST_CATCODES: &str = concat!(
        "\\catcode`\\{=1 \\catcode`\\}=2 \\catcode`\\$=3 \\catcode`\\&=4 ",
        "\\catcode`\\#=6 \\catcode`\\^=7 \\catcode`\\_=8 ",
        "\\catcode`\\~=13 \\catcode`\\@=11 ",
    );

    #[test]
    fn serializes_a_document_as_xdv() {
        let document = typeset(
            &format!("{TEST_CATCODES}\\font\\tenrm=cmr10\\font\\tenbf=cmbx10\\def\\rm{{\\tenrm}}\\def\\bf{{\\tenbf}}\\def\\name{{RuTeX}}\\bf \\name\\rm\\par Hello, world!\\bye"),
            &RenderOptions::default(),
        )
        .unwrap();
        let xdv = xdv::write_xdv(&document).unwrap();

        assert_eq!(&xdv[..2], &[247, 7]);
        assert!(xdv.windows(6).any(|bytes| bytes == b"cmbx10"));
        assert!(xdv.windows(5).any(|bytes| bytes == b"cmr10"));
    }

    #[test]
    fn collects_expansion_diagnostics_on_the_typeset_document() {
        let document = typeset(
            &format!("{TEST_CATCODES}\\message{{hello}}\\font\\tenrm=cmr10\\tenrm text"),
            &RenderOptions::default(),
        )
        .unwrap();

        assert!(document.diagnostics.iter().any(|diagnostic| {
            diagnostic.level == DiagnosticLevel::Message && diagnostic.message == "hello"
        }));
    }

    #[test]
    fn merges_expansion_and_layout_diagnostics_in_source_order() {
        let document = typeset(
            &format!("{TEST_CATCODES}\\font\\tenrm=cmr10 \\tenrm \\message{{before}}\\hbox{{x\\showlists}}\\message{{after}}\\bye"),
            &RenderOptions::default(),
        )
        .unwrap();
        let messages: Vec<&str> = document
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.level == DiagnosticLevel::Message)
            .map(|diagnostic| diagnostic.message.as_str())
            .collect();

        assert_eq!(messages.first().copied(), Some("before"));
        assert!(
            messages
                .iter()
                .any(|message| message.contains("restricted horizontal mode"))
        );
        assert_eq!(messages.last().copied(), Some("after"));
    }

    #[test]
    fn layout_consumes_events_during_expansion() {
        let error = typeset("ok\n\\unknown", &RenderOptions::default()).unwrap_err();

        assert!(error.message().contains("no font selected"), "{}", error);
    }

    #[test]
    fn custom_output_routine_receives_page_material_in_box_255() {
        let document = typeset(
            &format!(
                "{TEST_CATCODES}\\hsize=360pt \\vsize=100pt \\font\\tenrm=cmr10 \\tenrm \\output{{\\ifvoid255\\message{{OUTPUT-VOID}}\\else\\message{{OUTPUT-BOX}}\\fi\\shipout\\vbox{{\\unvbox255}}}}Hello custom output.\\bye"
            ),
            &RenderOptions::default(),
        )
        .unwrap();

        assert_eq!(document.pages.len(), 1);
        assert!(!document.pages[0].content.items.is_empty());
        assert!(document.diagnostics.iter().any(|diagnostic| {
            diagnostic.level == DiagnosticLevel::Message && diagnostic.message == "OUTPUT-BOX"
        }));
    }

    #[test]
    fn installed_plain_format_can_typeset_a_minimal_document() {
        match typeset(
            "\\input plain\nHello, plain world!\n\\bye",
            &RenderOptions::default(),
        ) {
            Ok(document) => {
                assert_eq!(document.pages.len(), 1);
                assert!(!document.fonts.is_empty());
                assert_eq!(&xdv::write_xdv(&document).unwrap()[..2], &[247, 7]);
            }
            Err(error) if error.message().contains("cannot find input file 'plain'") => {}
            Err(error) => panic!("plain.tex failed to typeset: {error}"),
        }
    }
}
