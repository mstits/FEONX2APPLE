//! Generate the shared Metal conventions from the same argument lists as
//! the reflection record. Preserve the worker's locked xcrun cache and
//! callbacks used by the Mac GL/Vulkan and offline shader tools.
use anyhow::{Context, Result};
use serde_json::json;
use std::{fmt::Write, fs, path::Path};

fn adapt(script: &mut String) -> Result<()> {
    let begin = script
        .find("IOS_MIN_FLAG = ")
        .context("Missing shared Metal convention")?;
    script.truncate(begin);

    let xcrun = ["xcrun", "-sdk", "iphoneos"];
    let flags = ["-mios-version-min=18.0", "-fmetal-math-mode=relaxed"];
    let mut compiler = xcrun.to_vec();
    compiler.extend(["metal", "-c", "-O1"]);
    compiler.extend(flags);
    compiler.extend(["-fpreserve-invariance", "-fwrapv"]);
    let mut linker = xcrun.to_vec();
    linker.push("metallib");
    let dialect = "-std=metal4.0";
    let record = format!(
        "{} ({dialect} for a source using vertex_value); {}",
        compiler.join(" "),
        linker.join(" ")
    );

    // The depth adjustment affects parser limits only. Keep it, resolved
    // SDK paths and any PCH out of the persisted compiler identity.
    writeln!(script, "from dmsh_abi import _feo_shader\n")?;
    for (name, value) in [
        ("IOS_MIN_FLAG", json!(flags[0])),
        ("IOS_FLAGS", json!(flags)),
        ("METAL", json!(compiler)),
        ("METALLIB", json!(linker)),
        ("METAL4_FLAG", json!(dialect)),
        ("RECORD", json!(record)),
        ("DEPTH", json!(["-fbracket-depth=1024"])),
        ("_XCRUN", json!(xcrun)),
        (
            "_QUERIES",
            json!([["-f", "metal"], ["--show-sdk-path"], ["-f", "metallib"]]),
        ),
    ] {
        writeln!(script, "{name} = {value}")?;
    }
    script.push_str(r#"METAL4 = b'vertex_value<'
_lock, _tools = threading.Lock(), {}


def _xcrun(*args):
    return subprocess.run([*_XCRUN, *args], capture_output=True, text=True, check=True).stdout.strip()


def tools():
    key = os.environ.get('DEVELOPER_DIR', '')
    with _lock:
        if key not in _tools:
            try:
                paths = [_xcrun(*args) for args in _QUERIES]
            except (OSError, subprocess.CalledProcessError, AttributeError):
                pass
            else:
                resolved = _feo_shader('pch', 'ios_tools', paths=paths, metal=METAL)
                if resolved is not None: _tools[key] = tuple(resolved)
        return _tools.get(key, (METAL, METALLIB))


def compile(msl, air, lib):
    error, flags = _feo_shader('pch', 'ios_flags', source=os.fsdecode(msl), marker=METAL4.decode(),
                               dialect=METAL4_FLAG, depth=DEPTH)
    if error is not None: raise OSError(error, os.strerror(error), os.fspath(msl))
    metal, metallib = tools()
    dmsh_pch.compile(metal + flags, msl, air)
    dmsh_pch.spawn_run([*metallib, air, '-o', lib], check=True)
"#);
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/ios/tools/ios_metal.py");
    let mut script = crate::pinned(
        &path,
        "2c1d1b5910f30a2111fa2abaface8e1bb752f7bbec55866155f29a971ac5c32b",
    )?;
    adapt(&mut script)?;
    fs::write(path, script)?;
    Ok(())
}
