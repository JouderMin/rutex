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

use std::cell::RefCell;
use std::path::Path;
use std::rc::{Rc, Weak};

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
    Whatsit,
};
pub use rutex_fontdb::FontSearcher;
pub use rutex_macros::{Error, Position, Result, expand, lexer};
pub use rutex_primitives as primitives;

struct CatalogFontMetrics {
    catalog: RefCell<FontCatalog>,
}

struct AccumulatorQueries {
    accumulator: Weak<RefCell<layout::LayoutAccumulator>>,
    jobname: String,
}

impl expand::LayoutQueryProvider for AccumulatorQueries {
    fn integer(&self, name: &str) -> std::result::Result<Option<i32>, String> {
        let Some(accumulator) = self.accumulator.upgrade() else {
            return Ok(None);
        };
        accumulator
            .borrow_mut()
            .query_integer(name)
            .map_err(|error| error.to_string())
    }

    fn dimension(&self, name: &str) -> std::result::Result<Option<rutex_core::Scaled>, String> {
        let Some(accumulator) = self.accumulator.upgrade() else {
            return Ok(None);
        };
        accumulator
            .borrow_mut()
            .query_dimension(name)
            .map_err(|error| error.to_string())
    }

    fn take_ready_page(&self) -> std::result::Result<Option<(rutex_core::BoxNode, i32)>, String> {
        let Some(accumulator) = self.accumulator.upgrade() else {
            return Ok(None);
        };
        let page = accumulator.borrow_mut().take_ready_page();
        Ok(page.map(|(page, penalty)| {
            let node = layout::vbox_to_box_node(
                &page.content,
                BoxKind::Vertical,
                rutex_core::Scaled::ZERO,
                rutex_core::Scaled::ZERO,
                page.content.width,
            );
            (node, penalty)
        }))
    }

    fn take_ready_inserts(&self) -> std::result::Result<Vec<(u8, rutex_core::BoxNode)>, String> {
        let Some(accumulator) = self.accumulator.upgrade() else {
            return Ok(Vec::new());
        };
        Ok(accumulator.borrow_mut().take_ready_inserts())
    }

    fn ready_insert_penalties(&self) -> std::result::Result<i32, String> {
        let Some(accumulator) = self.accumulator.upgrade() else {
            return Ok(0);
        };
        Ok(accumulator.borrow().take_ready_insert_penalties())
    }

    fn tokens(&self, name: &str) -> std::result::Result<Option<Vec<lexer::Token>>, String> {
        let Some(accumulator) = self.accumulator.upgrade() else {
            return Ok(None);
        };
        Ok(accumulator.borrow().query_tokens(name))
    }

    fn jobname(&self) -> String {
        self.jobname.clone()
    }

    fn take_whatsits(&self) -> std::result::Result<Vec<rutex_core::Whatsit>, String> {
        let Some(accumulator) = self.accumulator.upgrade() else {
            return Ok(Vec::new());
        };
        Ok(accumulator.borrow_mut().take_shipped_whatsits())
    }
}

impl expand::FontMetricProvider for CatalogFontMetrics {
    fn fontdimen(
        &self,
        font: &expand::FontSpec,
        index: u8,
    ) -> std::result::Result<Option<rutex_core::Scaled>, String> {
        let mut catalog = self.catalog.borrow_mut();
        let (_, face, size) = layout::resolve_font(&mut catalog, font, Position::default())
            .map_err(|error| error.to_string())?;
        Ok(face.fontdimen(index, size))
    }
}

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
    typeset_in_dir_with_jobname(source, base_dir, None, options)
}

/// Typesets source with an explicit `\jobname`, resolving `\input` from `base_dir`.
pub fn typeset_in_dir_with_jobname(
    source: &str,
    base_dir: Option<&Path>,
    jobname: Option<&str>,
    options: &RenderOptions,
) -> Result<Document> {
    let mut diagnostics = DiagnosticSink::new();
    let accumulator = Rc::new(RefCell::new(layout::LayoutAccumulator::new(options)));
    let font_metrics = CatalogFontMetrics {
        catalog: RefCell::new(FontCatalog::new(options.clone())),
    };
    let layout_queries = AccumulatorQueries {
        accumulator: Rc::downgrade(&accumulator),
        jobname: jobname.unwrap_or("texput").to_owned(),
    };
    let mut session = expand::expand_source_in_dir_with_session_and_providers(
        source,
        base_dir,
        &mut |event| accumulator.borrow_mut().push(&event),
        &mut diagnostics,
        Some(Box::new(font_metrics)),
        Some(Box::new(layout_queries)),
    )?;
    let uses_output_routine = session.has_output_routine();
    if uses_output_routine {
        accumulator.borrow_mut().flush_final_page()?;
        session.flush_ready_pages(
            &mut |event| accumulator.borrow_mut().push(&event),
            &mut diagnostics,
        )?;
    }
    let accumulator = Rc::try_unwrap(accumulator)
        .ok()
        .expect("layout query provider holds only a weak reference");
    let accumulator = accumulator.into_inner();
    let mut document = if uses_output_routine {
        accumulator.finish_shipped()?
    } else {
        accumulator.finish()?
    };
    let whatsits = collect_document_whatsits(&document);
    session.apply_whatsits(&whatsits, &mut diagnostics)?;
    let mut collected = diagnostics.into_entries();
    collected.append(&mut document.diagnostics);
    if !uses_output_routine {
        collected.sort_by_key(|diagnostic| (diagnostic.position.line, diagnostic.position.column));
    }
    document.diagnostics = collected;
    document.log = render_document_log(&document.diagnostics);
    Ok(document)
}

fn collect_document_whatsits(document: &Document) -> Vec<rutex_core::Whatsit> {
    let mut output = Vec::new();
    for page in &document.pages {
        collect_vbox_whatsits(&page.content.items, &mut output);
        if let Some(folio) = &page.folio {
            collect_hbox_whatsits(&folio.items, &mut output);
        }
    }
    output
}

fn collect_hbox_whatsits(items: &[boxes::HItem], output: &mut Vec<rutex_core::Whatsit>) {
    for item in items {
        match item {
            boxes::HItem::Whatsit(whatsit) => output.push((**whatsit).clone()),
            boxes::HItem::Box { boxed, .. } => collect_hbox_whatsits(&boxed.items, output),
            boxes::HItem::VBox { boxed, .. } => collect_vbox_whatsits(&boxed.items, output),
            boxes::HItem::Adjustment(boxed) => collect_vbox_whatsits(&boxed.items, output),
            _ => {}
        }
    }
}

fn collect_vbox_whatsits(items: &[boxes::VItem], output: &mut Vec<rutex_core::Whatsit>) {
    for item in items {
        match item {
            boxes::VItem::Whatsit(whatsit) => output.push((**whatsit).clone()),
            boxes::VItem::HBox(line) => collect_hbox_whatsits(&line.items, output),
            boxes::VItem::VBox(inner) => collect_vbox_whatsits(&inner.items, output),
            boxes::VItem::Positioned { boxed, .. } => match boxed.as_ref() {
                boxes::VItem::HBox(line) => collect_hbox_whatsits(&line.items, output),
                boxes::VItem::VBox(inner) => collect_vbox_whatsits(&inner.items, output),
                other => collect_vbox_whatsits(std::slice::from_ref(other), output),
            },
            _ => {}
        }
    }
}

fn render_document_log(entries: &[Diagnostic]) -> String {
    let mut log = String::new();
    for entry in entries {
        let level = match entry.level {
            DiagnosticLevel::Message => "message",
            DiagnosticLevel::Log => "log",
            DiagnosticLevel::Warning => "warning",
            DiagnosticLevel::Error => "error",
        };
        log.push_str(&format!(
            "{}:{} [{}] {}\n",
            entry.position.line, entry.position.column, level, entry.message
        ));
    }
    log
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
