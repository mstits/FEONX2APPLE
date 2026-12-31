//! Keep the existing capture callbacks, but never start a subprocess to
//! enumerate the map and capture files while the host is running.
use anyhow::{Context, Result, ensure};

const CAPTURE: &str = r#"from functools import cache as _capture_cache

@_capture_cache
def _capture_reader():
    import ctypes as c
    lib = c.CDLL(str(_FEO_PACK.with_name('libfeo_module.dylib')))
    lib.feo_capture_plan.argtypes, lib.feo_capture_plan.restype = (c.c_char_p, c.c_char_p), c.c_void_p
    lib.feo_capture_free.argtypes, lib.feo_capture_free.restype = (c.c_void_p,), None
    def read(mode, path):
        path = os.fsencode(path)
        if b'\0' in path: raise ValueError('embedded null byte')
        raw = lib.feo_capture_plan(mode.encode(), path)
        if not raw: raise BuildError('Rust capture reader failed')
        try: success, value = json.loads(c.string_at(raw))
        finally: lib.feo_capture_free(raw)
        if not success: raise BuildError(value)
        return value
    return read


def _capture_read(mode, path): return _capture_reader()(mode, path)


def _capture_requirements(g, table, mode):
    try: return set(_capture_read(mode, g.table(table))) or None
    except OSError: return None


def glslc_wanted(g): return _capture_requirements(g, 'shader_map.tsv', 'map')


def glslc_done(d): return set(_capture_read('glslc', d))


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, body) in [
        ("def glslc_wanted(g):", "def apple_silicon():", CAPTURE),
        (
            "        got = capture_done(cap, api); n = len(got & want if want else got); PROG.set(done=n)",
            "    rc = boot_mac(host, patched, henv, rd, log, CAPTURE_SECS",
            r#"        n = len(capture_done(cap, api) & want) if want else _capture_read(api + '-count', cap)
        PROG.set(done=n)
        if want: return n == len(want)
        if n != last['n']: last['n'], last['t'] = n, time.time()
        return bool(n and time.time() - last['t'] > 20 and (api != 'gl' or not any(cap.glob('*.tmp'))))
"#,
        ),
        (
            "def gl_capture_keys(d):",
            "def record_gl_capture(",
            "def gl_capture_keys(d): return _capture_read('stages', d)\n\n\n",
        ),
        (
            "def glslc_log_saw_gl_shaders(log):",
            "def _finish_glslc_gl_capture(",
            "def glslc_log_saw_gl_shaders(log): return _capture_read('hybrid', log)\n\n\n",
        ),
        (
            "            text = log.read_text(errors='replace')\n            observed = set(re.findall(",
            "                if gl_cap is not None:",
            "            observed = set(_capture_read('observed', log))\n            if observed:\n",
        ),
        (
            "# Run-time shader captures, by graphics API:",
            "def uses_jit(",
            r#"CAPTURES = {'vk': dict(name='Vulkan', env='DM_VK_CAPTURE', table='vk_capture.tsv', what='SPIR-V shaders it generates'),
            'gl': dict(name='GL', env='DM_GL_CAPTURE', table='gl_capture.tsv', what='GLSL shaders it puts together')}


def capture_wanted(g, api): return _capture_requirements(g, CAPTURES[api]['table'], 'wanted')


def capture_done(d, api): return set(_capture_read(api, d))


def gl_table_only_main(tsv): return _capture_read('main', tsv)


"#,
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected capture hook {start}"
        );
        let at = driver.find(start).context("Missing capture hook")?;
        let to = at + driver[at..].find(end).context("Missing capture boundary")?;
        driver.replace_range(at..to, body);
    }
    Ok(())
}
