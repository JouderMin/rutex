use rutex::{RenderOptions, typeset};

#[test]
fn natural_overflow_runs_output_before_following_source() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=20pt
\baselineskip=12pt \parfillskip=0pt plus 1fil \font\body=cmr10 \body
\output={\message{out}\shipout\box255}
\message{start}
A\par B\par C\par D\par
\message{end}\end",
        &RenderOptions::default(),
    )
    .unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    let first_output = messages
        .iter()
        .position(|message| *message == "out")
        .expect("natural overflow should invoke the output routine");
    let end = messages
        .iter()
        .position(|message| *message == "end")
        .unwrap();
    assert!(first_output < end, "{messages:?}");
    assert_eq!(document.pages.len(), 2);
}

#[test]
fn dead_cycles_fall_back_to_shipping_box_255() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=20pt
\baselineskip=12pt \parfillskip=0pt plus 1fil \font\body=cmr10 \body
\maxdeadcycles=1
\output={\message{stalled}}
A\par\vfill\penalty-10000
B\par\vfill\penalty-10000 \end",
        &RenderOptions::default(),
    )
    .unwrap();
    let stalled = document
        .diagnostics
        .iter()
        .filter(|entry| entry.message == "stalled")
        .count();
    assert_eq!(stalled, 1);
    assert!(!document.pages.is_empty());
}

#[test]
fn oversized_insert_splits_and_carries_to_the_next_page() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=100pt
\baselineskip=12pt \parfillskip=0pt plus 1fil \font\body=cmr10 \body
\dimen254=10pt \skip254=0pt \count254=1000 \floatingpenalty=100
\output={\ifvoid254\message{void}\else\message{insert:\the\insertpenalties}\fi\shipout\box255}
\insert254{\hbox{A}\vskip2pt\hbox{B}\vskip2pt\hbox{C}\vskip2pt\hbox{D}}
A\par\vfill\penalty-10000
B\par\vfill\penalty-10000 \end",
        &RenderOptions::default(),
    )
    .unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(messages, ["insert:100", "insert:100"]);
    assert_eq!(document.pages.len(), 2);
}

#[test]
fn page_offsets_are_recorded_on_output_pages() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=100pt
\baselineskip=12pt \parfillskip=0pt plus 1fil \font\body=cmr10 \body
\hoffset=10pt \voffset=20pt A\end",
        &RenderOptions::default(),
    )
    .unwrap();
    let page = &document.pages[0];
    assert_eq!(page.hoffset, rutex::boxes::Scaled::whole_points(10));
    assert_eq!(page.voffset, rutex::boxes::Scaled::whole_points(20));
}

#[test]
fn split_marks_report_first_and_last_marks_in_the_split_off_box() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=100pt
\font\body=cmr10 \body
\setbox0=\vbox{\mark{first}\hbox{A}\mark{second}\hbox{B}}
\setbox1=\vsplit0 to 10pt
\message{split:\splitfirstmark/\splitbotmark}\end",
        &RenderOptions::default(),
    )
    .unwrap();
    let messages: Vec<_> = document
        .diagnostics
        .iter()
        .map(|entry| entry.message.as_str())
        .collect();
    assert_eq!(messages, ["split:first/second"]);
}

#[test]
fn maxdepth_clamps_the_published_page_depth() {
    let document = typeset(
        r"\catcode123=1 \catcode125=2 \hsize=100pt \vsize=100pt
\font\body=cmr10 \body \maxdepth=4pt
\vrule width 1pt height 1pt depth 10pt\end",
        &RenderOptions::default(),
    )
    .unwrap();
    assert_eq!(
        document.pages[0].content.depth,
        rutex::boxes::Scaled::whole_points(4)
    );
}
