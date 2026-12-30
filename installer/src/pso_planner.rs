//! Adapt the pinned pipeline builder to one Rust call per plan or script.
//! Keep the tuple and mapping shapes consumed by metal-tt cache readers.
use anyhow::{Context, Result, ensure};

const PLANNER: &str = r#"def _feo_plan(action, root, **fields):
    return _feo_pso('pso-planner', dict(action=action, root=str(Path(root).resolve()), **fields))


def _feo_declarations(lib_dir, libraries):
    names = list(dict.fromkeys(libraries))
    if not names: return {}
    tables = _feo_plan('declarations', lib_dir, libraries=names)
    return {name: {k: tuple(v) for k, v in rows} for name, rows in zip(names, tables, strict=True)}


def constants(path):
    path = Path(path)
    return {k: tuple(v) for k, v in _feo_plan('constants', path.parent, file=path.name)}


def functions(path):
    return {k: bool(v) for k, v in constants(path).items()}


def vertex_entry(vj, zero):
    return _feo_pso('pso-planner', dict(action='vertex', vertex=vj, zero=bool(zero)))


def plan(lib_dir, chain, pairs, zero):
    bases, rest, left = _feo_plan('plan', lib_dir, chain=chain, pairs=list(pairs), zero=bool(zero), values=HOST_CONSTANTS)
    return list(map(tuple, bases)), list(map(tuple, rest)), left


def plan_compute(lib_dir, chain, shaders, pool_mark_off_shaders=None):
    pipes, left = _feo_plan('compute', lib_dir, chain=chain, libraries=list(shaders),
                             values=HOST_CONSTANTS, manifest=list(pool_mark_off_shaders or ()))
    return list(map(tuple, pipes)), left


"#;

const SCRIPT: &str = r#"def cut_entries(lib_dir, bases, computes=()):
    return set(map(tuple, _feo_plan('cuts', lib_dir, bases=list(bases), computes=list(computes))))


def _feo_script_fields(bases, computes, constants_map, sparse_off_false):
    sparse = sparse_off_false or ()
    return dict(bases=list(bases), computes=list(computes),
                values=HOST_CONSTANTS if constants_map is None else constants_map,
                sparse_bases=[b for k, b in sparse if k == 'b'], sparse_computes=[c for k, c in sparse if k == 'c'],
                sparse_id=abi.SPARSE_OFF_FC, pool_id=abi.POOL_MARK_FC)


def _feo_write_script(path, lib_dir, bases, computes=(), constants_map=None, sparse_off_false=None):
    # Compiler jobs only need the file. Keep the expanded descriptors in Rust.
    return _feo_plan('write_script', lib_dir, path=str(path),
                     **_feo_script_fields(bases, computes, constants_map, sparse_off_false))


def script(lib_dir, bases, computes=(), constants_map=None, sparse_off_false=None):
    cfg = _feo_plan('script', lib_dir, **_feo_script_fields(bases, computes, constants_map, sparse_off_false))
    # Expand the identical attachment template here, keeping the subprocess
    # transfer proportional to the number and size of function labels.
    template = dict.fromkeys(COLOUR, 'Unspecialized')
    for render in cfg['pipeline_descriptors']['render_pipeline_descriptors']:
        render['color_attachments'] = [template.copy() for _ in range(8)]
    return cfg


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = driver
        .find("def write_script(path, configuration):")
        .context("Missing pipeline publisher")?;
    let end_mark = "    finally: part.unlink(missing_ok=True)";
    let end = start
        + driver[start..]
            .find(end_mark)
            .context("Missing pipeline publisher end")?
        + end_mark.len();
    driver.replace_range(
        start..end,
        r#"def write_script(path, configuration):
    # Avoid escaping an entire Metal configuration twice on its way to disk.
    pack = Path(__file__).resolve().parents[2] / 'mac/feo-pack'
    with subprocess.Popen([pack, 'pso-planner', 'publish', path], stdin=subprocess.PIPE,
                          stderr=subprocess.PIPE) as proc:
        _, err = proc.communicate(json.dumps(configuration, separators=(',', ':')).encode('ascii'))
    if proc.returncode: raise ValueError(err.decode('utf-8', 'replace').strip())"#,
    );
    for (start, end, body) in [
        (
            "        cfg = script(real_dir, sb, sc, cmap,",
            "        try: compile_archive(js, part,",
            "        _feo_write_script(js, real_dir, sb, sc, cmap, sparse_off_false=sp)\n",
        ),
        (
            "    configuration = script(lib_dir, bases, computes, cmap)\n",
            "    st = stamp(chain, zero, text)",
            r#"    if a.script_only:
        _feo_write_script(js, lib_dir, bases, computes, cmap)
    else:
        # Archive keys below still consume the in-memory configuration.
        configuration = script(lib_dir, bases, computes, cmap)
        write_script(js, configuration)
"#,
        ),
        ("def functions(path):", "def needs_cut(", PLANNER),
        ("def cut_entries(", "def write_script(", SCRIPT),
        (
            "    declared_cache = {}\n    def fn_has_sparse(",
            "    def item_has_sparse(",
            r#"    declared_cache = None
    def fn_has_sparse(lib, entry):
        nonlocal declared_cache
        if declared_cache is None:
            declared_cache = _feo_declarations(lib_dir, (lib for item in items for lib, _ in _item_fns(item)))
        return 'dm_sparse_off' in declared_cache[lib].get(entry, ())
"#,
        ),
        (
            "            checked = {}\n            for k, b in sfb:",
            "                    if 'dm_sparse_off' in checked",
            r#"            checked = _feo_declarations(lib_dir, (lib for k, b in sfb if k == 'b' for lib, _ in _base_fns(b)))
            for k, b in sfb:
                if k != 'b': continue
                for lib, entry in _base_fns(b):
"#,
        ),
        (
            "    cuts = {}\n    for js, d in data.items():",
            "    for js, d in data.items():",
            "    cuts = _feo_declarations(real, found)\n",
        ),
        (
            "            if h not in cuts:\n                try: cuts[h] = constants(found[h])",
            "            if not needs_cut(",
            "",
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected PSO planner marker {start:?}"
        );
        let from = driver.find(start).context("Missing PSO planner start")?;
        let to = from
            + driver[from..]
                .find(end)
                .context("Missing PSO planner end")?;
        ensure!(to > from, "Empty PSO planner range");
        driver.replace_range(from..to, body);
    }
    Ok(())
}
