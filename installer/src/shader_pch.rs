//! Generate the constant Metal class instantiations at install time. Keep
//! the pinned shader fixture, process lifetime and fork-aware locks in the
//! worker. No Rust calls run just because another tool imports this module.
use anyhow::{Context, Result, ensure};
use std::fmt::Write;

fn definitions() -> Result<String> {
    let sampled = [
        "texture2d",
        "texture2d_array",
        "texture3d",
        "texturecube",
        "texturecube_array",
        "depth2d",
        "depth2d_array",
        "depthcube",
        "depthcube_array",
    ];
    let written = &sampled[..3];
    let mut classes = Vec::new();
    for name in sampled {
        for scope in ["threadgroup", "device"] {
            classes.push(format!(
                "metal::{name}<float, metal::access::sample, metal::memory_coherence_{scope}>"
            ));
        }
    }
    for name in written {
        classes.push(format!(
            "metal::{name}<float, metal::access::write, metal::memory_coherence_threadgroup>"
        ));
    }
    let mut header = String::from("#include <metal_stdlib>\n#include <simd/simd.h>\n");
    for class in &classes {
        writeln!(header, "static_assert(sizeof({class}) > 0);")?;
    }
    Ok(format!(
        "from functools import lru_cache\n\nSAMPLED = tuple({})\nWRITTEN = tuple({})\nCLASSES = {}\nHEADER = {}\n",
        serde_json::to_string(&sampled)?,
        serde_json::to_string(written)?,
        serde_json::to_string(&classes)?,
        serde_json::to_string(&header)?,
    ))
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let generated = definitions()?;
    for (start, end, replacement) in [
        ("from typing import cast\n", "PROBE = ", generated.as_str()),
        (
            "def spawn_run(",
            "def spawn_run(",
            r#"@lru_cache(maxsize=128)
def _streams(input, capture, stdin, stdout, stderr, pass_fds, close_fds):
    return _feo_shader('pch', 'streams', input=input, capture=capture, stdin=stdin, stdout=stdout,
                       stderr=stderr, pass_fds=pass_fds, close_fds=close_fds, pipe=subprocess.PIPE)


"#,
        ),
        (
            "    if input is not None:\n",
            "    with _spawn_lock:\n",
            r#"    kwargs.update(_streams(input is not None, bool(capture_output), kwargs.get('stdin') is not None,
                           kwargs.get('stdout') is not None, kwargs.get('stderr') is not None,
                           bool(kwargs.get('pass_fds')), 'close_fds' in kwargs))
"#,
        ),
        (
            "def make(metal):",
            "def header(metal):",
            r#"def make(metal):
    d = tempfile.mkdtemp(prefix='pch_', dir=os.environ.get('WORK'))
    atexit.register(shutil.rmtree, d, ignore_errors=True)
    plan = _feo_shader('pch', 'probe', directory=d,
                       metal=[s if isinstance(s, str) else i for i, s in enumerate(metal)])
    for path, data in zip(plan['files'], (HEADER, PROBE)):
        with open(path, 'w') as f: f.write(data)
    air = []
    for args, output in plan['steps']:
        r = spawn_run([metal[a] if isinstance(a, int) else a for a in args], capture_output=True, text=True)
        if r.returncode:
            return None, _feo_shader('pch', 'reject', header=output is None, stderr=r.stderr)
        if output is not None:
            with open(output, 'rb') as f: air.append(f.read().hex())
    return tuple(_feo_shader('pch', 'verify', pch=plan['pch'], air=air))


"#,
        ),
        (
            "            if why: print(",
            "            _headers[tuple(metal)] = pch",
            r#"            if why:
                print(_feo_shader('pch', 'notice', command=' '.join(metal), reason=why), flush=True)
"#,
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected Metal header hook {start}"
        );
        let begin = script.find(start).context("Missing Metal header hook")?;
        let len = script[begin..]
            .find(end)
            .context("Missing Metal header boundary")?;
        script.replace_range(begin..begin + len, replacement);
    }
    let begin = script
        .find("def _run(metal, msl, air, **kw):")
        .context("Missing Metal compiler")?;
    script.replace_range(
        begin..,
        r#"@lru_cache(maxsize=2)
def _plan(header):
    return _feo_shader('pch', 'compile', header=header)


def _run(metal, msl, air, **kw):
    with open(msl, 'rb') as f:
        return spawn_run([*metal, *_plan(False)['stdin'], air], stdin=f, **kw)


def compile(metal, msl, air):
    pch = header(metal)
    for flag, options in _plan(bool(pch))['attempts']:
        try:
            result = _run([*metal, flag, pch] if flag else metal, msl, air, **options)
        except subprocess.CalledProcessError:
            if not flag:
                print(_feo_shader('pch', 'error', source=str(msl)), file=sys.stderr, flush=True)
            raise
        if not flag: return
        if not result.returncode:
            sys.stderr.buffer.write(result.stderr)
            sys.stderr.flush()
            return
"#,
    );
    Ok(())
}
