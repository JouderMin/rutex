use rutex::{FontCatalog, RenderOptions, typeset};

#[test]
fn explicit_groups_restore_assignments_and_run_aftergroup_in_order() {
    let source = r"\catcode123=1 \catcode125=2 \catcode36=3
\hsize=0pt \vsize=0pt
\message{\the\hsize/\the\vsize}
\hsize=100pt \vsize=100pt
\def\routine{\message{\the\count0}}
\let\open=\begingroup \let\close=\endgroup
\count0=3 \open \count0=7 \aftergroup\routine \close
\open \global\count0=9 \close \routine
$\begingroup \def\local{x}\endgroup
\ifx\local\undefined x\else y\fi$";
    let source =
        format!(r"\font\body=cmr10 \body \textfont1=\body \hsize=100pt \vsize=100pt {source}");
    let document = typeset(&source, &RenderOptions::default()).unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(messages, ["0.0pt/0.0pt", "3", "9"]);

    for bad in [
        r"\begingroup}",
        r"{\endgroup}",
        r"\begingroup\end",
        r"\begingroup$x\endgroup$",
        r"$\begingroup x$",
        r"\ifeof16\fi",
    ] {
        assert!(
            typeset(
                &format!(r"\catcode123=1 \catcode125=2 \catcode36=3 {bad}"),
                &RenderOptions::default()
            )
            .is_err(),
            "{bad}"
        );
    }
}

#[test]
fn paragraph_indent_is_fixed_at_the_start_and_noindent_keeps_box_width() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2
\font\body=cmr10 \body \textfont1=\body \hsize=100pt \vsize=400pt
\baselineskip=12pt \parindent=8pt
\everypar={\the\toks0 \parindent=20pt }
\toks0={\message{hook}}
A\par \noindent B\par \indent C\par
\setbox0=\hbox{\noindent\indent X}
\setbox1=\hbox{X}
\dimen0=\wd1 \advance\dimen0 by 20pt \ifdim\wd0=\dimen0\else\errmessage{inline indent width}\fi
\everypar={}
\setbox2=\vbox{\noindent\copy1 Y\par}
\ifdim\ht2>12pt\errmessage{copied box started a separate line}\fi
\end",
        &RenderOptions::default(),
    )
    .unwrap();
    let lines: Vec<_> = document.pages[0]
        .content
        .items
        .iter()
        .filter_map(|item| match item {
            rutex::boxes::VItem::HBox(line) => Some(line),
            _ => None,
        })
        .collect();
    let is_indent = |item: &rutex::boxes::HItem, width| {
        matches!(item, rutex::boxes::HItem::Box { boxed, .. }
            if boxed.items.is_empty() && boxed.width == rutex::boxes::Scaled::whole_points(width))
    };
    assert_eq!(lines.len(), 3);
    assert!(is_indent(&lines[0].items[0], 8));
    assert!(matches!(lines[1].items[0], rutex::boxes::HItem::Glyph(_)));
    assert!(is_indent(&lines[2].items[0], 20));
    assert_eq!(
        document
            .diagnostics
            .iter()
            .filter(|entry| entry.message == "hook")
            .count(),
        3
    );
}

#[test]
fn scoped_token_hooks_run_in_their_modes() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \catcode36=3
\font\body=cmr10 \body \textfont1=\body \hsize=100pt \vsize=400pt \baselineskip=12pt
\toks0={\ifhmode\message{hbox}\fi}
\everyhbox=\toks0
\everyvbox={\ifvmode\message{vbox}\fi}
\everymath={\ifmmode\message{math}\def\local{y}x\fi}
\begingroup\everyhbox={\message{local}}\setbox0=\hbox{}\endgroup
\setbox0=\vbox{\hbox{}}
\setbox0=\hbox{$\mathchoice{x}{y}{a}{b}$\ifx\local\undefined\else\errmessage{math hook escaped its group}\fi}
\ifdim\wd0>0pt\else\errmessage{missing math}\fi
\ifx\local\undefined\else\errmessage{math hook escaped its group}\fi
\def\spaces{ } \def\displayhook{\ifmmode\message{display}y\fi}
\setbox1=\hbox{A\ignorespaces\iftrue\spaces\fi\spaces B}
\setbox2=\hbox{AB}
\ifdim\wd1=\wd2\else\errmessage{space was not skipped}\fi
\toks1={\displayhook} \everydisplay=\toks1
$$x$$\end",
        &RenderOptions::default(),
    )
    .unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    for (message, count) in [
        ("local", 1),
        ("vbox", 1),
        ("hbox", 4),
        ("math", 1),
        ("display", 1),
    ] {
        assert_eq!(
            messages.iter().filter(|&&entry| entry == message).count(),
            count,
            "{messages:?}"
        );
    }
    assert_eq!(messages.len(), 8);
    assert!(
        document.pages[0]
            .content
            .items
            .iter()
            .any(|item| matches!(item, rutex::boxes::VItem::HBox(_)))
    );
}

#[test]
fn font_relative_and_ordered_glue_parameters_round_trip() {
    let source = r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=100pt
\font\body=cmr10 \body
\dimen0=1em \dimen1=.5ex
\message{\the\dimen0/\the\dimen1}
\baselineskip=12pt plus 1pt minus 2pt
\topskip=10pt plus 2pt minus 1pt
\splittopskip=8pt plus 1fil
\message{\the\baselineskip|\the\topskip|\the\splittopskip}
{\baselineskip=20pt plus 3pt \message{local:\the\baselineskip}}
\message{restored:\the\baselineskip}\end";
    let document = typeset(source, &RenderOptions::default()).unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    let mut catalog = FontCatalog::new(RenderOptions::default());
    let (_, face) = catalog.load("cmr10").unwrap();
    let em = face.fontdimen(6, face.design_size()).unwrap();
    let ex = face.fontdimen(5, face.design_size()).unwrap();
    let half_ex = (ex.raw() * 5 + 5) / 10;
    assert_eq!(
        messages[0],
        format!("{}/{}", format_sp(em.raw()), format_sp(half_ex))
    );
    assert_eq!(
        messages[1],
        "12.0pt plus 1.0pt minus 2.0pt|10.0pt plus 2.0pt minus 1.0pt|8.0pt plus 1.0fil"
    );
    assert_eq!(messages[2], "local:20.0pt plus 3.0pt");
    assert_eq!(messages[3], "restored:12.0pt plus 1.0pt minus 2.0pt");
}

fn format_sp(raw: i64) -> String {
    let hundred_thousandths = (i128::from(raw.unsigned_abs()) * 100_000 + 32_768) / 65_536;
    let whole = hundred_thousandths / 100_000;
    let mut fraction = format!("{:05}", hundred_thousandths % 100_000);
    while fraction.ends_with('0') {
        fraction.pop();
    }
    if fraction.is_empty() {
        fraction.push('0');
    }
    let sign = if raw < 0 { "-" } else { "" };
    format!("{sign}{whole}.{fraction}pt")
}

#[test]
fn explicit_space_glue_and_paragraph_state_are_visible_to_macros() {
    let source = r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=200pt
\baselineskip=12pt \parfillskip=0pt plus 1fil
\font\body=cmr10 \body
\spaceskip=20pt \setbox0=\hbox{A B}\setbox1=\hbox{A\kern20pt B}
\ifdim\wd0=\wd1\message{space=equal}\else\message{space=different}\fi
\message{prevgraf=\the\prevgraf}
A\par \message{prevgraf=\the\prevgraf}
\setbox2=\hbox to 20pt{A}\message{badness=\the\badness}
\end";
    let document = typeset(source, &RenderOptions::default()).unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(
        messages,
        ["space=equal", "prevgraf=0", "prevgraf=1", "badness=10000"]
    );
}

#[test]
fn line_glue_space_factor_hang_and_parshape_reach_layout() {
    let source = r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=400pt
\parfillskip=0pt plus 1fil \font\body=cmr10 \body
\spaceskip=20pt \xspaceskip=30pt
\setbox0=\hbox{A\spacefactor=2000\ B}
\setbox1=\hbox{A\kern30pt B}
\ifdim\wd0=\wd1\message{xspace=equal}\else\message{xspace=different}\fi
\spaceskip=0pt \xspaceskip=0pt
\leftskip=10pt \rightskip=20pt A\par
\leftskip=0pt \rightskip=0pt
\hangindent=20pt \hangafter=1
A A A A A A A A A A A A A A A A A A A A A A A A A A A A A A\par
\parshape=2 10pt 60pt 30pt 50pt
A A A A A A A A A A A A A A A A A A A A A A A A A A A A A A\par
\end";
    let document = typeset(source, &RenderOptions::default()).unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(messages, ["xspace=equal"]);
    let lines: Vec<_> = document
        .pages
        .iter()
        .flat_map(|page| &page.content.items)
        .filter_map(|item| match item {
            rutex::boxes::VItem::HBox(line) => Some(line),
            _ => None,
        })
        .collect();
    assert!(lines[0].width == rutex::boxes::Scaled::whole_points(100));
    assert!(lines[0].items.iter().any(|item| {
        matches!(item, rutex::boxes::HItem::Glue(glue) if glue.width == rutex::boxes::Scaled::whole_points(10))
    }));
    let hanging = lines.iter().find(|line| {
        matches!(line.items.first(), Some(rutex::boxes::HItem::Kern(width)) if *width == rutex::boxes::Scaled::whole_points(20))
    });
    assert!(
        hanging.is_some(),
        "expected a hanging-indented continuation line"
    );
    let shaped: Vec<_> = lines
        .iter()
        .filter(|line| {
            matches!(
                line.items.first(),
                Some(rutex::boxes::HItem::Kern(width))
                    if *width == rutex::boxes::Scaled::whole_points(10)
                        || *width == rutex::boxes::Scaled::whole_points(30)
            )
        })
        .collect();
    assert!(shaped.len() >= 2, "expected two parshape lines");
    assert_eq!(shaped[0].width, rutex::boxes::Scaled::whole_points(60));
    assert_eq!(shaped[1].width, rutex::boxes::Scaled::whole_points(50));
    assert_eq!(
        shaped[0].items.first(),
        Some(&rutex::boxes::HItem::Kern(
            rutex::boxes::Scaled::whole_points(10)
        ))
    );
    assert_eq!(
        shaped[1].items.first(),
        Some(&rutex::boxes::HItem::Kern(
            rutex::boxes::Scaled::whole_points(30)
        ))
    );
}

#[test]
fn forced_pages_run_output_during_expansion_with_penalty_and_global_effects() {
    let source = r"\catcode123=1 \catcode125=2 \catcode36=3
\hsize=100pt \vsize=100pt \baselineskip=12pt \parfillskip=0pt plus 1fil
\font\body=cmr10 \body
\output={\ifnum\count0=1 \message{early}\global\count0=7\else\message{late}\fi
  \edef\a{\the\outputpenalty}\expandafter\message\expandafter{\a}\shipout\box255}
\count0=1 A\par\vfil\penalty-12345
\message{after=\the\count0}
\count0=9 B\par\vfil\penalty-10000 \end";
    let document = typeset(source, &RenderOptions::default()).unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(messages, ["early", "-12345", "after=7", "late", "-10000"]);
    assert_eq!(document.pages.len(), 2);
}

#[test]
fn empty_document_produces_no_default_pages() {
    let document = typeset("", &RenderOptions::default()).unwrap();
    assert!(document.pages.is_empty());
}

#[test]
fn vsplit_prefers_the_forced_penalty_and_leaves_the_remainder() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=100pt
\baselineskip=12pt \parfillskip=0pt plus 1fil \font\body=cmr10 \body
\setbox0=\vbox{\hrule height 5pt width 1pt\penalty-10000 \hrule height 5pt width 1pt}
\setbox1=\vsplit0 to 20pt
\ifvoid0 \message{empty}\else\message{remainder}\fi\end",
        &RenderOptions::default(),
    )
    .unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(messages, ["remainder"]);
}

#[test]
fn page_marks_are_available_to_the_output_routine_and_inherited() {
    let source = r"\catcode123=1 \catcode125=2 \catcode36=3
\hsize=100pt \vsize=100pt \baselineskip=12pt \parfillskip=0pt plus 1fil
\font\body=cmr10 \body
\output={\message{top:\topmark,first:\firstmark,bot:\botmark}\shipout\box255}
\mark{one}A\par\vfil\penalty-10000
B\par\vfil\penalty-10000 \end";
    let document = typeset(source, &RenderOptions::default()).unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(
        messages,
        ["top:,first:one,bot:one", "top:one,first:one,bot:one"]
    );
}

#[test]
fn page_builder_dimensions_are_readable_from_macros() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=100pt
\baselineskip=12pt \parfillskip=0pt plus 1fil \font\body=cmr10 \body
A\par\vfil
\ifdim\pagegoal=100pt \message{goal}\else\message{goal-bad}\fi
\ifdim\pagefilstretch=1pt \message{fil}\else\message{fil-bad}\fi
\ifdim\pagetotal>0pt \message{total}\else\message{total-bad}\fi\end",
        &RenderOptions::default(),
    )
    .unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(messages, ["goal", "fil", "total"]);
}

#[test]
fn insert_captures_vertical_material_into_its_box_register() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=100pt
\baselineskip=12pt \parfillskip=0pt plus 1fil \font\body=cmr10 \body
\dimen254=100pt \skip254=0pt \count254=1000
\insert254{Inserted material}
\output={\ifvoid254 \message{void}\else\message{inserted}\fi\shipout\box255}
A\par\vfil\penalty-10000 \end",
        &RenderOptions::default(),
    )
    .unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(messages, ["inserted"]);
}
