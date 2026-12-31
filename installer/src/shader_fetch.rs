//! Keep dmsh_side as the single parser for shared entry points. Each call
//! hands the whole shader to Rust, including the pinned binding ABI.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def _once(")
        .context("Missing framebuffer fetch pass")?;
    script.truncate(start);
    *script = script.replace("import collections\nimport re\n", "");
    script.push_str(r#"def _once(msl, name):
    return _feo_shader('fetch', 'once', msl=msl, name=name)


def screen_varyings(msl):
    return _feo_shader('fetch', 'screen', msl=msl)


def _screen_uv_vars(text):
    return set(_feo_shader('fetch', 'uv', msl=text))


def fold(msl, bindings, om_only_ok=False):
    src = dmsh_side.shared_body(msl)
    if src is None: return None, 'main function signature not recognized'
    try: span, e = dmsh_side.body(src), dmsh_side.entry(src, 'main0')
    except ValueError as exc: return None, str(exc)
    if not span or not e: return None, 'main function signature not recognized'
    result, info = _feo_shader('fetch', 'fold', msl=src, span=span, entry=e,
                               bindings=[(b.get('kind'), b.get('msl_name'), b.get('reg')) for b in bindings],
                               texture=abi.KIND_TEX, border=abi.BORDER_MEMBER, twin=abi.BORDER_TWIN,
                               om_only=bool(om_only_ok))
    if result is not None: info['calls'] = list(map(dict, info['calls']))
    return result, info
"#);
    Ok(())
}
