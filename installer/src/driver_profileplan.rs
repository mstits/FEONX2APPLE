//! Retain live package and profile callbacks. The survey and profile writer
//! share their Rust entry points with the standalone packer.
use anyhow::{Context, Result, ensure};

const BUILD: &str = r#"def same_build(nsp_dir, app, fam, keys, repo, env, skip=(), home=None, aliases=None):
    """Try candidate main build IDs against the selected profile provider."""
    import game as gamemod
    PROG.plan(1); PROG.stage('build ID lookup', step='reading the code modules')
    updates = list(fam['updates'])
    existing = bool(fam.get('extracted'))
    folder, choices = _driver_plan('profileplan', op='candidates', folder=nsp_dir, home=home or None,
        app=app, existing=existing, base=fam.get('base') is not None,
        updates=[(v, p is not None) for v, p in updates])
    work = Path(folder)
    targets = [(step, updates[i][1] if i is not None else None) for i, step in choices]
    candidates = None
    if existing or fam.get('dump'):
        candidates = _feo_build_inputs('candidates', [existing, [str(p or fam['base']) for _, p in targets]])
    for index, (step, upd) in enumerate(targets):
        PROG.set(step=step)
"#;

const HEADERS: &str = r#"_header_batch = ctypes.CFUNCTYPE(ctypes.c_ssize_t, ctypes.POINTER(ctypes.c_char_p))


def unknown_headers(files, most, known):
    from itertools import batched
    batches = batched(files, 512)
    data = failure = None
    @_header_batch
    def read(out):
        nonlocal data, failure
        try:
            batch = next(batches, ())
            if not batch: return 0
            data = json.dumps([(p.encode(errors='replace').decode(), n, h.hex()) for p, n, h in batch]).encode()
            out[0] = data
            return len(data)
        except BaseException as e:
            failure = e
            return -1
    lib = _profile_library()
    raw = lib.feo_profile_headers(json.dumps(_header_rules(known, most)).encode(), read)
    if failure is not None:
        lib.feo_driver_build_free(raw)
        if isinstance(failure, OSError): raise BuildError(str(failure)) from failure
        raise failure
    return _driver_reply(lib, raw)


"#;

const SURVEY: &str = r#"    for note in _driver_plan('profileplan', op='survey', work=work, request=request): say(note)
"#;

const LOOKUP: &str = r#"def _profile_library():
    lib = _driver_library()
    lib.feo_profile_lookup.argtypes, lib.feo_profile_lookup.restype = (ctypes.c_char_p,), ctypes.c_void_p
    lib.feo_profile_free.argtypes, lib.feo_profile_free.restype = (ctypes.c_void_p,), None
    lib.feo_profile_headers.argtypes, lib.feo_profile_headers.restype = (ctypes.c_char_p, _header_batch), ctypes.c_void_p
    return lib


def _profile_plan(req):
    return _driver_plan('profileplan', op='lookup', request=req)


"#;

const WRITE: &str = r#"    for note in _driver_plan('profileplan', op='write', directory=pdir, request=request):
        for line in (note + '\n').splitlines(): say(line)


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    const PREFIX: &str = "# feo survey and profile coordination ";
    ensure!(!driver.contains(PREFIX), "Duplicate profile plan adapter");
    let sources: &[&[u8]] = &[
        include_bytes!("../../packer/src/driver_profileplan.rs"),
        include_bytes!("../../packer/src/build_plan.rs"),
        include_bytes!("../../packer/src/profile_lookup.rs"),
        include_bytes!("../../packer/src/profile_writer.rs"),
    ];
    let build = format!("{PREFIX}{}\n{BUILD}", crate::hash(&sources.concat()));
    for (start, end, body) in [
        (
            "def same_build(nsp_dir, app, fam, keys, repo, env, skip=(), home=None, aliases=None):",
            "        if candidates is not None:\n            bid, error",
            build.as_str(),
        ),
        (
            "def unknown_headers(files, most, known):",
            "def survey_extracted(",
            HEADERS,
        ),
        (
            "    try:\n        result = subprocess.run([_FEO_PACK, 'build-plan', 'survey', work]",
            "    say(plan['report'])",
            SURVEY,
        ),
        ("def _profile_library():", "def _feo_profiles(", LOOKUP),
        (
            "    try:\n        proc = subprocess.run([_FEO_PACK, 'write-profile', pdir]",
            "# ---- Derived profile",
            WRITE,
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected profile plan hook {start}"
        );
        let at = driver.find(start).context("Missing profile plan hook")?;
        let stop = at
            + driver[at..]
                .find(end)
                .with_context(|| format!("Missing profile plan boundary {end}"))?;
        driver.replace_range(at..stop, body);
    }
    Ok(())
}
