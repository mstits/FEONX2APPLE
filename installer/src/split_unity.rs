//! Share native Unity table readers between UnityFS helpers and the splitter.
//! Retain the worker's existing Node objects and borrowed type-tree cache.
use crate::shader_split::section;
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def unity_program(",
        "def unity_stages(",
        r#"def unity_program(code, where, stage=None, *, nvn2=False):
    try: rows, _ = _scan_data('unity', code, op='program', label=str(where), stage=stage, nvn2=bool(nvn2))
    except ValueError as e: red(str(e))
    return [(st, code[a:b], code[b:c]) for st, a, b, c in rows]

"#,
    )
}

pub(crate) fn helpers(script: &mut String) -> Result<()> {
    section(
        script,
        "def common_strings(",
        "class Node:",
        r#"def _unity(op, d, **options):
    from decomp import _scan_data
    try: return _scan_data('unity', d, op=op, **options)[0]
    except ValueError as e:
        message = str(e)
        if message.startswith('struct.error: '): raise struct.error(message[14:]) from None
        if message.startswith('IndexError: '): raise IndexError(message[12:]) from None
        raise

def common_strings(image):
    return dict(_unity('common', image))

"#,
    )?;
    let from = script
        .find("def text_assets(")
        .context("Missing Unity text reader")?;
    script.truncate(from);
    script.push_str(r#"def text_assets(d, common):
    for pid, name, a, b in _unity('text', d):
        yield pid, name, d[a:b]

def _tables(d, common, want, trees):
    def resolve(s):
        return s if isinstance(s, str) else common.get(s, f'?{s}')
    le, doff, classes, objects = _unity('tables', d)
    tlist = []
    for cid, off, nodes in classes:
        h = d[off:off+16]
        root = None
        if nodes is not None:
            stack = []
            for level, ty, name, size, flags in nodes:
                node = Node(resolve(ty), resolve(name), size, flags)
                del stack[level:]
                if stack: stack[-1].kids.append(node)
                else: root = node
                stack.append(node)
            if trees is not None and (want is None or cid in want): trees.setdefault((cid, h), root)
        elif trees is not None: root = trees.get((cid, h))
        tlist.append((cid, h, root))
    return le, doff, tlist, list(map(tuple, objects))

def is_serialized(d):
    return len(d) >= 48 and _unity('serialized', d)

def shader_programs(sh, only=None):
    blob = sh['compressedBlob']
    for i, plat in enumerate(sh['platforms']):
        offs, clen, dlen = sh['offsets'][i], sh['compressedLengths'][i], sh['decompressedLengths'][i]
        legacy = not isinstance(offs, list)
        segments = [(offs, clen, dlen)] if legacy else zip(offs, clen, dlen)
        data = [_lz4(blob[o:o+c], u) for o, c, u in segments]
        if not data: continue
        for k, seg, a, b in _unity('index', data[0], only=None if only is None else list(only), legacy=legacy):
            yield plat, k, data[seg][a:b]

def subprogram(b):
    version, kind, keywords, local, start, end, aligned = _unity('subprogram', b)
    return version, kind, keywords, local, b[start:end], aligned
"#);
    Ok(())
}
