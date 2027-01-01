use rutex::{RenderOptions, typeset, xdv};

#[test]
fn phase1_expansion_fixture_is_deterministic_and_uses_infinite_glue_orders() {
    let source = include_str!("fixtures/phase1-expansion.tex");
    let document = typeset(source, &RenderOptions::default()).unwrap();

    assert_eq!(document.pages.len(), 1);
    let first = xdv::write_xdv(&document).unwrap();
    assert_eq!(&first[..2], &[247, 7]);
    assert_eq!(first, xdv::write_xdv(&document).unwrap());
}
