//! Compare profile keys, order and explanations against the pinned survey rules.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
    process::Command,
};

const HEAP: &str = "_ZN2nn2os17SetMemoryHeapSizeEm";

fn module(kind: &str, exports: &[&str], far: bool) -> Value {
    json!({"kind": kind, "exports": exports, "bss": 0x19000000, "far": far})
}

fn surveys() -> Vec<Value> {
    let mut cases = Vec::new();
    // Cross the engine indicators, including incomplete evidence and two
    // engines claiming the same shader group. Keep load order nonlexical.
    for mask in 0_usize..256 {
        let bit = |i: u32| mask & (1 << i) != 0;
        let mut imports = vec!["media", "memcpy", "driver", "例"];
        if bit(0) {
            imports.push("nvnBootstrapLoader");
        }
        if bit(6) {
            imports.push(HEAP);
        }
        let mut markers = vec!["unrelated"];
        if bit(1) {
            markers.push("Unreal");
        }
        if bit(2) {
            markers.push("RE Engine");
        }
        let root = if bit(3) { "hagi.config" } else { "Hagi.config" };
        let hooks = match mask % 7 {
            0 => Value::Null, // use the host's actual hook list
            1 => json!([]),
            2 => json!(["media", "memcpy"]),
            _ => json!(["memcpy", "例"]),
        };
        let sysres = [0, 0, 1, 40 << 20, 0x04000001][mask % 5];
        cases.push(json!([hooks, {
            "mods": {
                "rtld": {},
                "main": {"imports": imports, "bss": 17, "far": true},
                "subsdk10": module("movie", &["media"], true),
                "subsdk2": module("工具", &["例"], false),
                "subsdk02": module("mixed", &["memcpy", "例", "media"], false),
                "subsdk1": module("lib", &["memcpy"], true),
                "subsdk4": module("NintendoSDK_Vulkan", &["driver"], true),
                "subsdk3": module("NintendoSDK_OpenGL", &["driver"], true),
                "subsdk6": module("unused", &["absent"], true),
                "sdk": {"far": false, "bss": 0}
            },
            "romfs": {
                "root": [root, "data.bin"],
                "exts": {".pak": i32::from(bit(4))},
                "mags": {"RE Engine PAK": i32::from(bit(5))}
            },
            "main_markers": markers, "ounce": bit(7), "sysres": sysres
        }]));
    }

    // Minimal facts. Cross 256 MiB rounding boundaries with a single byte
    // of extra far BSS, and exercise the minimum heap even above the pool.
    for (ounce, pool) in [(false, 0xcd500000_u64), (true, 0x240000000)] {
        let threshold = (pool - (64 << 20)) % (256 << 20);
        for bss in [0, threshold - 1, threshold, threshold + 1, pool, pool + 1] {
            let mut facts = json!({
                "mods": {"main": {"imports": [HEAP], "far": true, "bss": bss}},
                "romfs": {"root": [], "exts": {}}, "sysres": 0
            });
            if ounce {
                facts["ounce"] = json!(true);
            }
            cases.push(json!([[], facts]));
        }
    }
    cases
}

// Each interpreter imports exactly one copy. Reconstitute the sets used by
// facts_of and verify both installed entry points really invoke the packer.
const BRIDGE: &str = r#"
import json, sys
from pathlib import Path
root = Path(sys.argv[1])
sys.path.insert(0, str(root / 'dm/games'))
import profile_guess as pg
assert Path(pg.__file__) == root / 'dm/games/profile_guess.py'

calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen' and len(args[1]) > 1 and args[1][1] == 'profile-guess':
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        calls += 1
sys.addaudithook(audit)

for i, (hooks, facts) in enumerate(json.loads(Path('cases.json').read_bytes())):
    for m in facts['mods'].values():
        for k in ('imports', 'exports'):
            if k in m: m[k] = set(m[k])
    facts['romfs']['root'] = set(facts['romfs']['root'])
    if 'main_markers' in facts: facts['main_markers'] = set(facts['main_markers'])
    pair = []
    for f, args in [(pg.engine, ()), (pg.guess, (None if hooks is None else set(hooks),))]:
        before = calls
        result = f(facts, *args)
        if sys.argv[2] == 'installed': assert calls > before, (i, f.__name__)
        assert all(isinstance(v, tuple) and len(v) == 2 for v in result.values())
        pair.append(list(result.items()))
    print(json.dumps(pair))
"#;

fn run(python: &Path, tree: &Path, mode: &str, cases: &[Value]) -> Result<String> {
    let work = tempfile::tempdir()?;
    fs::write(work.path().join("cases.json"), serde_json::to_vec(cases)?)?;
    let out = Command::new(python)
        .current_dir(work.path())
        .env_clear()
        .env("HOME", work.path())
        .env("TMPDIR", work.path())
        .env("PATH", "/usr/bin:/bin")
        .args(["-I", "-B", "-c", BRIDGE])
        .arg(tree)
        .arg(mode)
        .output()?;
    ensure!(
        out.status.success(),
        "{mode} profile trials failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Rust profile rules"]
fn profile_guess() -> Result<()> {
    let base = PathBuf::from(env::var_os("HOME").context("Missing HOME")?)
        .join("Library/Application Support/NX2AppleRust");
    let runtime = base.join("runtime").canonicalize()?;
    let packer = runtime.join("dm/mac/feo-pack");
    ensure!(packer.symlink_metadata()?.is_file(), "Invalid packer");
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(fs::read(packer)?) {
        write!(digest, "{byte:02x}")?;
    }
    ensure!(
        fs::read_to_string(runtime.join(".feo-pack"))?.trim() == digest,
        "Changed installed packer"
    );
    let engine = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../engine")
        .canonicalize()?;
    let python = base.join("python/bin/python3");
    let cases = surveys();
    let expected = run(&python, &engine, "reference", &cases)?;
    let actual = run(&python, &runtime, "installed", &cases)?;
    assert_eq!(expected.lines().count(), cases.len());
    assert_eq!(actual.lines().count(), cases.len());
    for (index, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "Profile differs at trial {index}");
    }
    println!(
        "{} profile and engine decisions matched the pinned survey",
        cases.len()
    );
    Ok(())
}
