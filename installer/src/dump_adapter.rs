//! Share Rust folder discovery, version staging and image generation between
//! the folder CLI and the Mac build driver.
//! Only the verified private copy of pack_dump.py is rewritten.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

pub fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("scripts/pack_dump.py");
    let mut script = pinned(
        &path,
        "6dc0ead4d0553e06a1e49f8caff8630a3fc44c3acee0f5524bab72cd6997e5eb",
    )?;
    for (from, until, replacement) in [
        (
            "import argparse, filecmp,",
            "from pathlib import Path",
            "import argparse, filecmp, json, shutil, subprocess, sys\n",
        ),
        (
            "import nacp as _nacp,",
            "\n\nICON_LANGS",
            "import nacp as _nacp, npdm as _npdm",
        ),
        ("def pack(src, img, say=print):", "def has_code(", ""),
        (
            "def identities(dump, app, vers):",
            "def pick_icon(",
            r#"def _feo(mode, *args):
    cmd = [Path(__file__).resolve().parents[1] / 'dm/mac/feo-pack', mode, *args]
    try:
        result = subprocess.run(cmd, capture_output=True, encoding='utf-8', errors='replace')
    except OSError as e: raise Error(str(e)) from e
    if result.returncode: raise Error(result.stderr.strip().removeprefix('Error: ') or f'{mode} failed')
    return result.stdout.strip()


def inventory(dump):
    try: index = json.loads(_feo('dump-scan', dump))
    except ValueError as e: raise Error('Invalid folder inventory') from e
    base = Path(index['base']) if index['base'] is not None else None
    vers = {v: Path(p) for v, p in index['updates']}
    dlc = {tid: Path(p) for tid, p in index['dlc']}
    progs = {i: Path(p) for i, p, _ in index['programs']}
    ids = {i: pid for i, _, pid in index['programs']}
    return index['app'], vers, dlc, base, index['aoc_base'], progs, ids


def scan(dump):
    return inventory(dump)[:3]


"#,
        ),
        (
            "def _remove_entry(path):",
            "def pack_version(",
            r#"def _clear_legacy(out):
    # Only nx_extract's html/html<n>/ trees are recognizable. Old layered
    # directories have no ownership marker, so leave nonempty ones intact.
    html, key, layered = out / 'html', out / 'html.key', out / 'romfs.layered'
    if not key.is_symlink() and key.is_dir(): raise Error(f'Invalid HTML key at {key}')
    if html.is_symlink(): html.unlink()
    elif html.is_dir():
        marked = not key.is_symlink() and key.is_file()
        if any(not marked or p.is_symlink() or not p.is_dir() or
               not p.name.startswith('html') or not p.name[4:].isdecimal() for p in html.iterdir()):
            raise Error(f'Unrecognized HTML output at {html}')
        shutil.rmtree(html)
    key.unlink(missing_ok=True)
    if layered.is_symlink(): layered.unlink()
    elif layered.is_dir() and not any(layered.iterdir()): layered.rmdir()


def layered_size(under, own):
    size = _feo('dump-size', own) if under is None else _feo('dump-size', own, under)
    if not size.isdecimal(): raise Error('Invalid folder image size')
    return int(size)


def _image(own, img, say, under=None):
    if under is None: say(f'packing {own} → {img}')
    roots = () if under is None else (under,)
    try: result = json.loads(_feo('dump-image', own, img, *roots))
    except ValueError as e: raise Error('Invalid folder image result') from e
    if (not isinstance(result, dict) or type(result.get('entries')) is not int or
            result['entries'] < 0 or type(result.get('reused')) is not bool):
        raise Error('Invalid folder image result')
    if under is not None:
        line = f'packing {own} over {under} → {img}'
        say(line + (' (reused)' if result['reused'] else ''))
        if result['reused']: return
    say(f"  {result['entries']:,} entries, {img.stat().st_size / 2**30:.2f} GB")


def pack(src, img, say=print):
    _image(src, img, say)


def pack_layered(under, own, img, say=print):
    _image(own, img, say, under)


def _pack_images(folder, wanted, say):
    for index, roms in wanted.items(): pack(roms, folder / f'{index}.img', say)
    _feo('dump-prune', folder, *map(str, wanted))


"#,
        ),
        (
            "    if not (src / 'exefs/main').is_file()",
            "    if under is not None: pack_layered(",
            r#"    siblings = siblings or {}
    if any(type(i) is not int or not 0 <= i <= 0xFFF for i in siblings):
        raise Error('Invalid sibling program index')
    other_roots = ([under] if under is not None else []) + list(siblings.values())
    if _feo('dump-stage', src, out, str(app), *other_roots) not in ('kept', 'packed'):
        raise Error('Invalid folder staging result')
"#,
        ),
        (
            "    progs = out / 'romfs_programs'",
            "def pack_dlc(",
            r#"    _pack_images(out / 'romfs_programs', dict(sorted(siblings.items())), say)
    _clear_legacy(out)


"#,
        ),
        (
            "    want = {f'{tid - base}.img':",
            "def main():",
            r#"    if (aoc.name != 'aoc' or type(base) is not int or
            any(type(tid) is not int or not 1 <= tid - base <= 2000 for tid in dlc)):
        raise Error('Invalid DLC output or index')
    _pack_images(aoc, {tid - base: roms for tid, roms in dlc.items()}, say)


"#,
        ),
        // The standalone CLI already has all of these fields from dump-scan.
        (
            "        app, vers, dlc = scan(dump)",
            "        ver = a.version",
            "        app, vers, dlc, base, aoc_base, _, _ = inventory(dump)\n",
        ),
        (
            "        base = base_of(dump)",
            "        if not ver and not base:",
            "",
        ),
        (
            "        _, aoc_base = identities(",
            "        pid = version_program_id(",
            "",
        ),
    ] {
        let start = script
            .find(from)
            .with_context(|| format!("Missing {from}"))?;
        let end = start
            + script[start..]
                .find(until)
                .with_context(|| format!("Missing {until}"))?;
        script.replace_range(start..end, replacement);
    }
    fs::write(path, script)?;
    Ok(())
}
