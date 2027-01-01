// SPDX-License-Identifier: MIT
//! The Rust controller owns archive consistency and publication. Keep the
//! driver's public callbacks so it can use the existing library views,
//! platform tools, scratch leases and prewarm sessions.
use anyhow::{Context, Result, ensure};

const BUILD: &str = r#"def build(a, lib_dir, out, work, scratch):
    def paths(files): return [str(f) for f in files or () if f]
    zero = a.depth == 'zero'
    limits = dict(bytes=PART_BYTES, objects=PART_OBJECT_BYTES, maximum=ARCHIVE_MAX_BYTES, pipelines=PART_PIPELINES)
    rules = dict(limits=limits, most=a.part_pipelines, trim=trim_state(a.platform))
    request = dict(lib=str(lib_dir), name=shader_lib.name_of(lib_dir), out=str(out), work=str(work),
                   folder=str(shader_lib.folder_of(a.msl)), image=str(shader_lib.image_of(a.msl)),
                   gpu=a.gpu, script_only=a.script_only, zero=zero, platform=a.platform,
                   pairs=paths(a.pairs), maps=paths(a.shader_map), manifests=paths(a.manifest),
                   compute=not a.no_compute, prewarm=bool(a.prewarm_host) and not a.script_only,
                   batch=a.batch_size, compute_size=COMPUTE_BATCH, rules=rules,
                   index=_FEO_INDEX, tag=SPARSE_FALLBACK_TAG)
    quick = osmin = shaders = recorded = bases = computes = cmap = tv = digests = tags = chunks = lease = None
    declared = {}
    def release():
        nonlocal lease
        if lease is not None: shutil.rmtree(lease, ignore_errors=True)
        lease = None
    def execute(op, *args):
        nonlocal quick, osmin, shaders, recorded, bases, computes, cmap, tv, digests, tags, chunks, lease
        if op == 'probe':
            archs, (size, digest, lengths), shaders, count = args
            recorded = set(shaders[:count])
            osmin = a.os_min or (None if a.script_only and a.platform == 'ios' else os_min_default(a.platform))
            if not a.script_only:
                quick = run_key(a, archs, (size, digest, tuple(lengths)), osmin, compute_inputs=(shaders, recorded))
            return osmin, run_reused(work, quick, out, archs, a.part_pipelines, rules['trim']) if quick else None
        if op == 'plan':
            chain, rows = args
            pairs = _feo_pair_rows(rows)
            bases, rest, left = plan(lib_dir, chain, pairs, zero)
            computes, cleft = plan_compute(lib_dir, chain, shaders, pool_mark_off_shaders=recorded)
            cmap = host_constants(a.platform, osmin)
            return dict(pairs=len(pairs), rest=rest, left=list(left.items()), cleft=list(cleft.items()),
                        script=dict(root=str(Path(lib_dir).resolve()), **_feo_script_fields(bases, computes, cmap, None)))
        if op == 'digests':
            tv = tool_version(a.platform)
            digests = _library_digests(lib_dir, bases, computes)
            tags = {name: d[:16].hex() for name, d in digests.items()}
            return tv, library_digest(lib_dir, bases, computes, digests=digests)
        if op == 'groups':
            arch, part = args
            sparse = set()
            fb, fc, partials, chunks = compile_batches(lib_dir, bases, work, Path(part), arch, a.platform,
                osmin, tv, a.batch_size, computes, a.jobs, part_pipelines=a.part_pipelines, scratch=scratch,
                sparse_fallbacks=sparse, base_jobs=a.base_jobs, digests=digests)
            return list(map(str, partials)), [fb, fc], list(sparse), len(chunks)
        if op == 'batch':
            arch, directory = args
            piece, _ = compile_batch(lib_dir, bases, Path(directory), arch, a.platform, osmin, tv,
                                     computes, scratch=scratch, digests=digests)
            return str(piece)
        if op == 'single':
            arch, = args
            if scratch is not None: lease = scratch.sub(f'single-{arch}', space_needed(len(bases) + len(computes)))
            folder = lease or work
            part = folder / f'{arch}.mtl4a.partial'
            sparse = set()
            failed = compile_isolating(lib_dir, bases, computes, folder/'bases.mtl4-json', part, folder,
                                       arch, a.platform, osmin, sparse_fallbacks=sparse)
            return str(part), failed, list(sparse)
        if op == 'release': return release()
        if op == 'index':
            path, chunk, retained, sparse = args
            if chunk is not None: cb, cc = chunks[chunk]
            elif retained is None: cb, cc = bases, computes
            else: cb, cc = [bases[i] for i in retained[0]], [computes[i] for i in retained[1]]
            fallback = {(kind, tuple(row)) for kind, row in sparse}
            _feo_archive_index(Path(path), lib_dir, cb, cc, cmap, tags, declared, sparse_off_false=fallback or None)
            return
        if op == 'warm':
            archs, rows = args
            return update_prewarm(a, lib_dir, out, work, archs, zero, scratch=scratch, rows=rows)
        if op == 'save':
            save_run(work, quick, out, args[0])
            return
        raise ValueError('Unexpected Metal target callback')
    try: _feo_compiler(request, execute, ('pso-targets',))
    finally: release()
    return 0


"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = "def build(a, lib_dir, out, work, scratch):";
    let end = "if __name__ == '__main__':";
    ensure!(
        script.matches(start).count() == 1 && script.matches(end).count() == 1,
        "Unexpected Metal target driver"
    );
    let a = script.find(start).context("Missing Metal target driver")?;
    let b = a + script[a..]
        .find(end)
        .context("Missing Metal target boundary")?;
    script.replace_range(a..b, BUILD);
    Ok(())
}
