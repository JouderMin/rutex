use rutex::boxes::{HBox, HItem, Scaled, VBox, VItem};
use rutex::{Document, RenderOptions, typeset};

const SETUP: &str = r"\catcode123=1 \catcode125=2 \catcode`\{=1 \catcode`\}=2
\catcode`\&=4 \catcode`\#=6 \catcode`\$=3 \hsize=200pt \vsize=400pt
\baselineskip=12pt \parfillskip=0pt plus 1fil \font\body=cmr10
\font\bold=cmbx10 \def\bf{\bold} \body";

fn typeset_source(source: &str) -> Document {
    typeset(
        &format!("{SETUP}\n{source}\n\\end"),
        &RenderOptions::default(),
    )
    .unwrap()
}

fn messages(document: &Document) -> Vec<&str> {
    document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect()
}

fn halign_page(document: &Document) -> &VBox {
    &document
        .pages
        .first()
        .expect("document has at least one page")
        .content
}

fn find_inline_alignment_in_items(items: &[HItem]) -> Option<&HBox> {
    for item in items {
        match item {
            HItem::Box { boxed, .. } => {
                if boxed
                    .items
                    .iter()
                    .any(|item| matches!(item, HItem::VBox { .. }))
                {
                    return Some(boxed);
                }
                if let Some(found) = find_inline_alignment_in_items(&boxed.items) {
                    return Some(found);
                }
            }
            HItem::VBox { boxed, .. } => {
                for item in &boxed.items {
                    if let VItem::HBox(line) = item
                        && let Some(found) = find_inline_alignment_in_items(&line.items)
                    {
                        return Some(found);
                    }
                }
            }
            _ => {}
        }
    }
    None
}

fn valign_box(document: &Document) -> &HBox {
    for page in &document.pages {
        for item in &page.content.items {
            if let VItem::HBox(line) = item
                && let Some(found) = find_inline_alignment_in_items(&line.items)
            {
                return found;
            }
        }
    }
    panic!("document does not contain a materialized valign box")
}

fn row_boxes(vbox: &VBox) -> Vec<&HBox> {
    vbox.items
        .iter()
        .filter_map(|item| match item {
            VItem::HBox(line) => Some(line),
            _ => None,
        })
        .collect()
}

fn box_cells(row: &HBox) -> Vec<&HBox> {
    row.items
        .iter()
        .filter_map(|item| match item {
            HItem::Box { boxed, .. } => Some(boxed.as_ref()),
            _ => None,
        })
        .collect()
}

fn row_tabskips(row: &HBox) -> Vec<Scaled> {
    row.items
        .iter()
        .filter_map(|item| match item {
            HItem::OrderedGlue(glue)
                if glue.stretch == Scaled::ZERO && glue.shrink == Scaled::ZERO =>
            {
                Some(glue.width)
            }
            HItem::Glue(glue) if glue.stretch == Scaled::ZERO && glue.shrink == Scaled::ZERO => {
                Some(glue.width)
            }
            _ => None,
        })
        .collect()
}

fn column_tabskips(column: &VBox) -> Vec<Scaled> {
    column
        .items
        .iter()
        .filter_map(|item| match item {
            VItem::OrderedGlue(glue) => Some(glue.width),
            VItem::Glue(glue) => Some(glue.width),
            _ => None,
        })
        .collect()
}

fn collect_glyphs_in_items(items: &[HItem], output: &mut Vec<(u8, u32)>) {
    for item in items {
        match item {
            HItem::Glyph(glyph) => output.push((glyph.code, glyph.font.index() as u32)),
            HItem::Box { boxed, .. } => collect_glyphs_in_items(&boxed.items, output),
            HItem::VBox { boxed, .. } => {
                for item in &boxed.items {
                    match item {
                        VItem::HBox(line) => collect_glyphs_in_items(&line.items, output),
                        VItem::VBox(inner) => {
                            for item in &inner.items {
                                if let VItem::HBox(line) = item {
                                    collect_glyphs_in_items(&line.items, output);
                                } else if let VItem::VBox(inner) = item {
                                    for item in &inner.items {
                                        if let VItem::HBox(line) = item {
                                            collect_glyphs_in_items(&line.items, output);
                                        }
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}

#[test]
fn halign_fits_columns_and_uses_preamble_tabskip_boundaries() {
    let document =
        typeset_source(r"\halign{\hfil#\hfil\tabskip=20pt&#\tabskip=30pt\cr A&B\cr CCC&D\cr}");
    let rows = row_boxes(halign_page(&document));
    assert_eq!(rows.len(), 2);
    // cmr10 widths for CCC (3 * C) and D, plus 20pt and 30pt tabskip.
    assert_eq!(rows[0].width.raw(), 5_197_375);
    assert_eq!(rows[1].width, rows[0].width);
    for row in rows {
        assert_eq!(
            row_tabskips(row),
            vec![
                Scaled::ZERO,
                Scaled::whole_points(20),
                Scaled::whole_points(30)
            ]
        );
        let cells = box_cells(row);
        assert_eq!(cells.len(), 2);
        assert_eq!(cells[0].width.raw(), 1_419_951);
        assert_eq!(cells[1].width.raw(), 500_624);
    }
}

#[test]
fn omit_skips_the_template_but_still_contributes_to_column_width() {
    let document =
        typeset_source(r"\halign{\hfil#\hfil&#\hfil\tabskip=10pt\cr\omit WWWW&A\cr B&C\cr}");
    let rows = row_boxes(halign_page(&document));
    let first = box_cells(rows[0]);
    let second = box_cells(rows[1]);
    assert_eq!(first[0].width, second[0].width);
    assert!(first[0].width > Scaled::whole_points(28));
    let first_kinds = first[0]
        .items
        .iter()
        .map(|item| matches!(item, HItem::OrderedGlue(_) | HItem::Glue(_)))
        .collect::<Vec<_>>();
    assert!(!first_kinds[0], "\\omit must omit the alignment template");
    assert!(
        second[0]
            .items
            .iter()
            .any(|item| matches!(item, HItem::OrderedGlue(_) | HItem::Glue(_)))
    );
}

#[test]
fn span_uses_the_joint_column_space_including_internal_tabskip() {
    let document = typeset_source(
        r"\halign{\hfil#\hfil\tabskip=10pt&\hfil#\hfil\tabskip=20pt\cr
            \omit\span\omit\hfil A\hfil\cr CCC&D\cr}",
    );
    let rows = row_boxes(halign_page(&document));
    let normal_cells = box_cells(rows[1]);
    let spanned = box_cells(rows[0]);
    assert_eq!(spanned.len(), 1);
    let expected = normal_cells[0].width + Scaled::whole_points(10) + normal_cells[1].width;
    assert_eq!(spanned[0].width, expected);
    assert_eq!(rows[0].width, rows[1].width);
    assert_eq!(
        row_tabskips(rows[0]),
        vec![Scaled::ZERO, Scaled::whole_points(20)]
    );
    let glyphs: Vec<u8> = spanned[0]
        .items
        .iter()
        .filter_map(|item| match item {
            HItem::Glyph(glyph) => Some(glyph.code),
            _ => None,
        })
        .collect();
    assert_eq!(glyphs, vec![b'A']);
}

#[test]
fn long_span_expands_the_last_column_without_shrinking_word_spaces() {
    let document = typeset_source(
        r"\halign{\hfil#\hfil&\hfil#\hfil\tabskip=10pt\cr
            \omit\span\omit\hfil A B C\hfil\cr D&E\cr}",
    );
    let rows = row_boxes(halign_page(&document));
    let normal = box_cells(rows[1]);
    let spanned = box_cells(rows[0]);
    assert_eq!(spanned.len(), 1);
    assert!(spanned[0].width > Scaled::whole_points(28));
    assert!(normal[1].width > Scaled::whole_points(15));
    assert_eq!(spanned[0].width, normal[0].width + normal[1].width);
    let space_widths: Vec<Scaled> = spanned[0]
        .items
        .iter()
        .filter_map(|item| match item {
            HItem::Glue(glue) => Some(glue.width),
            _ => None,
        })
        .collect();
    assert_eq!(space_widths, vec![Scaled::from_sp(218_454); 2]);
}

#[test]
fn plain_multispan_expansion_spans_and_omits_repeated_templates() {
    let document = typeset_source(
        r"\countdef\mscount=10
          \def\multispan#1{\omit \mscount#1\relax\msloop}
          \def\msloop{\ifnum\mscount>1 \span\omit\advance\mscount by-1 \msloop\fi}
          \halign{\hfil#\hfil&\hfil#\hfil\tabskip=10pt\cr
            \multispan2{\hfil A B\hfil}\cr CCC&D\cr}",
    );
    let rows = row_boxes(halign_page(&document));
    let normal = box_cells(rows[1]);
    let spanned = box_cells(rows[0]);
    assert_eq!(spanned.len(), 1);
    assert_eq!(spanned[0].width, normal[0].width + normal[1].width);
    let text: String = spanned[0]
        .items
        .iter()
        .filter_map(|item| match item {
            HItem::Glyph(glyph) => char::from(glyph.code).into(),
            _ => None,
        })
        .collect();
    assert_eq!(text, "AB");
}

#[test]
fn halign_and_valign_apply_to_and_spread_dimensions() {
    let stretched = typeset_source(
        r"\tabskip=0pt plus 1fil
          \halign to 100pt{\hfil#\hfil&#\cr A&B\cr}",
    );
    let rows = row_boxes(halign_page(&stretched));
    assert_eq!(rows[0].width, Scaled::whole_points(100));

    let spread = typeset_source(r"\halign spread 10pt{\hfil#\hfil&#\cr A&B\cr CCC&D\cr}");
    let rows = row_boxes(halign_page(&spread));
    assert_eq!(rows[0].width, Scaled::from_sp(1_920_575 + 655_360));

    let vertical =
        typeset_source(r"\valign to 30pt{\vfil#\vfil\cr \vbox{\hbox{A}}\cr \vbox{\hbox{B}}\cr}");
    let alignment = valign_box(&vertical);
    let columns: Vec<&VBox> = alignment
        .items
        .iter()
        .filter_map(|item| match item {
            HItem::VBox { boxed, .. } => Some(boxed.as_ref()),
            _ => None,
        })
        .collect();
    assert!(!columns.is_empty());
    assert!(
        columns
            .iter()
            .all(|column| column.height == Scaled::whole_points(30))
    );
}

#[test]
fn noalign_material_and_everycr_execute_between_rows() {
    let document = typeset_source(
        r"\count0=0
          \everycr{\global\advance\count0 by1\message{cr}}
          \halign{#\cr A\cr\noalign{\kern5pt} B\cr C\cr}
          \message{rows=\the\count0}",
    );
    let messages = messages(&document);
    assert_eq!(
        messages.iter().filter(|message| **message == "cr").count(),
        3
    );
    assert!(messages.contains(&"rows=3"), "{messages:?}");
    let alignment = halign_page(&document);
    assert_eq!(row_boxes(alignment).len(), 3);
    let kern_position = alignment
        .items
        .iter()
        .position(|item| matches!(item, VItem::Kern(width) if *width == Scaled::whole_points(5)))
        .expect("\\noalign kern must be spliced into the alignment box");
    assert!(kern_position > 0);
    assert!(matches!(alignment.items[kern_position + 1], VItem::Glue(_)));
}

#[test]
fn alignment_groups_restore_tabskip_and_nested_alignments_materialize() {
    let document = typeset_source(
        r"\tabskip=7pt
          \halign{#\cr
            {\bf X}\vbox{\halign{#\cr Y\cr}}Z\cr
            W\cr
          }
          \message{restored=\the\tabskip}",
    );
    assert_eq!(messages(&document), ["restored=7.0pt"]);
    let rows = row_boxes(halign_page(&document));
    assert_eq!(rows.len(), 2);
    let mut row1 = Vec::new();
    collect_glyphs_in_items(&rows[0].items, &mut row1);
    let mut row2 = Vec::new();
    collect_glyphs_in_items(&rows[1].items, &mut row2);
    let codes: Vec<u8> = row1.iter().map(|(code, _)| *code).collect();
    assert_eq!(codes, vec![b'X', b'Y', b'Z']);
    assert_eq!(row2[0].0, b'W');
    assert_ne!(row1[0].1, row1[2].1, "bold X must not leak into Z");
    assert_eq!(
        row1[2].1, row2[0].1,
        "body font must resume after the cell group"
    );
}

#[test]
fn bgroup_egroup_can_delimit_an_alignment_like_plain_tex() {
    let document = typeset_source(
        r"\let\bgroup={\let\egroup=}
          \setbox0=\vbox{\halign\bgroup#\cr A\cr\egroup}
          \ifdim\wd0>0pt \message{delimited=ok}\else\message{delimited=bad}\fi",
    );
    assert_eq!(messages(&document), ["delimited=ok"]);
}

#[test]
fn valign_packs_materialized_vertical_cells_into_columns() {
    let document = typeset_source(
        r"\valign{\vfil#\vfil\tabskip=5pt&\vfil#\vfil\tabskip=10pt\cr
            \vbox{\hbox{A}}&\vbox{\hbox{CCC}}\cr
            \vbox{\hbox{DDDD}}&\vbox{\hbox{B}}\cr}",
    );
    let alignment = valign_box(&document);
    let columns: Vec<&VBox> = alignment
        .items
        .iter()
        .filter_map(|item| match item {
            HItem::VBox { boxed, .. } => Some(boxed.as_ref()),
            _ => None,
        })
        .collect();
    assert_eq!(columns.len(), 2);
    assert!(
        columns[1].width > columns[0].width,
        "column widths: {:?}",
        columns
            .iter()
            .map(|column| column.width)
            .collect::<Vec<_>>()
    );
    assert_eq!(columns[0].height, columns[1].height);
    assert_eq!(
        alignment
            .items
            .iter()
            .filter(|item| matches!(item, HItem::VBox { .. }))
            .count(),
        2
    );
    for column in columns {
        assert_eq!(
            column_tabskips(column),
            vec![
                Scaled::ZERO,
                Scaled::whole_points(5),
                Scaled::whole_points(10)
            ]
        );
    }
}

#[test]
fn malformed_alignment_boundaries_report_errors() {
    for (source, expected) in [
        (r"\halign{#\cr A&B\cr}", "extra alignment tab"),
        (r"\halign{#&#\cr A\cr", "alignment cell"),
        (r"\cr", "misplaced"),
        (r"\noalign{A}", "misplaced"),
        (r"\halign#", "braced preamble"),
    ] {
        let result = typeset(
            &format!("{SETUP}\n{source}\n\\end"),
            &RenderOptions::default(),
        );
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
