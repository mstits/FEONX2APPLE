//! Keep the script's public decoder functions, including their distinct
//! failure conventions. The binary payloads bypass the JSON metadata.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def apf_decompress(raw, usz, comp, where):",
        "def apf_entries(f, size, label):",
        r#"def _checked_zlib(data, where, codec, **fields):
    try: return _scan_data('aplib', data, codec=codec, **fields)[1]
    except ValueError as error:
        if str(error) == 'Python int too large to convert to C ssize_t': raise OverflowError(str(error)) from None
        red(f'{where}: {error}')

def apf_decompress(raw, usz, comp, where):
    if comp == 5:
        try: return lz4_block(raw, usz)
        except ValueError as e: red(f'{where}: {e}')
    if comp not in (0, 1): return None
    out = _checked_zlib(raw, where, 'apf', n=usz, plain=comp == 0)
    return raw if comp == 0 else out

"#,
    )?;
    section(
        script,
        "def inflate_exact(d, start, size, decoded, label):",
        "def gdat_shaders(d, label):",
        r#"def inflate_exact(d, start, size, decoded, label):
    with memoryview(d)[start:start+size] as data:
        return _checked_zlib(data, label, 'exact', n=decoded)

"#,
    )?;
    section(
        script,
        "def ktgl_lnk_inflate(data, offset, stored_size, raw_size, where, limit=None):",
        "def ktgl_lnk_shaders(path, label):",
        r#"def ktgl_lnk_inflate(data, offset, stored_size, raw_size, where, limit=None):
    return _checked_zlib(data, where, 'lnk', offset=offset, stored=stored_size, n=raw_size, limit=limit)


"#,
    )?;
    section(
        script,
        "def kt_gz(d):",
        "def kt_shaders(d, label, out):",
        r#"def _chunked_zlib(codec, data):
    try: status, out = _scan_data('aplib', data, codec=codec)
    except ValueError as e: raise struct.error(str(e)) from None
    return None if status is False else out

def kt_gz(d): return _chunked_zlib('kt', d)
def gust_gz(d): return _chunked_zlib('gust', d)
def ktgl_zl(d): return _chunked_zlib('ktgl', d)

"#,
    )?;
    section(
        script,
        "def aplib_decompress(src, max_out):",
        "def keen_pak_shaders(d, label):",
        r#"def aplib_decompress(src, max_out):
    return _scan_data('aplib', src, codec='aplib', n=max_out)[1]


"#,
    )?;
    section(
        script,
        "def haxe_b64_decode(data):",
        "def kha_shaders(img, label):",
        r#"def haxe_b64_decode(data):
    invalid, out = _scan_data('aplib', data, codec='haxe')
    if invalid is not None: raise KeyError(invalid)
    return out


"#,
    )?;
    section(
        script,
        "def retro_lzss8(s, n):",
        "def retro_main_forms(d, label):",
        r#"def retro_lzss8(s, n):
    status, out = _scan_data('aplib', s, codec='retro', n=n)
    return None if status is False else out

"#,
    )?;
    section(
        script,
        "def cry_lzss(src, n, label):",
        "def cpck_shaders(d, label):",
        r#"def cry_lzss(src, n, label):
    out = _scan_data('aplib', src, codec='cry', n=n)[1]
    if len(out) != n: red(f'{label}: LZSS gives {len(out)} of {n} bytes')
    return out

"#,
    )
}
