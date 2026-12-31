//! Replace the pinned job constructor after the SPH and feedback hooks.
//! Keep the byte record separate from the small JSON options dictionary.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt_abi(abi: &mut String) -> Result<()> {
    let anchor = "    return transform\n";
    ensure!(
        abi.matches(anchor).count() == 1,
        "Missing or ambiguous shader bridge"
    );
    let offset = abi.find(anchor).context("Missing shader bridge")?;
    abi.insert_str(offset,r#"    lib.feo_shader_job.argtypes = buf + buf
    lib.feo_shader_job.restype = ctypes.c_void_p

    def job(record, *options):
        request = json.dumps(options, ensure_ascii=False, allow_nan=False, separators=(',', ':')).encode()
        raw = lib.feo_shader_job(record, len(record), request, len(request))
        if not raw: raise RuntimeError('Rust shader job failed')
        try:
            result = json.loads(ctypes.string_at(raw))
        finally:
            lib.feo_shader_free(raw)
        if isinstance(result, str):
            if result.startswith('[RED] '): raise SystemExit(result)
            raise ValueError(result)
        value, constants, warning = result
        if warning: print(warning, flush=True)
        # The Metal stage writer looks up component pairs by tuple equality.
        if (mesh := value.get('mesh_stage')) and mesh.get('kind') == 'ms':
            for field in ('vertex', 'primitive'):
                mesh[field] = list(map(tuple, mesh[field]))
        return value, bytes.fromhex(constants)

    transform.job = job

"#);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def unity_acescc_lut(code):")
        .context("Missing shader LUT hook")?;
    let end = script
        .find("def tf_layout(key, ctl):")
        .context("Missing feedback layout hook")?;
    ensure!(
        start < end
            && script[start..end]
                .matches("def job_for(key, name, rec, w):")
                .count()
                == 1,
        "Missing or ambiguous shader job constructor"
    );
    script.replace_range(
        start..end,
        r#"def job_for(key, name, rec, w):
    return _feo_shader.job(bytes(rec), key, name, os.fsdecode(w),
        os.environ.get('XLATE_DEBUG', '1'), os.environ.get('XLATE_REDUCED', '1'),
        FACTS.get(key), dmsh_meshstage.abi.MESH_PAYLOAD_MAX)


"#,
    );
    Ok(())
}
