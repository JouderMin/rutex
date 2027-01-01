use rutex::boxes::{HItem, VItem};
use rutex::{Document, RenderOptions, typeset};

const PRELUDE: &str = include_str!("fixtures/plain-test-format.tex");

fn typeset_math(source: &str) -> Document {
    typeset(
        &format!("{PRELUDE}\n\\tenrm\n{source}\n\\end"),
        &RenderOptions::default(),
    )
    .unwrap()
}

fn messages(document: &Document) -> Vec<&str> {
    document
        .diagnostics
        .iter()
        .filter(|entry| entry.level == rutex::DiagnosticLevel::Message)
        .map(|entry| entry.message.as_str())
        .collect()
}

fn collect_penalties(items: &[HItem], output: &mut Vec<i32>) {
    for item in items {
        match item {
            HItem::Penalty(value) => output.push(*value),
            HItem::Box { boxed, .. } => collect_penalties(&boxed.items, output),
            HItem::VBox { boxed, .. } => {
                for item in &boxed.items {
                    if let VItem::HBox(line) = item {
                        collect_penalties(&line.items, output);
                    }
                }
            }
            _ => {}
        }
    }
}

fn collect_glyphs(items: &[HItem], output: &mut Vec<u8>) {
    for item in items {
        match item {
            HItem::Glyph(glyph) => output.push(glyph.code),
            HItem::Box { boxed, .. } => collect_glyphs(&boxed.items, output),
            HItem::VBox { boxed, .. } => {
                for item in &boxed.items {
                    match item {
                        VItem::HBox(line) => collect_glyphs(&line.items, output),
                        VItem::VBox(inner) => {
                            for item in &inner.items {
                                if let VItem::HBox(line) = item {
                                    collect_glyphs(&line.items, output);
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
fn generalized_fractions_record_and_render_delimiters() {
    let events = rutex_macros::expand_source(&format!(
        "{PRELUDE}\n\\tenrm\n${{a\\overwithdelims()b}}+{{c\\atopwithdelims[]d}}+{{e\\abovewithdelims()3pt f}}$"
    ))
    .unwrap();
    let list = events
        .iter()
        .find_map(|event| match event {
            rutex_macros::Event::Math(math) => Some(&math.list),
            _ => None,
        })
        .unwrap();
    let mut fractions = Vec::new();
    fn walk<'a>(list: &'a rutex_math::MathList, out: &mut Vec<&'a rutex_math::MathNode>) {
        for node in &list.nodes {
            match node {
                rutex_math::MathNode::Fraction { .. } => out.push(node),
                rutex_math::MathNode::Group(body) => walk(body, out),
                _ => {}
            }
        }
    }
    walk(list, &mut fractions);
    assert_eq!(fractions.len(), 3);
    let fields: Vec<_> = fractions
        .iter()
        .map(|node| match node {
            rutex_math::MathNode::Fraction {
                bar,
                thickness_sp,
                left_delimiter,
                right_delimiter,
                ..
            } => (
                *bar,
                *thickness_sp,
                left_delimiter.map(|delimiter| delimiter.small_code),
                right_delimiter.map(|delimiter| delimiter.small_code),
            ),
            _ => unreachable!(),
        })
        .collect();
    assert_eq!(
        fields,
        vec![
            (true, None, Some(b'('), Some(b')')),
            (false, None, Some(b'['), Some(b']')),
            (true, Some(3 * 65_536), Some(b'('), Some(b')'))
        ]
    );

    let document =
        typeset_math(r"$${a\overwithdelims()b}+{c\atopwithdelims[]d}+{e\abovewithdelims()3pt f}$$");
    let undelimited = typeset_math(r"$${a\over b}+{c\atop d}+{e\above3pt f}$$");
    let mut glyphs = Vec::new();
    for page in &document.pages {
        for item in &page.content.items {
            if let VItem::HBox(line) = item {
                collect_glyphs(&line.items, &mut glyphs);
            }
        }
    }
    let mut undelimited_glyphs = Vec::new();
    for page in &undelimited.pages {
        for item in &page.content.items {
            if let VItem::HBox(line) = item {
                collect_glyphs(&line.items, &mut undelimited_glyphs);
            }
        }
    }
    assert!(
        glyphs.len() >= undelimited_glyphs.len() + 6,
        "delimited={} undelimited={}",
        glyphs.len(),
        undelimited_glyphs.len()
    );
    let mut line_bars = 0;
    fn count_rules(items: &[HItem]) -> usize {
        items
            .iter()
            .map(|item| match item {
                HItem::Rule { .. } => 1,
                HItem::Box { boxed, .. } => count_rules(&boxed.items),
                HItem::VBox { boxed, .. } => boxed
                    .items
                    .iter()
                    .filter_map(|item| match item {
                        VItem::HBox(line) => Some(count_rules(&line.items)),
                        _ => None,
                    })
                    .sum(),
                _ => 0,
            })
            .sum()
    }
    for page in &document.pages {
        for item in &page.content.items {
            if let VItem::HBox(line) = item {
                line_bars += count_rules(&line.items);
            }
        }
    }
    assert_eq!(line_bars, 2);
}

#[test]
fn mathsurround_adds_symmetric_inline_kerns_and_restores_by_group() {
    let document = typeset_math(
        r"\setbox0=\hbox{$x$}
          \setbox1=\hbox{\mathsurround=5pt $x$}
          \dimen1=\wd1 \advance\dimen1 -\wd0
          \message{delta=\the\dimen1}
          {\mathsurround=3pt}\message{restored=\the\mathsurround}",
    );
    assert_eq!(messages(&document), ["delta=10.0pt", "restored=0.0pt"]);
}

#[test]
fn bin_and_relation_penalties_reach_inline_math_items() {
    let document = typeset_math(
        r"\binoppenalty=123 \relpenalty=456
          \message{penalties=\the\binoppenalty/\the\relpenalty}
          $a+b=c$",
    );
    assert_eq!(messages(&document), ["penalties=123/456"]);
    let mut penalties = Vec::new();
    for page in &document.pages {
        for item in &page.content.items {
            if let VItem::HBox(line) = item {
                collect_penalties(&line.items, &mut penalties);
            }
        }
    }
    assert!(penalties.contains(&123), "{penalties:?}");
    assert!(penalties.contains(&456), "{penalties:?}");
}

#[test]
fn math_parameters_round_trip_with_group_scope() {
    let document = typeset_math(
        r"\delimiterfactor=901 \delimitershortfall=5pt
          \nulldelimiterspace=1.2pt \scriptspace=.5pt
          \displaywidth=123pt \displayindent=7pt
          \message{a=\the\delimiterfactor/\the\delimitershortfall/\the\nulldelimiterspace/\the\scriptspace}
          {\delimiterfactor=777 \scriptspace=2pt}
          \message{b=\the\delimiterfactor/\the\scriptspace}
          $$\message{c=\the\displaywidth/\the\displayindent}x$$",
    );
    assert_eq!(
        messages(&document),
        ["a=901/5.0pt/1.2pt/0.5pt", "b=901/0.5pt", "c=123.0pt/7.0pt"]
    );
}

#[test]
fn plain_style_math_alignments_and_horizontal_glue_work_without_plain_format() {
    let document = typeset_math(
        r"\def\zskip{0pt} \def\z{0pt}
          \def\ialign{\everycr{}\tabskip\zskip\halign}
          \def\mth{\mathsurround\z}
          \def\null{}
          \def\,{\mkern3mu}
          \def\strut{}
          \def\eqtest#1{\null\,\vcenter{\mth\ialign{\strut\hfil$\displaystyle{##}$&$\displaystyle{{}##}$\hfil\crcr#1\crcr}}\,}
          \def\dlines#1{\ialign{\hbox to\displaywidth{$\hfil\displaystyle##\hfil$}\crcr#1\crcr}}
          $$\eqtest{a&b\cr c&d\cr}$$
          $$\dlines{e\cr f\cr}$$
          $g\noboundary h$",
    );
    assert!(!document.pages.is_empty());
    let mut glyphs = Vec::new();
    for page in &document.pages {
        for item in &page.content.items {
            if let VItem::HBox(line) = item {
                collect_glyphs(&line.items, &mut glyphs);
            }
        }
    }
    for character in b"abcdefgh" {
        assert!(glyphs.contains(character), "missing {character}");
    }
}

#[test]
fn noboundary_is_math_only() {
    let error = typeset(
        &format!("{PRELUDE}\n\\tenrm\\noboundary\\end"),
        &RenderOptions::default(),
    )
    .unwrap_err();
    assert!(error.message().contains("only allowed inside math mode"));
}
