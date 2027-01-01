//! The splitter keeps its tuple API, file handles and GLSLC / RT callbacks.
//! The Rust reader returns ranges into the original mapping or inflated bytes.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def rdhs_nvn2_payload(d, payload, end, where):",
        "BSA105 = ",
        r#"def _rdhs(mode, data, label, **options):
    try: return _scan_data('rdhs', data, mode=mode, label=label, **options)
    except ValueError as e: red(str(e))

def _rdhs_rows(mode, d, label, **options):
    rows, decoded = _rdhs(mode, d, label, **options)
    src, out = decoded or d, []
    for name, st, c, nc, k, nk, *rt in rows:
        ctl, code = src[c:c+nc], src[k:k+nk]
        if rt and (why := check(rt[0], st, ctl, code)): red(f'{rt[0]}: {why}')
        out.append((c if mode == 'payload' else name, st, ctl, code))
    return out

def rdhs_nvn2_payload(d, payload, end, where):
    return _rdhs_rows('payload', d, where, payload=payload, end=end)[0]

def rdhs_switch2_shaders(d, label):
    return _rdhs_rows('switch2', d, label)

def rdhs_nvn2_shaders(d, label, static):
    return _rdhs_rows('static' if static else 'material', d, label)

def rdhs_shaders(path, label):
    from romfs import mmap
    out, pos, first = [], 0, 0
    with open(path, 'rb') as f:
        f.seek(-16, 2)
        with mmap.mmap(f.fileno(), 0, access=mmap.ACCESS_READ) as d:
            while pos is not None:
                (rows, pos, error), data = _rdhs('legacy', d, label, pos=pos, first=first)
                for at, start, size in rows:
                    got = glslc_shaders(data[start:start+size], f'{label}@{at:#x}', need=False)
                    if not got: red(f'{label}: record {first} at {at:#x} holds no whole GLSLC output')
                    out += got
                    first += 1
                if error: red(error)
    return out

def fzlc_shaders(path, label):
    with open(path, 'rb') as f: _, data = _rdhs('fzlc', f.read(), label)
    return glslc_shaders(data, label, need=False)

def shadercache_nx_framing(d):
    return _rdhs('framing', d, '')[0]

def is_shadercache_nx(d): return shadercache_nx_framing(d) is not None

def shadercache_nx(d, label, need=True):
    return _rdhs_rows('nx', d, label, need=bool(need))

"#,
    )?;
    section(
        script,
        "def fxp_shaders(d, label):",
        "def bsa_shaders(path, label):",
        "def fxp_shaders(d, label):\n    return _rdhs_rows('fxp', d, label)\n\n",
    )
}
