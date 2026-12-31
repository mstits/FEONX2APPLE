//! Install the Metal passes in the private Mac export. Both the worker cache
//! and the host chain must change when a Rust transformation changes.
use crate::{hash, pinned, run};
use anyhow::{Context, Result};
use std::{fs, path::Path, process::Command};

type Pass = (&'static str, &'static str, fn(&mut String) -> Result<()>);
const PASSES: &[Pass] = &[
    (
        "dmsh_alpha.py",
        "1b55d90ad86f26cfb2002115c0a871fac5820cc02815e503595aac98c30c33e8",
        crate::shader_alpha::adapt,
    ),
    (
        "dmsh_atomic.py",
        "0dd3d6e6507371912c2fae2d9ce5b8df535bcc4a56be84c5483bd84c1f8f3fe5",
        crate::shader_atomic::adapt,
    ),
    (
        "dmsh_geometry.py",
        "186de3dafdb0e283d03e91be8556094c1371b3d6b43952b4a94aa454b1935ef0",
        crate::shader_geometry::adapt,
    ),
    (
        "dmsh_logic.py",
        "29dc14276c25b045c60a410b016fe1a972ad59e0a7e84c7a5f5ac1b0e3f0c3eb",
        crate::shader_logic::adapt,
    ),
    (
        "dmsh_vin.py",
        "c17d1e88e2764bfdad491b86135f1397d420757d6ef6d31460b2a8d617c2aa78",
        crate::shader_vin::adapt,
    ),
    (
        "dmsh_wide.py",
        "8ed441e7c5e0f93969c968438feafde7a29e70a883f0d8d6ba962d80a8c85903",
        crate::shader_wide::adapt,
    ),
    (
        "dmsh_build.py",
        "03a896b6aedf4c47a61850075da8d5fde09d0868df09b5f8988280fd81893fdf",
        crate::shader_batch::adapt,
    ),
];
const BRIDGE: &str = r#"

def _feo_load_shader():
    import ctypes, json
    from pathlib import Path
    lib = ctypes.CDLL(str(Path(__file__).resolve().parents[2] / 'mac/libfeo_shader.dylib'))
    lib.feo_shader_transform.argtypes = (ctypes.c_char_p, ctypes.c_size_t)
    lib.feo_shader_transform.restype = ctypes.c_void_p
    lib.feo_shader_free.argtypes = (ctypes.c_void_p,)
    lib.feo_shader_free.restype = None

    def transform(stage, action, **fields):
        payload = json.dumps([stage, action, fields], ensure_ascii=False, allow_nan=False, separators=(',', ':')).encode()
        raw = lib.feo_shader_transform(payload, len(payload))
        if not raw:
            raise RuntimeError('Rust shader pass failed')
        try:
            success, value = json.loads(ctypes.string_at(raw))
        finally:
            lib.feo_shader_free(raw)
        if not success:
            raise ValueError(value)
        return value
    return transform


_feo_shader = _feo_load_shader()
del _feo_load_shader
"#;

fn revision() -> String {
    hash(
        concat!(
            include_str!("../../Cargo.lock"),
            include_str!("../../shader/Cargo.toml"),
            include_str!("../../shader/src/lib.rs"),
            include_str!("../../shader/src/alpha.rs"),
            include_str!("../../shader/src/atomic.rs"),
            include_str!("../../shader/src/geometry.rs"),
            include_str!("../../shader/src/logic.rs"),
            include_str!("../../shader/src/vin.rs"),
            include_str!("../../shader/src/wide.rs"),
            include_str!("../../shader/src/batch.rs"),
        )
        .as_bytes(),
    )
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let tools = tree.join("dm/gfx/tools");
    let path = tools.join("dmsh_abi.py");
    let mut abi = pinned(
        &path,
        "7fef7aa1ea3a2295abb3cb35ebcaa70ea72bdd7c254c2d393d95626b50b352aa",
    )?;
    abi.push_str(BRIDGE);
    // code_form() ignores comments. Use a real assignment in the ABI
    // module shared by the per-shader fingerprint and the chain version.
    abi.push_str(&format!("_FEO_SHADER_REVISION = '{}'\n", revision()));
    fs::write(path, abi)?;
    for &(file, digest, adapt) in PASSES {
        let path = tools.join(file);
        let mut source = pinned(&path, digest)?;
        adapt(&mut source).with_context(|| format!("Adapting {file}"))?;
        source.insert_str(0, "from dmsh_abi import _feo_shader\n");
        fs::write(path, source)?;
    }
    let python = tree
        .parent()
        .context("Missing installer base")?
        .join("python/bin/python3");
    // Fail before publishing a runtime with an unloadable Mach-O image.
    run(Command::new(&python)
        .env_clear()
        .args([
            "-I",
            "-S",
            "-B",
            "-c",
            r#"
import ctypes, sys
sys.path.insert(0, sys.argv[1])
from dmsh_abi import _feo_shader
if _feo_shader('atomic', '_split_args', source='a, f(1,2)') != ['a', 'f(1,2)']:
    raise ValueError('Invalid Metal pass result')
loader = ctypes.CDLL(sys.argv[2])
for entry in ('feo_module_open', 'feo_module_read', 'feo_module_close'):
    getattr(loader, entry)
"#,
        ])
        .arg(&tools)
        .arg(tree.join("dm/mac/libfeo_module.dylib")))?;
    run(Command::new(python)
        .env_clear()
        .args(["-I", "-S", "-B"])
        .arg(tools.join("dmsh_chain.py"))
        .arg("--header"))?;
    Ok(())
}

/// Setup is the only writer of the header compiled into the installed host.
/// A command-line override cannot update the host's embedded tag.
pub(crate) fn adapt_driver(driver: &mut String) -> Result<()> {
    let start = driver
        .find("def chain_header(py, repo, env, logs):")
        .context("Missing driver shader chain check")?;
    let end = start
        + driver[start..]
            .find("CHAIN_TABLES = (")
            .context("Missing shader table boundary")?;
    driver.replace_range(start..end,r#"def chain_header(py, repo, env, logs):
    r = subprocess.run([str(py), '-I', '-S', '-B', str(repo / 'dm/gfx/tools/dmsh_chain.py')], env=env, capture_output=True, text=True)
    if r.returncode:
        raise BuildError(f'Cannot check the installed shader version: {r.stderr.strip()[-500:]}')
    version = r.stdout.strip()
    if not re.fullmatch('[0-9a-f]{12}', version) or chain_of(repo) != version:
        raise BuildError('Shader options or sources disagree with the installed Mac host. Restore default translation options or rerun setup.')


"#);
    Ok(())
}
