//! Keep the pinned MSL helper templates and the reflector's public interface.
//! Register the templates once per process instead of serializing them for
//! every shader, including those with no pools.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        (
            "import bisect\n",
            "# The NVN driver's constant segments",
            "import re\nimport dmsh_abi as abi, dmsh_geometry\n\n",
        ),
        (
            "def pool_fallback(name):",
            "def c2_slot_array(name, ty, res):",
            r#"def pool_fallback(name):
    return _feo_shader('pools', 'fallback', name=name)


"#,
        ),
        (
            "def pool_row_fetch(name):",
            "POOL_MIN = ",
            r#"def pool_row_fetch(name):
    return _feo_shader('pools', 'row', name=name)


def pool_image(name):
    return _feo_shader('pools', 'image', name=name)


def pool_index_end(src, start, name):
    return start + _feo_shader('pools', 'index', src=src[start:], name=name)


def _member_prefix(code, at):
    return _feo_shader('pools', 'prefix', src=code[:at])


"#,
        ),
        (
            "def _buffer_pool_operation(",
            "BUFFER_POOL_READ = ",
            r#"def _buffer_pool_operation(src, start, base, index, row_fetch=False):
    size, out = _feo_shader('pools', 'operation', src=src[start:], base=base, index=index, row=row_fetch)
    return start + size, out


"#,
        ),
        (
            "_DISCARD = re.compile(",
            "def reflect(key, stage, msl, res):",
            r#"_feo_shader('pools', 'templates', mark=POOL_MARK, buffer=BUFFER_POOL_READ, row=ROW_POOL_READ, minimum=POOL_MIN)


def fragment_stores(src):
    return _feo_shader('pools', 'stores', src=src)


def pool_early_variant(src):
    return _feo_shader('pools', 'early', src=src)


def pool_arrays(src):
    return _feo_shader('pools', 'arrays', src=src)


"#,
        ),
    ] {
        let begin = script
            .find(start)
            .with_context(|| format!("Missing pool pass {start}"))?;
        let length = script[begin..]
            .find(end)
            .with_context(|| format!("Missing pool boundary {end}"))?;
        script.replace_range(begin..begin + length, replacement);
    }
    Ok(())
}
