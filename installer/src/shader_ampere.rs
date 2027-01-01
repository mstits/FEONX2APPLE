//! Keep the pinned module's public constants and Python buffer semantics.
//! Scalar fields need only a control prefix, never a shader code copy.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt_abi(abi: &mut String) -> Result<()> {
    let marker = "    return transform\n";
    ensure!(
        abi.matches(marker).count() == 1,
        "Missing or ambiguous shader bridge return"
    );
    let at = abi.find(marker).context("Missing shader bridge")?;
    abi.insert_str(
        at,
        r#"    class AmpereControl(ctypes.Structure):
        _fields_ = [(name, ctypes.c_uint32) for name in
                    ('nvn2', 'instructions', 'code', 'c1_start', 'c1_valid', 'local', 'early')]

    lib.feo_shader_ampere.argtypes = buf + (ctypes.c_size_t,)
    lib.feo_shader_ampere.restype = AmpereControl
    lib.feo_shader_ampere_feedback.argtypes = buf
    lib.feo_shader_ampere_feedback.restype = ctypes.c_void_p

    def ampere(ctl, code_len=0):
        # Borrow immutable records directly. Mutable inputs need a stable
        # snapshot while ctypes releases the GIL.
        data = ctl if isinstance(ctl, bytes) else bytes(ctl[:0x6c])
        return lib.feo_shader_ampere(data, len(data), code_len)

    def ampere_feedback(ctl):
        data = bytes(ctl)
        raw = lib.feo_shader_ampere_feedback(data, len(data))
        if not raw: raise RuntimeError('Rust Ampere feedback decoder failed')
        try:
            table = json.loads(ctypes.string_at(raw))
        finally:
            lib.feo_shader_free(raw)
        if isinstance(table, str): raise ValueError(table)
        if table is None: return None
        # Keep the worker's insertion order when writing reflection JSON.
        return [dict(stride=row['stride'], outputs=row['outputs']) if row else [] for row in table]

    transform.ampere = ampere
    transform.ampere_feedback = ampere_feedback

"#,
    );
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let (header, body) = script
        .split_once("def is_nvn2(ctl):")
        .context("Missing NVN2 control reader")?;
    let constants = body
        .lines()
        .filter(|s| s.starts_with("EARLY_FRAGMENT_TESTS = ") || s.starts_with("STREAM_OUT_RAW = "))
        .collect::<Vec<_>>();
    ensure!(
        constants.len() == 2 && body.contains("def transform_feedback(ctl):"),
        "Missing NVN2 feedback layout or constants"
    );
    *script = format!("{header}{}\n", constants.join("\n"));
    script.push_str(
        r#"

def is_nvn2(ctl):
    return bool(_feo_shader.ampere(ctl).nvn2)

def _required(ctl, offset, width, code_len=0):
    # Preserve Python's native struct.error and its exact size diagnostic.
    if len(ctl) < offset + width: struct.unpack_from(f'{width}x', ctl, offset)
    return _feo_shader.ampere(ctl, code_len)

def code_len(ctl):
    return _required(ctl, 0x44, 4).code

def inst_len(ctl):
    return _required(ctl, 0x38, 4).instructions

def c1_segment(ctl, code):
    h = _required(ctl, 0x40, 8, len(code))
    return code[h.c1_start:h.code] if h.c1_valid else b''

def compute_local_memory(ctl):
    return _feo_shader.ampere(ctl).local

def sph_local_memory(code):
    return _feo_shader.local(code)

def early_fragment_tests(ctl):
    return bool(_feo_shader.ampere(ctl).early)

def transform_feedback(ctl):
    return _feo_shader.ampere_feedback(ctl)
"#,
    );
    Ok(())
}
