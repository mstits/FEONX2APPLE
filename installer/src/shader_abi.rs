//! Defer reading the shared ABI header until all native bridge functions
//! are available. Keep the pinned module's name collision check, KINDS set
//! and dynamic attribute lookup unchanged.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt_abi(abi: &mut String) -> Result<()> {
    let parser = abi
        .find("_DEFINE = re.compile(")
        .context("Missing shader ABI parser")?;
    let values = abi
        .find("VALUES = load()\n")
        .context("Missing shader ABI initialization")?;
    let bridge = abi
        .find("def _feo_load_shader():\n")
        .context("Missing shader bridge")?;
    ensure!(
        parser < values
            && values < bridge
            && abi[bridge..].contains("_feo_shader = _feo_load_shader()\n"),
        "Unexpected shader ABI bootstrap order"
    );
    let init = abi[values..bridge].trim_end().to_owned();
    abi.replace_range(
        parser..bridge,
        r#"
def _values(rows):
    # Integers wider than the bridge's native range keep their original spelling.
    return {name: int(v['integer'], 0) if isinstance(v, dict) else v for name, v in rows}

def parse(text, path=HEADER):
    return _values(_feo_shader('abi', 'parse', text=text, label=str(path)))

def load(path=HEADER):
    result = _feo_shader('abi', 'load', file=list(os.fsencode(path)), label=str(path))
    if isinstance(result, dict):
        if 'errno' in result:
            number = result['errno']
            raise OSError(number, os.strerror(number), os.fspath(path))
        bytes(result['invalid_utf8']).decode()
    return _values(result)


"#,
    );
    abi.push('\n');
    abi.push_str(&init);
    abi.push('\n');
    Ok(())
}
