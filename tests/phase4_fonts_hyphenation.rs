use rutex::{RenderOptions, typeset};

fn messages(document: &rutex::Document) -> Vec<&str> {
    document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect()
}

#[test]
fn char_fontname_and_nullfont_follow_tex_text_semantics() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=200pt
\baselineskip=12pt \parfillskip=0pt plus 1fil \font\body=cmr10 \body
\setbox0=\hbox{\char65}\setbox1=\hbox{A}
\ifdim\wd0=\wd1 \message{char=ok}\else\message{char=bad}\fi
\edef\name{\fontname\body}\edef\null{\fontname\nullfont}
\message{fonts=\name/\null}
\nullfont x \body Y\par
\message{null=ok}\end",
        &RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(
        messages(&document),
        ["char=ok", "fonts=cmr10/nullfont", "null=ok"]
    );
    let text: String = document
        .pages
        .iter()
        .flat_map(|page| &page.content.items)
        .filter_map(|item| match item {
            rutex::boxes::VItem::HBox(line) => Some(
                line.items
                    .iter()
                    .filter_map(|item| match item {
                        rutex::boxes::HItem::Glyph(glyph) if glyph.code == b'Y' => Some('Y'),
                        _ => None,
                    })
                    .collect::<String>(),
            ),
            _ => None,
        })
        .collect();
    assert_eq!(text, "Y");
}

#[test]
fn text_accent_raises_the_accent_over_the_base_glyph() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=200pt
\baselineskip=12pt \parfillskip=0pt plus 1fil \font\body=cmr10 \body
\setbox0=\hbox{A}\setbox1=\hbox{\accent94 A}
\ifdim\ht1>\ht0 \message{accent=raised}\else\message{accent=flat}\fi
\message{width=\the\wd1}\end",
        &RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(messages(&document)[0], "accent=raised");
    assert!(messages(&document)[1].starts_with("width="));
}

#[test]
fn hyphenchar_round_trips_and_can_disable_the_hyphen_glyph() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=40pt \vsize=400pt \pretolerance=-1 \tolerance=10000
\defaulthyphenchar=45 \font\body=cmr10 \body
\message{default=\the\hyphenchar\body}
\hyphenchar\body=45 \message{set=\the\hyphenchar\body}
extra\-ordinary\par \message{on=\the\prevgraf}
\hyphenchar\body=-1 \message{off=\the\hyphenchar\body}extra\-ordinary\par \message{lines=\the\prevgraf}\end",
        &RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(
        messages(&document),
        ["default=45", "set=45", "on=2", "off=-1", "lines=1"]
    );
}

#[test]
fn fontdimen_overrides_multiple_instances_and_affects_layout_spacing() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=200pt
\baselineskip=12pt \parfillskip=0pt plus 1fil
\font\body=cmr10 \font\big=cmr10 at 20pt \body
\fontdimen2\body=20pt \fontdimen3\body=0pt \fontdimen4\body=0pt
\setbox0=\hbox{A B}\setbox1=\hbox{A\kern20pt B}
\ifdim\wd0=\wd1 \message{spacing=ok}\else\message{spacing=bad}\fi
\message{dim=\the\fontdimen2\body}
\advance\fontdimen2\body by 5pt
\message{advance=\the\fontdimen2\body}
\dimen0=\fontdimen2\body
\message{scan=\the\dimen0}
\fontdimen2\big=40pt
\message{instances=\the\fontdimen2\body/\the\fontdimen2\big}\end",
        &RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(
        messages(&document),
        [
            "spacing=ok",
            "dim=20.0pt",
            "advance=25.0pt",
            "scan=25.0pt",
            "instances=25.0pt/40.0pt"
        ]
    );
}

#[test]
fn language_dictionaries_are_isolated_and_group_scoped() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=50pt \vsize=400pt
\baselineskip=12pt \parfillskip=0pt plus 1fil \pretolerance=-1 \tolerance=10000
\lefthyphenmin=0 \righthyphenmin=0 \font\body=cmr10 \body
\language=1 \patterns{a1b}
\language=2 \patterns{c1d}
\language=1 abababababababab\par \message{L1=\the\prevgraf}
\language=2 abababababababab\par \message{L2=\the\prevgraf}
\language=1 {\language=2 \message{local=\the\language}}
\message{outer=\the\language}
\setlanguage2 \message{set=\the\language}\end",
        &RenderOptions::default(),
    )
    .unwrap();
    let messages = messages(&document);
    let l1: i32 = messages[0].strip_prefix("L1=").unwrap().parse().unwrap();
    let l2: i32 = messages[1].strip_prefix("L2=").unwrap().parse().unwrap();
    assert!(l1 > l2, "{messages:?}");
    assert_eq!(l2, 1);
    assert_eq!(messages[2], "local=2");
    assert_eq!(messages[3], "outer=1");
    assert_eq!(messages[4], "set=2");
}

#[test]
fn newlinechar_and_font_control_codes_are_validated() {
    for (source, expected) in [
        (r"\newlinechar=256", "between -1 and 255"),
        (r"\defaulthyphenchar=256", "between -1 and 255"),
        (r"\defaultskewchar=-2", "between -1 and 255"),
        (
            r"\font\body=cmr10 \hyphenchar\body=256",
            "between -1 and 255",
        ),
        (
            r"\font\body=cmr10 \fontdimen0\body=1pt",
            "between 1 and 255",
        ),
    ] {
        let error = typeset(source, &RenderOptions::default()).unwrap_err();
        assert!(error.message().contains(expected), "{source}: {error}");
    }
}
