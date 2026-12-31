//! Adapt the pinned Mac dmsh_build worker after its shader finish hooks.
//! Python owns the descriptors used by rec_of and the cache's raw row bytes.
use anyhow::{Context, Result, ensure};

fn section(script: &mut String, start: &str, end: &str, text: &str) -> Result<()> {
    ensure!(
        script.matches(start).count() == 1,
        "Missing or ambiguous shader build hook {start}"
    );
    let first = script.find(start).context("Missing shader build hook")?;
    let length = script[first..]
        .find(end)
        .with_context(|| format!("Missing shader build boundary {end}"))?;
    script.replace_range(first..first + length, text);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "if SOURCE_ONLY and IOSOUT:",
        "if IOSOUT:\n    sys.path.insert",
        r#"try:
    _targets, IOS_PULL = _feo_shader('build', 'targets', source=SOURCE_ONLY, ios=bool(IOSOUT),
        requested=os.environ.get('DMSH_TARGETS', ''), pull=os.environ.get('DMSH_IOS_PULL'))
except ValueError as error: sys.exit(str(error))
TARGETS = set(_targets)
if 'ios' not in TARGETS: IOSOUT = None
"#,
    )?;
    section(
        script,
        "def record_index(path):",
        "def clone(src, dst):",
        r#"def record_index(path):
    from dmsh_abi import _feo_shader
    fd = os.open(path, os.O_RDONLY)
    try:
        rows = _feo_shader('build', 'records', fd=fd)
        return fd, {key: (start, end) for key, start, end in rows}
    except BaseException:
        os.close(fd)
        raise

"#,
    )?;
    section(
        script,
        "pc_of, loc, RT_KEYS = {}, {}, set()",
        "def vertex_ab(",
        r#"pc_of, loc, RT_KEYS = {}, {}, set()
def _shader_tables(path):
    with open(path, 'rb') as stream: data = stream.read()
    conflicts = b''
    if os.path.isfile(path + '.conflicts.tsv'):
        with open(path + '.conflicts.tsv', 'rb') as stream: conflicts = stream.read()
    raw, other, rows, rt = _feo_shader('build', 'map', source=data.decode(), conflicts=conflicts.decode())
    for key, name, number, pc in rows:
        pc_of.setdefault(key, pc)
        loc.setdefault(key, (name, int(number)))
    RT_KEYS.update(rt)
    return ({k: data[a:b] for k, a, b in raw}, {k: conflicts[a:b] for k, a, b in other})

MAP_ROWS, MAP_CONFLICT_ROWS = _shader_tables(MAP)

"#,
    )?;
    section(
        script,
        "def load_pairs(game, package):",
        "PAIRS = load_pairs(",
        r#"def load_pairs(game, package):
    tables = []
    for table in ('shader_pairs.tsv', 'pso_pairs.tsv'):
        path = str(game.table(table))
        if not os.path.isfile(path): path = os.path.join(os.path.dirname(os.path.abspath(package)), table)
        if os.path.isfile(path):
            with open(path) as stream: tables.append(stream.read())
    pairs = collections.defaultdict(set)
    for v, p in _feo_shader('build', 'pairs', tables=tables): pairs[v].add(p)
    return pairs

"#,
    )?;
    section(
        script,
        "BUILD_RT = bool(RT_KEYS) and (not want or not RT_KEYS.isdisjoint(want))\n",
        "keys = [key for key in keys if key not in RT_KEYS]",
        "",
    )?;
    section(
        script,
        "def owned_output(label, key):",
        "OLD_IMAGE = {}",
        r#"BUILD_RT, _owned_rt = _feo_shader('build', 'ownership', catalog=bool(RT_KEYS),
    partial=bool(want), requested=not RT_KEYS.isdisjoint(want), stamps=STAMP_BEFORE, current=INPUTS)
def owned_output(label, key):
    return _owned_rt[label] if dmsh_rt_compile.is_rt_key(key) else key in want
"#,
    )
}
