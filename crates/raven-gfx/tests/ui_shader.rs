//! Validate the UI shader: parses and type-checks without a GPU.

#[test]
fn ui_shader_validates() {
    let module = naga::front::wgsl::parse_str(include_str!("../shaders/ui.wgsl"))
        .unwrap_or_else(|e| panic!("wgsl parse: {e:?}"));

    let mut validator = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::all(),
    );
    validator
        .validate(&module)
        .unwrap_or_else(|e| panic!("naga validation: {e:?}"));
}
