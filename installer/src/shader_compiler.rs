//! Keep the existing Store and image-writer callbacks in the pinned build
//! worker. Rust chooses the source of each output and the recovery policy.
use anyhow::{Context, Result, ensure};

fn section(script: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    ensure!(
        script.matches(start).count() == 1,
        "Missing or ambiguous shader compiler hook {start}"
    );
    let first = script.find(start).context("Missing shader compiler hook")?;
    let count = script[first..]
        .find(end)
        .with_context(|| format!("Missing shader compiler boundary {end}"))?;
    script.replace_range(first..first + count, body);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def commit(key='', names=None):",
        "def cache_outputs(",
        r#"def commit(key='', names=None):
    staged = []
    before = getattr(STORE, 'resets', 0)
    with STORE.batch():
        labels = ('mac', 'ios')
        roots = [os.fsdecode(stage_dir(t)) for t in labels]
        groups = _feo_shader('compiler', 'stage', roots=roots, key=key, names=names)
        for label, root, group in zip(labels, roots, groups, strict=True):
            for name in group:
                path = os.path.join(root, name)
                STORE.put_file(f'{STAGE}/{label}/{name}', path)
                staged.append(path)
    if not STORE.full and getattr(STORE, 'resets', 0) == before:
        for path in staged: os.unlink(path)

def publish_library(label, on_progress=None):
    d, sd = os.fsdecode(label_dir(label)), os.fsdecode(stage_dir(label))
    image, prefix = shader_lib.image_of(d), f'{STAGE}/{label}/'
    def remove(path):
        try: os.unlink(path)
        except OSError: pass
    def clear_stamps():
        if not want:
            for root in {d, sd}: remove(os.path.join(root, dmsh_chain.STAMP))
    def check_reset(remove_image=False):
        if getattr(STORE, 'resets', 0) == globals().get('STAGE_RESETS', 0): return
        if remove_image: remove(image)
        clear_stamps()
        STORE.delete_prefix(prefix)
        sys.exit(f'[RED] the shader compile cache was reset during this build, dropping staged outputs; {image} was not written. '
                 f'Run the build again (or set DMSH_CAS to a local drive if the build folder is on a network share)')
    check_reset()
    old = OLD_IMAGE.get(label)
    old_img = romfs.Image(old) if old is not None else None
    entries = list(old_img.children(0)) if old_img is not None else []
    staged = STORE.blob_ids(prefix)
    check_reset()
    names = list(staged)
    previous, blobs, disk = _feo_shader('compiler', 'overlay', dir=d, scratch=sd, prefix=prefix,
        old=[n for n, _ in entries], staged=names, want=list(want),
        rt=old is not None and owned_output(label, 'rt_library'),
        stale=dmsh_chain.STAMP if old is not None and STAMP_BEFORE[label] != INPUTS else None)
    files, share = {}, {}
    for index in previous:
        name, k = entries[index]
        files[name] = str(old / name)
        share[name] = ('old', *old_img.entry(k)[:2])
    for index in blobs:
        key = names[index]
        name = key[len(prefix):]
        files[name] = lambda key=key: STORE.get(key)
        share[name] = ('blob', staged[key])
    for name, root in disk.items(): files[name] = os.path.join((d, sd)[root], name)
    try:
        os.makedirs(os.path.dirname(image), exist_ok=True)
        if on_progress: shader_lib.write(files, image, on_progress=on_progress, share=share or None)
        else: shader_lib.write(files, image, share=share or None)
        check_reset(remove_image=True)
    except (OSError, ValueError) as error:
        check_reset(remove_image=True)
        cache_full = getattr(STORE, 'full', False)
        def failure(second=None):
            fatal, message = _feo_shader('compiler', 'failure', image=image, dir=d, error=str(error),
                errno=getattr(error, 'errno', None), io=isinstance(error, OSError), full=cache_full,
                old=old is not None, staged=bool(staged), second=None if second is None else str(second),
                second_errno=getattr(second, 'errno', None))
            if fatal:
                clear_stamps()
                sys.exit(message)
            return message
        warning = failure()
        written = []
        try:
            os.makedirs(d, exist_ok=True)
            copies, cached = _feo_shader('compiler', 'restore', scratch=sd, prefix=prefix,
                loose=os.listdir(sd) if sd != d and os.path.isdir(sd) else [], staged=names)
            for name in copies:
                dst = os.path.join(d, name)
                if os.path.exists(dst): continue
                shutil.copyfile(os.path.join(sd, name), dst)
                written.append(dst)
            for name in cached:
                dst = os.path.join(d, name)
                if not os.path.exists(dst) and STORE.to_file(prefix + name, dst): written.append(dst)
        except OSError as second:
            for path in written: remove(path)
            failure(second)
        print(warning, flush=True)
        return
    STORE.delete_prefix(prefix)
    shutil.rmtree(d, ignore_errors=True)

"#,
    )?;
    section(
        script,
        "st = collections.Counter(r[1] for r in res)",
        "SLOTK = {abi.KIND_CBUF",
        "",
    )?;
    section(
        script,
        "noreg = [x for x in ok if any(",
        "shader_regressions.report_losses(ok)",
        r#"def _compiler_report(results):
    # Bound the temporary JSON to one chunk. Avoid sending the large constant
    # and resource payloads in reflection records across the bridge.
    chunks = []
    for start in range(0, len(results), 1024):
        rows = []
        for _, status, error, r in results[start:start+1024]:
            row = [status, error]
            if status == 'ok':
                bindings = [(b['kind'], b.get('reg'), b.get('msl_name'), bool(b.get('fetch1d')),
                             bool(b.get('fetch1d_size'))) for b in r['bindings']]
                row.extend((list(r['drv_reads']), r['drv_unfillable'], bindings, r['notes']))
            rows.append(row)
        chunks.append(_feo_shader('compiler', 'count', rows=rows, slots=list(SLOTK), unknown=abi.KIND_UNKNOWN))
    intro, details = _feo_shader('compiler', 'report', chunks=chunks, cache=PRE_STATS, fetch=BF_STATS,
        vin=VIN_STATS, side=SIDE_STATS, pull=PULL_STATS, bias=BC_STATS, mesh=list(MESH_STATS.items()),
        pixel=PV_STATS, vertex=list(PVM_STATS.items()))
    for line in intro: print(line)
    print(MTL.summary())
    for line in details: print(line)

_compiler_report(res)
ok = [r[3] for r in res if r[1] == 'ok']
"#,
    )
}
