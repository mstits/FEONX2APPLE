//! Keep Python-specific repr, command execution and virtual RomFS I/O at the
//! boundary. Batch all the inputs for a stage into one Rust call over stdin.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = "def fingerprint(*items, env=None):";
    let end = "reused = tool_inputs.reused_key";
    ensure!(
        driver.matches(start).count() == 1 && driver.matches(end).count() == 1,
        "Unexpected fingerprint boundaries"
    );
    let from = driver.find(start).context("Missing fingerprint helper")?;
    let to = from
        + driver[from..]
            .find(end)
            .context("Missing fingerprint boundary")?;
    driver.replace_range(
        from..to,
        r#"_ROMFS_OPEN = rfs.open


def _fingerprint_file(path):
    # Native files are opened and streamed by the packer. Keep custom
    # providers and virtual paths on the same descriptor as the RomFS scan.
    try:
        if rfs.open is _ROMFS_OPEN and ('.img' not in str(path).lower() or not rfs._resolve(path)):
            return str(path)
        inner = hashlib.sha256()
        with rfs.open(path, 'rb') as stream:
            while chunk := stream.read(1 << 20): inner.update(chunk)
        return path.name, inner.hexdigest()
    except OSError:
        return path.name, None


def fingerprint(*items, env=None):
    request = []
    for item in items:
        if not (isinstance(item, tuple) and len(item) == 2 and item[0] in ('files', 'tree', 'stat', 'cmd', 'tool')):
            request.append(('repr', repr(item)))
            continue
        kind, value = item
        if kind == 'files':
            value = [_fingerprint_file(p) for p in map(rfs.Path, value)]
        elif kind in ('tree', 'stat'):
            value = ([(rel, st.st_size, str(st.st_mtime_ns)) for rel, st in tool_inputs.files_under(value)]
                     if rfs._resolve(value) else str(value))
        else:
            try:
                proc = subprocess.run(value, env=env, capture_output=True, text=True, timeout=120)
                value = proc.stdout + proc.stderr
            except (OSError, subprocess.TimeoutExpired):
                value = None
        request.append((kind, value))
    try:
        with subprocess.Popen([_FEO_PACK, 'fingerprints'], stdin=subprocess.PIPE,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE) as pack:
            out, err = pack.communicate(json.dumps(request, separators=(',', ':')).encode())
    except OSError as e:
        raise BuildError(str(e)) from e
    if pack.returncode:
        raise BuildError(err.decode('utf-8', 'replace').strip().removeprefix('Error: ') or 'Fingerprint failed')
    if not re.fullmatch(b'[0-9a-f]{64}', out.strip()): raise BuildError('Invalid build fingerprint')
    return out.strip().decode('ascii')


"#,
    );
    Ok(())
}
