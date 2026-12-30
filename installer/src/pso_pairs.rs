//! Merge the pair stamp, ordered compute inputs, recorded shader set and
//! optional prewarm rows in one pass over the Mac pipeline compiler's inputs.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, body) in [
        (
            "def read_pairs(text):",
            "def compute_parts(",
            r#"def _feo_pair_rows(text):
    return [tuple(row.split('\t', 1)) for row in text.split('\n') if row]


def _feo_pso_inputs(pairs, maps, manifests, *, compute=True, prewarm=True, defer_pairs=False, digest_only=False):
    def paths(files): return [str(p) for p in files or () if p]
    request = dict(op='inputs', pairs=paths(pairs), maps=paths(maps) if compute else [],
                   manifests=paths(manifests) if compute or prewarm else [], compute=compute, prewarm=prewarm, digest_only=digest_only)
    size, digest, lengths, rows, keys, count, warm = _feo_pso('pso-pairs', request)
    if not (0 <= count <= len(keys) and sum(lengths) == size and len(digest) == 64):
        raise ValueError('Invalid pipeline input summary')
    # A cover section ends at the file boundary. Cache reuse must distinguish
    # different splits even when the host's concatenated stamp is unchanged.
    return (size, digest, tuple(lengths)), rows if defer_pairs else _feo_pair_rows(rows), keys, set(keys[:count]), warm


def read_pairs(text):
    return [tuple(p) for p in _feo_pso('pso-pairs', dict(op='pairs', text=text.decode('utf-8')))]


def read_pairs_files(paths):
    return _feo_pso_inputs(paths, (), (), compute=False, prewarm=False)[1]


def read_manifest_text(path):
    return _feo_pso('pso-pairs', dict(op='manifest', path=str(path)))


def read_manifest_computes(manifests):
    return _feo_pso_inputs((), (), manifests, prewarm=False)[3]


"#,
        ),
        (
            "def read_computes(maps, manifests):",
            "def stamp(",
            r#"def read_computes(maps, manifests):
    return _feo_pso_inputs((), maps, manifests, prewarm=False)[2]


def _pair_identity(text):
    return text if isinstance(text, tuple) else (len(text), hashlib.sha256(text).hexdigest(), (len(text),))


"#,
        ),
        (
            "def prewarm_rows(manifests):",
            "def prewarm_tables(",
            r#"def prewarm_rows(manifests):
    return _feo_pso_inputs((), (), manifests, compute=False)[4]


"#,
        ),
    ] {
        let begin = driver
            .find(start)
            .with_context(|| format!("Missing PSO reader {start}"))?;
        let stop = begin
            + driver[begin..]
                .find(end)
                .with_context(|| format!("Missing PSO boundary {end}"))?;
        driver.replace_range(begin..stop, body);
    }
    for (old, new) in [
        (
            r#"    return f'chain\t{chain}\ndepth\t{"near=0" if zero else "near=-w"}\npairs\t{len(text)}\t{hashlib.sha256(text).hexdigest()[:16]}\n'"#,
            r#"    size, digest, _ = _pair_identity(text)
    return f'chain\t{chain}\ndepth\t{"near=0" if zero else "near=-w"}\npairs\t{size}\t{digest[:16]}\n'"#,
        ),
        (
            "def run_key(a, archs, text, osmin):",
            "def run_key(a, archs, text, osmin, *, compute_inputs=None):",
        ),
        (
            "    inputs = {'format': 2, 'image':",
            r#"    if compute_inputs is None and not a.no_compute:
        compute_inputs = _feo_pso_inputs((), a.shader_map, a.manifest, prewarm=False)[2:4]
    inputs = {'format': 2, 'image':"#,
        ),
        (
            "'pairs': hashlib.sha256(text).hexdigest(),",
            "'pairs': _pair_identity(text)[1:],",
        ),
        (
            "'computes': None if a.no_compute else read_computes(a.shader_map, a.manifest),",
            "'computes': None if a.no_compute else compute_inputs[0],",
        ),
        (
            "'manifest_computes': None if a.no_compute else sorted(read_manifest_computes(a.manifest)),",
            "'manifest_computes': None if a.no_compute else sorted(compute_inputs[1]),",
        ),
        (
            "    text = pair_text(a.pairs)\n    if not text: sys.exit(",
            r#"    # An existing image and run record can be reused without constructing
    # or transferring a potentially large set of graphics pairs.
    digest_only = (not a.script_only and (work / 'run.key').is_file()
                   and not os.path.isdir(shader_lib.folder_of(a.msl)) and os.path.isfile(shader_lib.image_of(a.msl)))
    text, pair_rows, shaders, manifest_computes, warm = _feo_pso_inputs(
        a.pairs, a.shader_map, a.manifest, compute=not a.no_compute,
        prewarm=bool(a.prewarm_host) and not a.script_only, defer_pairs=True, digest_only=digest_only)
    if not text[0]: sys.exit("#,
        ),
        (
            "else run_key(a, archs, text, osmin)",
            "else run_key(a, archs, text, osmin, compute_inputs=(shaders, manifest_computes))",
        ),
        (
            "    pairs = read_pairs_files(a.pairs)",
            r#"    if digest_only:
        actual, pair_rows, *_ = _feo_pso_inputs(a.pairs, (), (), compute=False, prewarm=False, defer_pairs=True)
        if actual != text: sys.exit('[RED] pso_offline: pair lists changed while checking reuse')
    pairs = _feo_pair_rows(pair_rows)
    del pair_rows"#,
        ),
        (
            "    shaders = [] if a.no_compute else read_computes(a.shader_map, a.manifest)\n    manifest_computes = set() if a.no_compute else read_manifest_computes(a.manifest)\n",
            "",
        ),
        (
            "def update_prewarm(a, lib_dir, out, work, archs, zero, scratch=None):",
            "def update_prewarm(a, lib_dir, out, work, archs, zero, scratch=None, *, rows=None):",
        ),
        (
            "    rows = prewarm_rows(a.manifest) if a.prewarm_host else ''",
            "    if rows is None: rows = prewarm_rows(a.manifest) if a.prewarm_host else ''",
        ),
        (
            "update_prewarm(a, lib_dir, out, work, archs, zero, scratch=scratch)",
            "update_prewarm(a, lib_dir, out, work, archs, zero, scratch=scratch, rows=warm)",
        ),
        (
            "update_prewarm(a, lib_dir, out, work, gpus, zero, scratch=scratch)",
            "update_prewarm(a, lib_dir, out, work, gpus, zero, scratch=scratch, rows=warm)",
        ),
    ] {
        ensure!(
            driver.matches(old).count() == 1,
            "Unexpected PSO input marker {old}"
        );
        *driver = driver.replacen(old, new, 1);
    }
    Ok(())
}
