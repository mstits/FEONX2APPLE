//! Retain Python's compiler callbacks, process pools and transactional output.
//! One Rust call assembles each complete set of rewritten Metal shards.
use anyhow::{Context, Result};

fn replace(script: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    let at = script
        .find(start)
        .with_context(|| format!("Missing RT compiler boundary {start}"))?;
    let length = script[at..]
        .find(end)
        .with_context(|| format!("Missing RT compiler boundary {end}"))?;
    script.replace_range(at..at + length, body);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    replace(
        script,
        "from typing import Any",
        "import dmsh_abi as abi",
        "from dmsh_abi import _feo_shader\n\n",
    )?;
    replace(
        script,
        "_MANUAL = ",
        "def package_record(",
        r#"_ABI = {name: value for name, value in abi.VALUES.items() if name.startswith(('KIND_', 'RT_', 'C2_'))}


"#,
    )?;
    replace(
        script,
        "def library_key(",
        "def is_rt_key(",
        r#"def library_key(fingerprint: bytes) -> str:
    return _feo_shader('rt_compile', 'library', fingerprint=fingerprint.hex())


"#,
    )?;
    replace(
        script,
        "def index_document(",
        "def rewrite(",
        r#"def index_document(plans: Iterable[tuple[str, BuiltJob]], chain: str) -> dict:
    rows = [(key, [m.key for m in plan.modules]) for key, plan in plans]
    return dict(_feo_shader('rt_compile', 'index', plans=rows, chain=chain))


def cache_digest(plan: BuiltJob, tools: bytes, code: str, profile: bytes, *, key: str = KEY) -> str:
    manifest = json.dumps(plan.manifest, sort_keys=True, separators=(',', ':'))
    return _feo_shader('rt_compile', 'cache', key=key, manifest=manifest,
                       tools=tools.hex(), code=code, profile=profile.hex())


def translator_job(plan: BuiltJob, code_path: str, *, debug: bool, reduced: bool, key: str = KEY) -> dict:
    fields = _feo_shader('rt_compile', 'job', key=key, code=code_path, local=LOCAL,
                         debug=debug, reduced=reduced)
    return dict(fields, rt=plan.rt)


def _image_slot(name: str, descriptor_offset: int, key: str = KEY) -> int:
    return _feo_shader('rt_compile', 'image', key=key, name=name, offset=descriptor_offset, abi=_ABI)


def _reflect(action, key, msl, resources, **fields):
    return _feo_shader('rt_compile', action, key=key, msl=msl, res=resources, abi=_ABI,
                       compute=True, base=dmsh_reflect.SSBO['cs'],
                       helpers=dmsh_reflect.dmsh_geometry.HELPERS, **fields)


def bindings(msl: str, resources: dict, descriptor_offset: int, *, key: str = KEY) -> list[dict]:
    return list(map(dict, _reflect('bindings', key, msl, resources, offset=descriptor_offset)))


def reflection(plan: BuiltJob, source: str, resources: dict, chain: str, *, key: str = KEY,
               visible_functions: list[str] | None = None) -> dict:
    catalog = plan.manifest
    result = dict(_reflect('reflection', key, source, resources, catalog=catalog,
                           chain=chain, visible=visible_functions, local=LOCAL))
    # Reattach original ordered metadata and make a fresh copy of each entry.
    rt = dict(result['rt'])
    entries = {m['key']: [e.copy() for e in m['entries']] for m in catalog['modules']}
    result['rt'] = dict(resources['rt'], catalog=catalog, module_as_slots=dict(rt.pop('module_as_slots')),
                        module_entries=entries, **rt)
    result['bindings'] = list(map(dict, result['bindings']))
    return result


"#,
    )?;
    replace(script, "_FN_PREFIX = ", "def _rewrite_file(", "")?;
    replace(
        script,
        "    driver_src = rewritten_srcs[0]",
        "    for target, directory in outputs.items():",
        r#"    entries = [(s['name'], s['funcs'], src) for s, src in zip(shards[1:], rewritten_srcs[1:])]
    result = _feo_shader('rt_compile', 'vft', key=key, dispatch=vft_dispatch,
                         driver=rewritten_srcs[0], shards=entries)
    if isinstance(result, dict):
        raise KeyError(result['missing_call'])
    d, visible_functions, units = result
    vft_dir = root / 'vft'
    vft_dir.mkdir(exist_ok=True)
    unit_names = ['driver']
    for (name, _, _), body in zip(entries, units, strict=True):
        (vft_dir / f'{name}.metal').write_text(body)
        unit_names.append(name)
    (vft_dir / 'driver.metal').write_text(d)
    del rewritten_srcs, entries, result, units

"#,
    )?;
    Ok(())
}
