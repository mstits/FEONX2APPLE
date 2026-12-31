//! Load the guest image directly into the rewriter's mutable bytearray.
//! The module is only returned after the loader verified the entire input.
use anyhow::{Context, Result, ensure};

const LOADER: &str = r#"def _feo_load_module(path):
    import hashlib, json
    try:
        with subprocess.Popen([_FEO_PACK, 'module-load', path], stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
            def failed():
                error = proc.stderr.read().decode('utf-8', 'replace').strip().removeprefix('Error: ')
                raise nso.Error(error or f'{path}: incomplete module from Rust loader')
            line = proc.stdout.readline()
            if not line: failed()
            bss, build_id, rows = json.loads(line)
            segments = tuple((at, size) for at, size, _ in rows)
            image = bytearray(sum(segments[-1]))
            for name, (at, size, external) in zip(nso.NAMES, rows, strict=True):
                dst = memoryview(image)[at:at + size]
                if external is None:
                    if proc.stdout.readinto(dst) != size: failed()
                    continue
                stored, digest = external
                raw = proc.stdout.read(stored)
                if len(raw) != stored: failed()
                what = f'{path}: {name} segment'
                dst[:] = nso.zstd_segment(raw, size, what)
                if digest is not None and hashlib.sha256(dst).digest() != bytes(digest):
                    raise nso.Error(f'{what} does not match its SHA-256 in the header: the file is damaged')
            if proc.wait(): failed()
        return nso.Module(image, segments, bss, bytes(build_id))
    except (OSError, ValueError) as e:
        sys.exit(f'[RED] {e}')


MOD = _feo_load_module(src)"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    const CALL: &str = "MOD = nso.cli_read(src)";
    ensure!(
        script.matches(CALL).count() == 1,
        "Unexpected module load entry"
    );
    let start = script
        .find("# An NSO, or an NRO (")
        .context("Missing module input boundary")?;
    let end = start + script[start..].find(CALL).context("Missing module input")? + CALL.len();
    script.replace_range(start..end, LOADER);
    Ok(())
}
