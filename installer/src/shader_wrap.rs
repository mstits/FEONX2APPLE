//! Route the file pass straight into Rust. Preserve the importable in-memory
//! interface used by the standalone overflow test without re-reading the file.
use anyhow::{Result, ensure};

pub(crate) fn adapt_build(script: &mut String) -> Result<()> {
    let worker = r#"        from dmsh_wrap import wrap_signed_integers
        with open(spv, 'rb') as f: data = wrap_signed_integers(f.read())
        with open(spv, 'wb') as f: f.write(data)
"#;
    ensure!(
        script.matches(worker).count() == 1,
        "Unexpected runtime SPIR-V pass"
    );
    *script = script.replace(
        worker,
        "        _feo_shader('wrap', 'file', path=os.fsdecode(spv))\n",
    );
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    ensure!(
        script.contains("def wrap_signed_integers(data):"),
        "Missing runtime SPIR-V API"
    );
    *script = r#"import struct

def wrap_signed_integers(data):
    try:
        out = _feo_shader('wrap', 'bytes', data=data.hex())
    except ValueError as exc:
        message = str(exc)
        if message.endswith('index out of range'): raise IndexError(message) from None
        if message.startswith('unpack requires a buffer'): raise struct.error(message) from None
        if message == 'SPIR-V identifier bound overflow':
            raise struct.error("'I' format requires 0 <= number <= 4294967295") from None
        raise
    return data if out is None else bytes.fromhex(out)
"#
    .into();
    Ok(())
}
