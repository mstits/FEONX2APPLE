//! Keep database transactions, callbacks and JSON serialization in their
//! original worker. Rust plans disk/cache transfers and failure cleanup.
use anyhow::{Context, Result, ensure};

fn replace(script: &mut String, start: &str, stop: &str, body: &str) -> Result<()> {
    ensure!(
        script.matches(start).count() == 1,
        "Unexpected shader staging anchor {start}"
    );
    let begin = script
        .find(start)
        .context("Missing shader staging anchor")?;
    let end = script[begin..]
        .find(stop)
        .with_context(|| format!("Missing shader staging boundary {stop}"))?;
    script.replace_range(begin..begin + end, body);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    replace(
        script,
        "# The Mac compile is dmsh_chain.MAC_METAL",
        "def mac_compile(",
        r#"def xcrun_out(*args): return subprocess.run(['xcrun', '-sdk', 'macosx', *args], capture_output=True, text=True, check=True).stdout.strip()
MAC_RECORD, MAC_RUN, MAC_LINK, METAL_DEPTH, METAL_FP = _feo_shader('cache_stage', 'metal',
    flags=dmsh_chain.MAC_METAL, paths=None if SOURCE_ONLY else
        [xcrun_out('-f', 'metal'), xcrun_out('--show-sdk-path'), xcrun_out('-f', 'metallib')],
    mac=None if SOURCE_ONLY else dmsh_mtlcache.compiler_id('macosx'),
    ios=dmsh_mtlcache.compiler_id('iphoneos') if IOSOUT and not SOURCE_ONLY else None)
"#,
    )?;
    replace(
        script,
        "def atomic_json(path, value):",
        "def source_without_rule_bodies(",
        r#"def atomic_json(path, value):
    os.makedirs(os.path.dirname(path), exist_ok=True)
    data = json.dumps(value, ensure_ascii=False, indent=1).encode()
    dmsh_mtlcache._result(_feo_shader.mtlcache('write', [data], paths=[os.fsdecode(path)]))

"#,
    )?;
    replace(
        script,
        "    return ('lock\\0' + open(dmsh_chain.LOCK)",
        "# The profile keys",
        r#"    with open(dmsh_chain.LOCK) as lock:
        return _feo_shader('cache_stage', 'fingerprint', lock=lock.read(), options=dmsh_chain.options(),
            xlate=dmsh_chain.xlate_source_sha(), xc=repr(XC), mac=MAC_RECORD, ios=ios_metal.RECORD if IOSOUT else '',
            metal=METAL_FP, cross=sc.stdout + sc.stderr)

"#,
    )?;
    replace(
        script,
        "STAGE = 'stage/' + hashlib.sha256(",
        "\n",
        "STAGE = _feo_shader('cache_stage', 'id', out=os.path.realpath(out))",
    )?;
    replace(
        script,
        "def commit(key='', names=None):",
        "    check_reset()\n    old = OLD_IMAGE.get(label)",
        r#"def commit(key='', names=None):
    before = getattr(STORE, 'resets', 0)
    with STORE.batch():
        staged = _feo_shader('cache_stage', 'stage', prefix=STAGE, key=key, names=names,
            roots=[os.fsdecode(stage_dir(t)) for t in ('mac', 'ios')])
        for entry, path in staged: STORE.put_file(entry, path)
    if not STORE.full and getattr(STORE, 'resets', 0) == before:
        for _, path in staged: os.unlink(path)

def publish_library(label, on_progress=None):
    d, sd = os.fsdecode(label_dir(label)), os.fsdecode(stage_dir(label))
    image, prefix = shader_lib.image_of(d), f'{STAGE}/{label}/'
    def failure(reset=False, rollback=(), **details):
        fatal, message, cleanup = _feo_shader('cache_stage', 'failure', image=image, dir=d, scratch=sd,
            reset=reset, stamp=None if want else dmsh_chain.STAMP, **details)
        for path in (*rollback, *cleanup):
            try: os.unlink(path)
            except OSError: pass
        if reset: STORE.delete_prefix(prefix)
        if fatal: sys.exit(message)
        return message
    def check_reset(remove_image=False):
        if getattr(STORE, 'resets', 0) != globals().get('STAGE_RESETS', 0):
            failure(reset=True, attempted=remove_image)
"#,
    )?;
    // On a large failed build, keep full paths and the rollback list out
    // of the JSON payload. Existence must be rechecked at each write.
    replace(
        script,
        "        cache_full = getattr(STORE, 'full', False)",
        "        print(warning, flush=True)",
        r#"        details = dict(error=str(error), errno=getattr(error, 'errno', None), io=isinstance(error, OSError),
            full=getattr(STORE, 'full', False), old=old is not None, staged=bool(staged))
        written = []
        warning = failure(**details)
        try:
            os.makedirs(d, exist_ok=True)
            copies, cached = _feo_shader('compiler', 'restore', scratch=sd, prefix=prefix, staged=names,
                loose=os.listdir(sd) if sd != d and os.path.isdir(sd) else [])
            for disk, group in ((True, copies), (False, cached)):
                for name in group:
                    dst = os.path.join(d, name)
                    if os.path.exists(dst): continue
                    if disk: shutil.copyfile(os.path.join(sd, name), dst)
                    elif not STORE.to_file(prefix + name, dst): continue
                    written.append(dst)
        except OSError as second:
            failure(**details, rollback=written, second=str(second), second_errno=getattr(second, 'errno', None))
"#,
    )?;
    replace(
        script,
        "def cache_outputs(",
        "def cache_lookup(",
        r#"def cache_outputs(key, digest, cached=False, *, transfer=False):
    root, files = cache_path(digest), {}
    for label in ('mac', 'ios'):
        directory = stage_dir(label)
        if not directory: continue
        prefix = f'{root}/{label}/'
        rows = _feo_shader('cache_stage', 'outputs', key=key, label=label, directory=os.fsdecode(directory),
            compile=label in TARGETS, rt=label != 'mac' and dmsh_rt_compile.is_rt_key(key), transfer=transfer,
            prefix=prefix, entries=list(STORE.names(prefix)) if cached else None)
        if rows is None: return None
        files[label] = rows
    return [row for group in files.values() for row in group] if transfer else (root, files)

def restore_cache(key, digest):
    files = cache_outputs(key, digest, cached=True, transfer=True)
    if files is None: return False
    for entry, dst, reflection in files:
        if reflection:
            data = STORE.get(entry)
            if data is None: return False
            dmsh_mtlcache._result(_feo_shader.mtlcache('write', [_feo_shader.cache_chain(data, CHAIN)], paths=[dst]))
        elif not STORE.to_file(entry, dst): return False
    return True

"#,
    )?;
    replace(
        script,
        "    found = cache_outputs(key, digest)\n",
        "        metadata = dict(zip(_cache_fields",
        r#"    files = cache_outputs(key, digest, transfer=True)
    if files is None: return
    with STORE.batch():
        for entry, src, reflection in files:
            if reflection:
                with open(src) as f: value = json.load(f)
                for field in _cache_omit: value.pop(field, None)
                STORE.put(entry, json.dumps(value, ensure_ascii=False, indent=1).encode())
            else: STORE.put_file(entry, src)
"#,
    )
}
