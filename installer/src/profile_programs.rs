//! Preserve the driver's live Game objects and file handles. The normal
//! profile provider sends only ordered search roots to the Rust scanner.
use anyhow::{Context, Result, ensure};

const LOOKUP: &str = r#"from functools import lru_cache as _cache_program_field
_FILE_PROFILE = gamemod.load


def _feo_program_lookup(mode, app, *, key='', siblings=(), follow=False, base=None, packed_with=None, rows=None):
    roots = []
    if rows is None:
        rows = {}
        if gamemod.load is _FILE_PROFILE:
            roots = list(map(str, gamemod.search_dirs()))
        else:
            # Embedded callers may supply profiles without a game.tsv.
            for pid in dict.fromkeys([app, *(pid for _, pid in siblings if follow)]):
                try: g = gamemod.load(f'{pid:016X}')
                except SystemExit: continue
                if g is None: continue
                names = [key] if mode == 'key' else ['programs', 'program_of']
                rows[pid] = {k: v for k in names if isinstance(v := g.get(k, ''), str)}
    request = dict(app=app, key=key, roots=roots, rows=rows, siblings=siblings,
                   follow=follow, base=base, packed_with=packed_with)
    try:
        proc = subprocess.run([_FEO_PACK, 'profile-programs', mode], input=json.dumps(request),
                              capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise BuildError(str(e)) from e
    if proc.returncode: raise BuildError(proc.stderr.strip().removeprefix('Error: ') or 'Program selection failed')
    try: return json.loads(proc.stdout)
    except ValueError as e: raise BuildError('Invalid profile lookup result') from e


def profile_key(app, key):
    return _feo_program_lookup('key', app, key=key)


def profile_program_of(app):
    return _feo_program_lookup('parent', app)


@_cache_program_field(maxsize=16)
def _feo_program_field(raw):
    # Cache only immutable field text, never a profile or search result.
    return tuple(_feo_program_lookup('members', 0, rows={0: {'programs': raw}}))


def profile_programs(app_or_g):
    if not hasattr(app_or_g, 'get'):
        return set(_feo_program_lookup('members', app_or_g))
    raw = app_or_g.get('programs', '')
    return set(_feo_program_field(raw)) if isinstance(raw, str) and raw else set()


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, body) in [
        ("def profile_key(app, key):", "def scan_nup(", LOOKUP),
        (
            "        if program is None and want != app and (first := profile_program_of(app))",
            "    except (pack_nup.Error, OSError) as e:",
            r#"        index, own = _feo_program_lookup('nup', app, siblings=[(i, row[0]) for i, row in n.siblings.items()],
                                         follow=program is None and want != app, packed_with=packed_with)
        if index is not None: app, base, vers, dlc = pack_nup.scan(n, index)
        own = set(own)
        n.apart = {i for i, row in n.siblings.items() if row[0] in own}
    except BuildError:
        if n is not None: n.close()
        raise
"#,
        ),
        (
            "            if program is None:\n                sel = max(progs)",
            "            if package and package != 'v0':",
            r#"            if program is not None and program not in progs: raise BuildError(f'{dump} holds no program {program}')
            sel = max(progs) if program is None else program
            index, under = _feo_program_lookup('dump', ids[sel], siblings=sorted(ids.items()),
                                              follow=program is None and want != ids[sel], base=app, packed_with=packed_with)
            if index is not None: sel = index
            pid = ids[sel]
"#,
        ),
        (
            "                if packed_with == app or profile_program_of(pid) == app:",
            " fam['under'] = progs[0] / 'romfs'",
            "                if under:",
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected profile hook {start:?}"
        );
        let first = driver.find(start).unwrap();
        let last = first
            + driver[first..]
                .find(end)
                .context("Missing profile program boundary")?;
        driver.replace_range(first..last, body);
    }
    Ok(())
}
