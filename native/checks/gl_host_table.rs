// The policy and reference runs compile identical, pinned utility shaders.
const COMPILER: &str = "GL hardware test";
const fn source(text: &'static str) -> &'static CStr {
    match CStr::from_bytes_with_nul(text.as_bytes()) {
        Ok(s) => s,
        Err(_) => panic!("expected NUL-terminated Metal source"),
    }
}
static SHADERS: [Shader; 2] = [
    Shader::new(
        c"gl_ff",
        source(concat!(
            include_str!("../../engine/dm/gfx/msl/gl_ff.metal"),
            "\0"
        )),
        b"",
    ),
    Shader::new(
        c"gl_util",
        source(concat!(
            include_str!("../../engine/dm/gfx/msl/gl_util.metal"),
            "\0"
        )),
        b"",
    ),
];
