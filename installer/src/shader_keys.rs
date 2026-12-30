//! Bind package and split cache keys to the Rust packer.
use anyhow::{Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (anchor, body) in [
        (
            "    return ('files', [xlate])",
            r#"    return ('files', [xlate])


def _shader_key(mode, *args):
    value = _feo_pack('shader-key', mode, *args)
    if not re.fullmatch('[0-9a-f]{64}', value): raise BuildError('Invalid shader cache key')
    return value


def _split_output_fingerprint(pkg_key, item):
    kind, tables = item
    if kind != 'files': raise BuildError('Unexpected shader split output')
    return _shader_key('output', pkg_key, *tables)


def split_cache_valid(pkg, g, key, **kwargs):
    return tool_inputs.split_cache_valid(pkg, g, key, **kwargs,
        fingerprint_fn=_split_output_fingerprint, package_key_fn=package_key)"#,
        ),
        (
            "    return tool_inputs.split_output_key(pkg, g, pkg_key, write_tables=write_tables, fingerprint_fn=fingerprint, package_key_fn=package_key)",
            r#"    return tool_inputs.split_output_key(pkg, g, pkg_key, write_tables=write_tables,
        fingerprint_fn=_split_output_fingerprint, package_key_fn=package_key)"#,
        ),
        (
            r#"    note, pkg_key = tool_inputs.split_cache_valid(
        pkg, g, key, write_tables=write_tables, key_file=kf, output_key_file=outputkf,
        fingerprint_fn=fingerprint, package_key_fn=package_key,
    )"#,
            r#"    note, pkg_key = split_cache_valid(
        pkg, g, key, write_tables=write_tables, key_file=kf, output_key_file=outputkf,
    )"#,
        ),
        (
            "    return tool_inputs.package_key(pkg, fingerprint_fn=fingerprint)",
            "    return _shader_key('package', pkg)",
        ),
    ] {
        ensure!(
            script.matches(anchor).count() == 1,
            "Unexpected shader cache adapter anchor {anchor}"
        );
        *script = script.replacen(anchor, body, 1);
    }
    Ok(())
}
