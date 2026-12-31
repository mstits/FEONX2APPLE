//! Keep the pinned ABI numbers and Metal helper strings available at the
//! boundary. The worker hands each complete source to the Rust side pass.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt_abi(abi: &mut String) -> Result<()> {
    let marker = "    return transform\n";
    ensure!(
        abi.matches(marker).count() == 1,
        "Missing shader bridge return"
    );
    let at = abi.find(marker).context("Missing shader bridge")?;
    abi.insert_str(
        at,
        r#"    class LibraryPart(ctypes.Structure):
        _fields_ = [('data', ctypes.c_void_p), ('size', ctypes.c_size_t)]

    lib.feo_shader_cut.argtypes = buf + buf + (ctypes.POINTER(LibraryPart), ctypes.c_size_t)
    lib.feo_shader_cut.restype = ctypes.c_void_p
    lib.feo_shader_cut_free.argtypes = (ctypes.c_void_p,)
    lib.feo_shader_cut_free.restype = None

    def cut(data, groups):
        data = bytes(data)
        request = json.dumps(list(map(list, groups)), separators=(',', ':')).encode()
        parts = (LibraryPart * (len(groups) + 2))()
        owner = lib.feo_shader_cut(data, len(data), request, len(request), parts, len(parts))
        if not owner: raise RuntimeError('Rust Metal library split failed')
        try:
            if parts[0].data:
                raise ValueError(ctypes.string_at(parts[0].data, parts[0].size).decode())
            return tuple(ctypes.string_at(p.data, p.size) for p in parts[1:])
        finally:
            lib.feo_shader_cut_free(owner)

    transform.cut = cut

"#,
    );
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let (header, rest) = script
        .split_once("import re, struct\n")
        .context("Missing side library imports")?;
    let constants = rest
        .lines()
        .filter(|line| line.starts_with("VS_") || line.starts_with("BODY = "))
        .collect::<Vec<_>>();
    ensure!(
        constants.len() == 8 && rest.contains("def cut(lib, *groups):"),
        "Incomplete side library module"
    );
    *script = format!(
        "{header}import dmsh_abi, dmsh_alpha, dmsh_logic, dmsh_pull\n\n{}\n",
        constants.join("\n")
    );
    script.push_str(r#"

def _close(src, i, o, c):
    return _feo_shader('side', 'close', msl=src, index=i, open=o, shut=c)


def _params(s):
    return _feo_shader('side', 'params', msl=s)


def entries(msl, skip=()):
    return _feo_shader('side', 'entries', msl=msl, skip=list(skip))


def entry(msl, name):
    return _feo_shader('side', 'entry', msl=msl, name=name)


def body(msl):
    span = _feo_shader('side', 'body', msl=msl)
    return tuple(span) if span is not None else None


def shared_body(msl):
    return _feo_shader('side', 'shared_body', msl=msl)


def calling(e, name, ret, tail):
    return _feo_shader('side', 'calling', entry=e, name=name, ret=ret, tail=tail)


def unit(msl):
    return tuple(_feo_shader('side', 'unit', msl=msl, alpha_slot=dmsh_abi.ALPHA_BUFFER,
                             logic_slot=dmsh_abi.LOGIC_BUFFER, first=dmsh_abi.LOGIC_FC,
                             alpha_helper=dmsh_alpha.HELPER, logic_helper=dmsh_logic.HELPER))


def _bc_struct(full):
    return _feo_shader('side', 'bc_struct', msl=full, slot=dmsh_abi.BIAS_Z0_FC)


def vs_entries(src):
    return dict(_feo_shader('side', 'vs_entries', msl=src))


def vs_unit(full, pulled=None, shadowed=None, with_bias=False):
    return tuple(_feo_shader('side', 'vs_unit', msl=full, pulled=pulled, shadowed=shadowed,
                             bias=bool(with_bias), slot=dmsh_abi.BIAS_Z0_FC,
                             fetch=dmsh_pull.FETCH if pulled else '', wide=dmsh_pull.WL_MSL if pulled else ''))


def cut(lib, *groups):
    return _feo_shader.cut(lib, groups)
"#);
    Ok(())
}
