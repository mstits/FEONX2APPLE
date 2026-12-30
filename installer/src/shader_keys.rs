//! Redirect the pinned build script's shader cache digests. Leave other stages
//! with their RomFS-aware fingerprint reader and keep the cache wire format.
use anyhow::{Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (anchor, body) in [
        (
            "    h = hashlib.sha256()\n    for it in items:",
            r#"    h = hashlib.sha256()
    hashes = _shader_hashes(items) if any(isinstance(it, _Translator) for it in items) else None
    for it in items:"#,
        ),
        (
            "        else:\n            tool_inputs.hash_item(h, kind, v)",
            r#"        elif kind == 'files' and hashes is not None:
            h.update(b'\0files\0')
            for p in map(Path, v):
                h.update(p.name.encode() + b'\0')
                h.update(next(hashes))
        else:
            tool_inputs.hash_item(h, kind, v)"#,
        ),
        (
            "    return ('files', [xlate])",
            r#"    return _Translator(('files', [xlate]))


class _Translator(tuple):
    """A normal files item that identifies the shader build's fingerprint."""


def _shader_hashes(items):
    # Hash all local files in a single pass, including the toolchain and translator.
    groups = [it[1] for it in items if isinstance(it, tuple) and len(it) == 2 and it[0] == 'files']
    if not all(isinstance(group, (list, tuple)) for group in groups): return None
    paths = [Path(p) for group in groups for p in group]
    if any(rfs._resolve(p) for p in paths): return None
    values = _feo_pack('shader-key', 'files', *paths).splitlines()
    if len(values) != len(paths) or not all(v == 'missing' or re.fullmatch('[0-9a-f]{64}', v) for v in values):
        raise BuildError('Invalid shader input digests')
    return (b'missing' if v == 'missing' else bytes.fromhex(v) for v in values)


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
