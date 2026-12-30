//! Route the offline Metal archive pass through the same Rust trimmer as
//! the Mac host. The compiler still needs whole files as inputs to metal-pack.
use anyhow::{Context, Result, ensure};

fn change(script: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    ensure!(
        script.matches(start).count() == 1,
        "Missing or duplicate archive marker {start}"
    );
    let begin = script.find(start).unwrap();
    let at = begin + start.len();
    let stop = at
        + script[at..]
            .find(end)
            .with_context(|| format!("Missing archive boundary {end}"))?;
    script.replace_range(begin..stop, body);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let hash = crate::hash(include_bytes!("../../native/archive.rs"));
    change(script, "import native_c   # nvn_arch_trim.c", "\n", "")?;
    change(
        script,
        "ARCH_TRIM = Path(__file__)",
        "\n",
        &format!("_FEO_TRIM = 'trim-{}'", &hash[..12]),
    )?;
    change(
        script,
        "def write_changed(",
        "def run_key(",
        r#"def write_changed(path, text):
    _archive('write', path=str(path), text=text)


"#,
    )?;
    change(
        script,
        "def outputs(",
        "def _library_digests(",
        r#"def outputs(out, work, archs):
    return _archive('run', out=str(out), work=str(work), archs=list(archs), save=False)


def run_reused(work, key, out, archs, most=0, trim=''):
    if not key: return None
    return _archive('run', most, trim, out=str(out), work=str(work), archs=list(archs), key=key, save=False)


"#,
    )?;
    change(
        script,
        "def pre_metallib_bytes(",
        "def files_note(",
        r#"def _archive(op, most=0, trim='', **args):
    limits = dict(bytes=PART_BYTES, objects=PART_OBJECT_BYTES, maximum=ARCHIVE_MAX_BYTES, pipelines=PART_PIPELINES)
    return _feo_pso('pso-archive', dict(limits=limits, most=most, trim=trim, task=dict(op=op, **args)))


def pre_metallib_bytes(path):
    row, = _archive('inspect', paths=[str(path)])
    if row is None: raise OSError(f'Cannot inspect {path}')
    return row[0]


def macho_offsets_ok(*paths):
    rows = _archive('inspect', paths=list(map(str, paths)))
    return len(rows) == len(paths) and all(row is not None and row[1] for row in rows)


def trim_state(platform):
    return _FEO_TRIM if platform == 'macos' and os.environ.get('DM_PSO_ARCH_TRIM') != '0' else ''


def _trim_archives(pairs, platform):
    if not pairs or not trim_state(platform): return [False] * len(pairs)
    errors = _archive('trim', pairs=[(str(src), str(dst)) for src, dst in pairs])
    for (src, _), why in zip(pairs, errors, strict=True):
        if why: _say(f'pso_offline: {src.name} keeps its shader bitcode ({why})')
    return [why is None for why in errors]


def trim_archive(src, dst, platform):
    return _trim_archives([(src, dst)], platform)[0]


def parts_of(pieces, counts, most=0):
    rows = [(str(p), n) for p, n in zip(pieces, counts)]
    lengths = _archive('group', most, pieces=rows)
    chunks, offset = [], 0
    for length in lengths:
        chunks.append(pieces[offset:offset + length])
        offset += length
    if offset != len(rows): raise ValueError('Incomplete archive groups')
    return chunks


def parts_record(work, arch): return work / f'parts.{arch}'


def parts_text(n, most=0, trim=''):
    return _archive('record', most, trim, count=int(n))


def _store_parts(work, arch, count, most, trim, key=None):
    _archive('record', most, trim, count=count, commit=(str(work), arch, key))


def published_parts(out, work, arch, most=0, legacy_pipelines=None, trim=''):
    return list(map(Path, _archive('published', most, trim, out=str(out), work=str(work), arch=arch, legacy=legacy_pipelines)))


"#,
    )?;
    change(
        script,
        "def save_run(",
        "def main(",
        r#"def save_run(work, quick, out, archs):
    if quick:
        with contextlib.suppress(OSError, ValueError):
            _archive('run', out=str(out), work=str(work), archs=list(archs), key=quick, save=True)


"#,
    )?;
    // Validate all newly merged parts together before any are published.
    change(
        script,
        "                if not macho_offsets_ok(out_path):",
        "                if staged is not None:",
        "",
    )?;
    change(
        script,
        "    except BaseException:\n        for p in outs:",
        " p.unlink",
        r#"        if not macho_offsets_ok(*outs):
            path = next((p for p in outs if not macho_offsets_ok(p)), outs[0])
            sz = path.stat().st_size
            sys.exit(f'[RED] pso_offline: metal-pack output for {arch} exceeded 32-bit archive offset limits ({sz / 2**30:.2f} GiB)')
    except BaseException:
        for p in outs:"#,
    )?;
    // Keep whole compiler groups in their cache. Only trim the files about
    // to be published, once per target architecture, including prewarm.
    change(
        script,
        "        used_stems, arch_files, arch_failed, arch_publish, arch_ok =",
        "\n",
        r#"        pending_trims = []
        used_stems, arch_files, arch_failed, arch_publish, arch_ok = set(), [], [], {}, True"#,
    )?;
    change(
        script,
        "            arch_publish[f'{name}.mtl4a'] = cut if trim_archive(",
        "            if ckeys.is_file():",
        r#"            pending_trims.append((name, stem, cache, cut))
"#,
    )?;
    change(
        script,
        "        if arch_ok:\n            publish.update(arch_publish)",
        "; files[arch]",
        r#"        if arch_ok:
            results = _trim_archives([(cache, cut) for _, _, cache, cut in pending_trims], platform)
            for (name, stem, cache, cut), trimmed in zip(pending_trims, results, strict=True):
                chosen = cut if trimmed else cache
                arch_publish[f'{name}.mtl4a'] = chosen
                for old in arch_dir.glob(f'{stem}.trim*'):
                    if old != chosen: old.unlink()
            publish.update(arch_publish)"#,
    )?;
    change(
        script,
        "            for src, target, (cb, cc) in zip(partials, published[arch], chunk_items):",
        "                publish(src, target)",
        r#"            _trim_archives([(src, src) for src in partials], a.platform)
            for src, target, (cb, cc) in zip(partials, published[arch], chunk_items):
"#,
    )?;
    change(
        script,
        "                    parts_record(work, arch).write_text(parts_text(len(files)",
        "\n",
        "                    _store_parts(work, arch, len(files), a.part_pipelines, trim)",
    )?;
    change(
        script,
        "            parts_record(work, arch).write_text(parts_text(total,",
        "\n",
        "            _store_parts(work, arch, total, a.part_pipelines, trim, key)",
    )?;
    Ok(())
}
