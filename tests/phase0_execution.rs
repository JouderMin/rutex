use rutex::{RenderOptions, typeset, xdv};

#[test]
fn phase0_execution_fixture_produces_deterministic_xdv() {
    let document = typeset(
        include_str!("fixtures/phase0-execution.tex"),
        &RenderOptions::default(),
    )
    .unwrap();

    assert_eq!(document.pages.len(), 1);
    let bytes = xdv::write_xdv(&document).unwrap();
    assert_eq!(&bytes[..2], &[247, 7]);
    assert_eq!(bytes, xdv::write_xdv(&document).unwrap());
}
