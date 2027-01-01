use rutex::{
    boxes::{Glue, Scaled},
    layout::LayoutSettings,
};
use rutex_macros::{Event, LayoutSettings as MacroLayoutSettings};
use rutex_math::MathSpacing;
use rutex_xdv::Document as XdvDocument;

#[test]
fn legacy_struct_literals_and_unit_space_variants_remain_valid() {
    let glue = Glue {
        width: Scaled::whole_points(1),
        stretch: Scaled::whole_points(2),
        shrink: Scaled::whole_points(3),
    };
    assert_eq!(glue.width, Scaled::whole_points(1));

    let settings = LayoutSettings {
        hsize: Scaled::ZERO,
        par_indent: Scaled::ZERO,
        baseline_skip: Scaled::ZERO,
        par_skip: Scaled::ZERO,
        par_skip_stretch: Scaled::ZERO,
        par_skip_shrink: Scaled::ZERO,
        vsize: Scaled::ZERO,
        line_penalty: 0,
        hyphen_penalty: 0,
        ex_hyphen_penalty: 0,
        pretolerance: 0,
        tolerance: 10_000,
        emergency_stretch: Scaled::ZERO,
        adjacent_demerits: 0,
        double_hyphen_demerits: 0,
        final_hyphen_demerits: 0,
        left_hyphen_min: 0,
        right_hyphen_min: 0,
        looseness: 0,
        math_spacing: MathSpacing::default(),
        display_width: None,
        display_indent: None,
        above_display_skip: Glue::fixed(Scaled::ZERO),
        above_display_short_skip: Glue::fixed(Scaled::ZERO),
        below_display_skip: Glue::fixed(Scaled::ZERO),
        below_display_short_skip: Glue::fixed(Scaled::ZERO),
        pre_display_penalty: 0,
        post_display_penalty: 0,
        display_widow_penalty: 0,
    };
    assert_eq!(settings, MacroLayoutSettings::default());

    let events = [Event::Space, Event::SpaceFactor(1000)];
    assert!(matches!(events[0], Event::Space));

    let nodes = [rutex_core::Node::Space, rutex_core::Node::SpaceFactor(1000)];
    assert!(matches!(nodes[0], rutex_core::Node::Space));

    let xdv = XdvDocument {
        pages: Vec::new(),
        fonts: Vec::new(),
    };
    assert!(rutex_xdv::write_xdv(&xdv).is_err());
    assert!(rutex_xdv::write_xdv_with_magnification(&xdv, 1800).is_err());
}
