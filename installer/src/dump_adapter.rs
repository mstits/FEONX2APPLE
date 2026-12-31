//! Keep the pinned dump script's CLI, Path API, exception type and live
//! progress callbacks. Selection and filesystem work belong to feo-pack.
use crate::pinned;
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const API: &str = r#"import argparse, json, os, subprocess, sys
from pathlib import Path

_PACKER = Path(__file__).resolve().parents[1] / 'dm/mac/feo-pack'


class Error(Exception): pass


def _dump(op, data, say=None):
    payload = json.dumps({op: data}, default=os.fspath)
    try:
        p = subprocess.Popen([_PACKER, 'dump-pack'], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                             stderr=subprocess.STDOUT, encoding='utf-8', errors='replace')
    except OSError as e: raise Error(str(e)) from e
    with p:
        try:
            p.stdin.write(payload)
            p.stdin.close()
        except BrokenPipeError: pass
        result = []
        for line in p.stdout:
            if say is not None and line.startswith('{"say":'):
                say(json.loads(line)['say'])
            else: result.append(line)
        if p.wait(): raise Error(''.join(result).strip().removeprefix('Error: ') or f'{op} failed')
    try: return json.loads(''.join(result))['value']
    except (KeyError, TypeError, ValueError) as e: raise Error('Invalid dump result') from e


def program_id(npdm):
    npdm.stat()   # Preserve FileNotFoundError for absent optional metadata.
    return _dump('id', npdm)


def version_program_id(src, app): return _dump('version', (src, app))
def clone(src, dst): _dump('clone', (src, dst))
def has_code(src): return _dump('has_code', src)
def is_version(src): return _dump('is_version', src)
def is_dump(folder): return _dump('is_dump', folder)
def updates(folder): return {v: Path(p) for v, p in _dump('updates', folder)}
def programs(folder): return {i: Path(p) for i, p, _ in _dump('programs', folder)}
def _path(p): return None if p is None else Path(p)
def base_of(folder): return _path(_dump('base', folder))
def pick_icon(directory): return _path(_dump('icon', directory))
def copy_control(src, out): _dump('control', (src, out))
def layered_size(under, own): return _dump('size', (own, under))


def exefs(src, dst):
    if src.name != 'exefs': raise Error('Expected an exefs directory')
    try: p = subprocess.run([_PACKER, 'build-inputs', 'modules', src.parent, dst],
                            capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise Error(str(e)) from e
    if p.returncode: raise Error(p.stderr.strip().removeprefix('Error: ') or 'Module staging failed')


def control_sources(src, app=None):
    nacp, icon = _dump('sources', (src, app))
    return {'control.nacp': _path(nacp), 'icon.jpg': _path(icon)}


def inventory(dump):
    index = _dump('scan', dump)
    vers = {v: Path(p) for v, p in index['updates']}
    dlc = {tid: Path(p) for tid, p in index['dlc']}
    progs = {i: Path(p) for i, p, _ in index['programs']}
    ids = {i: pid for i, _, pid in index['programs']}
    return index['app'], vers, dlc, _path(index['base']), index['aoc_base'], progs, ids


def scan(dump): return inventory(dump)[:3]


def select_versions(app, base, vers, package):
    pid, base, updates = _dump('select', (app, base, list(vers.items()), package or ''))
    return pid, _path(base), [(v, Path(p)) for v, p in updates]


def pack(src, img, say=print, *, under=None, siblings=None):
    _dump('image', (src, img, under, siblings), say)


def pack_layered(under, own, img, say=print):
    pack(own, img, say, under=under)


def pack_version(src, app, out, say=print, under=None, siblings=None):
    roots = list((siblings or {}).items())
    _dump('stage', (src, app, out, under, roots))
    pack(src / 'romfs', out / 'RomFS.img', say, under=under, siblings=roots)


def pack_dlc(app, dlc, aoc, say=print, *, aoc_base=None):
    _dump('dlc', (app, aoc_base, aoc, list(dlc.items())), say)


"#;

pub fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("scripts/pack_dump.py");
    let mut script = pinned(
        &path,
        "6dc0ead4d0553e06a1e49f8caff8630a3fc44c3acee0f5524bab72cd6997e5eb",
    )?;
    let start = script
        .find("import argparse, filecmp,")
        .context("Missing dump imports")?;
    let end = script.find("def main():").context("Missing dump CLI")?;
    script.replace_range(start..end, API);
    let start = script
        .find("    dump = a.dump.resolve()")
        .context("Missing dump selection")?;
    let end = script
        .find("if __name__ ==")
        .context("Missing dump entry point")?;
    script.replace_range(
        start..end,
        r#"    requested = None if a.version is None else str(a.version)
    work = a.work_dir.resolve() if a.work_dir else None
    try: _dump('cli', (a.dump.resolve(), requested, work), lambda s: print(s, flush=True))
    except Error as e: sys.exit(f'[RED] {e}')


"#,
    );
    fs::write(path, script)?;
    Ok(())
}

// Adapt only the single-program branch. The profile provider owns the
// live multi-program lookup above it, including user-supplied profiles.
pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let hook = "        versions = {f'v{v}': src for v, src in vers.items()}";
    ensure!(
        driver.matches(hook).count() == 1,
        "Unexpected dump version hook"
    );
    let start = driver.find(hook).unwrap();
    let end = start
        + driver[start..]
            .find("    except pack_dump.Error as e:")
            .context("Missing dump version boundary")?;
    driver.replace_range(
        start..end,
        "        pid, base, updates = pack_dump.select_versions(app, base, vers, package)\n",
    );
    Ok(())
}
