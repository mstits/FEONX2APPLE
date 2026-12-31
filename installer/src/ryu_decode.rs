//! Link two-part Maxwell vertex programs before handing the job to the
//! translator. Split-only processes load the decoder on first use.
use anyhow::{Context, Result, ensure};

fn section(script: &mut String, start: &str, end: &str, replacement: &str) -> Result<()> {
    ensure!(
        script.matches(start).count() == 1,
        "Missing or ambiguous Maxwell stage {start}"
    );
    let from = script.find(start).context("Missing Maxwell hook")?;
    let length = script[from..]
        .find(end)
        .context("Missing Maxwell stage boundary")?;
    script.replace_range(from..from + length, replacement);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def vertex_ab(key, code, ctl):",
        "def early_fragment_tests(",
        r#"def vertex_ab(key, code, ctl):
    # The usual single-stage shader needs no writable copy.
    if len(code) < 0x80 or len(ctl) < 0x760 or code[0x31] & 0x3c: return None
    status, result = _feo_shader.vertex_ab(code, ctl)
    if status >= 0: return result
    if status == -1:
        a, al, _, b, bl, _ = struct.unpack_from('<6I', ctl, 0x748)
        co = struct.unpack_from('<I', ctl, 0x700)[0]
        sys.exit(f'[RED] {key}: vertex shader of shader type 0 without a VertexB part in the expected place (control +0x748 {a:#x} {al:#x} {b:#x} {bl:#x}, +0x700 {co:#x})')
    if status == -2:
        sys.exit(f'[RED] {key}: two-part vertex shader whose part B carries constants of its own: a merged program has one c1')
    if status == -4: sys.exit(f'[RED] {key}: VertexB exceeds the Maxwell branch range')
    sys.exit(f'[RED] {key}: Maxwell vertex linking failed')


"#,
    )
}
pub(crate) fn adapt_split(script: &mut String) -> Result<()> {
    section(
        script,
        "    def has_exit(st, code):",
        "    aligned = (c + cn + 15)",
        r#"    def has_exit(st, code):
        if st != 'cs': return False
        from dmsh_abi import _feo_shader
        return _feo_shader.compute_exit(code, struct.unpack_from('<I', ctl, 0x700)[0])
"#,
    )
}
