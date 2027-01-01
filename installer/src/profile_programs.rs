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
            def load_row(pid):
                try: g = gamemod.load(f'{pid:016X}')
                except SystemExit: return
                if g is None: return
                names = [key] if mode == 'key' else ['programs', 'program_of']
                rows[pid] = {k: v for k in names if isinstance(v := g.get(k, ''), str)}
            load_row(app)
            if follow and siblings:
                other = _selection('sibling', row=rows.get(app, {}), siblings=siblings)
                if other is not None and other != app: load_row(other)
    request = dict(app=app, key=key, roots=roots, rows=rows, siblings=siblings,
                   follow=follow, base=base, packed_with=packed_with)
    return _selection('profile', mode=mode, query=request)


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
    let start = "def profile_key(app, key):";
    let stop = "def scan_nup(";
    ensure!(
        driver.matches(start).count() == 1 && driver.matches(stop).count() == 1,
        "Unexpected profile program hooks"
    );
    let first = driver
        .find(start)
        .context("Missing profile program lookup")?;
    let end = first
        + driver[first..]
            .find(stop)
            .context("Missing profile program boundary")?;
    driver.replace_range(first..end, LOOKUP);
    Ok(())
}
