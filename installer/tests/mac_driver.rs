//! Exercise the installed Python boundary without a title, GPU work, network
//! access, or a write to the runtime. Only the fixture's temp folder is used.
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{env, fmt::Write, fs, path::PathBuf, process::Command};

const TRIALS: &str = r#"
import contextlib, io, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock
root, scratch = map(Path, sys.argv[1:])
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d

def rejected(flags):
    with contextlib.redirect_stderr(io.StringIO()):
        try: d.parse_args(flags)
        except SystemExit as e:
            assert e.code == 2
            return
    raise AssertionError(flags)

assert d.parse_args([]).platform == 'mac-app'
for opt in ('--prepare-xcode', '--framework', '--shader-files', '--show-fps'):
    rejected([opt])
for opt in ('--romfs', '--shell-framework', '--team-id', '--xcode-workspace', '--acnh-speedfix', '--nvn-runtime-python'):
    rejected([opt, 'separate'])
for name in ('IpaWatch', 'detect_development_team', 'ios_gpus', 'prepare_acnh_ios_variant', 'check_ios_sdk'):
    assert not hasattr(d, name), name

# Metal is probed separately by the driver, version check and tool lock.
tools = [args for mode, args in d.toolchain(root) if mode == 'tool']
assert len(tools) == 4 and all(args[:3] == ['xcrun', '-sdk', 'macosx'] for args in tools)
own = d.own_compilers
lock = own.tool_lock
lock.sha16 = lambda _: 'fixture'
lock.xlate_embedded = lambda: 'fixture'
def metal(argv, **kw):
    assert argv == ['xcrun', '-sdk', 'macosx', 'metal', '--version'], argv
    return SimpleNamespace(stdout='Apple metal version 32023.100', returncode=0)
d.subprocess.run = Mock(side_effect=metal)
assert [row[0] for row in own.other_metal()] == ['metal_macosx']
assert [k for k in lock.tools_now() if k.startswith('metal_')] == ['metal_macosx']
assert 'metal_macosx' not in lock.tools_now(False)
assert d.subprocess.run.call_count == 2
d.subprocess.run = Mock(side_effect=AssertionError('unexpected external command'))

# Stub translation and profile probing, retaining the actual reuse decisions,
# Mac shader library image writer, cache pruning and validation of layer files.
d.PROG = Mock()
d.say = lambda message: None
d.shader_regressions = d.prune_shader_cache = lambda *args: None
d._seed_hooks.seed_shader_reuse_note = lambda *args: args[8]
d.chain_files = lambda _: []
d.translator_key = d.shader_profile_key = d.stale_shaders = lambda *args: None
d.fingerprint = lambda key, *args, **kwargs: key
d.chain_tables = lambda *args: True
for i in range(200):
    target = ('mac', 'mac-app')[i % 2]
    opts = ['--platform', target, '--out', f'Mac {i}.app', '--romfs-overlay', f'Overlay {i}']
    args = d.parse_args(opts)
    assert args.platform == target and args.romfs_overlay == [f'Overlay {i}']
    rejected(['--platform', ('ios', 'ipados', 'iphoneos', 'simulator')[i % 4], *opts[2:]])

    work = scratch / f'Case {i}'
    sh = work / 'shader'
    mobile = sh / 'ios'
    mobile.mkdir(parents=True)
    sentinel = mobile / 'b-ffffffffffff.img'
    sentinel.write_bytes(b'leave me alone')
    chain, key = f'{i:012x}', f'key-{i}'
    d.chain_of = lambda repo: chain
    env = dict(WORK=str(work), IOSOUT=str(mobile), DMSH_TARGETS='ios')
    profile = SimpleNamespace(table=lambda name: work / name)
    partial = i % 5 == 0
    out = sh / ('partial' if partial else 'cache')
    def translate(cmd, log, *, env):
        assert env['DMSH_TARGETS'] == 'mac' and 'IOSOUT' not in env
        assert cmd[3] == out
        lib = out / f'b-{chain}'
        lib.mkdir(parents=True, exist_ok=True)
        (lib / f'{i}_b.metallib').write_bytes(b'MTLB fixture')
        log.write_text('shaders 1: ok 1\n')
    d.run = Mock(side_effect=translate)
    for _ in range(2):
        assert d.build_shaders(sys.executable, root, sh, 'unused', env, work, profile, key,
                               seen=[f'key-{i}'] if partial else None) == out
    assert d.run.call_count == 1
    if not partial: assert (out / f'b-{chain}.img').is_file()

    api = ('vk', 'gl')[i % 2]
    dest = work / 'layer' if i % 3 else sh
    def layer(cmd, log, *, env):
        assert '--ios' not in cmd and cmd[-1] == dest
        folder = dest / api
        folder.mkdir(parents=True)
        (folder / f'{api}_shaders.metallib').write_bytes(b'MTLB fixture')
        (folder / f'{api}_shaders.tsv').write_text(key)
        log.write_text(f'macosx: {i+1} shaders\n')
    d.run = Mock(side_effect=layer)
    for _ in range(2):
        assert d.layer_shaders(sys.executable, root, api, api, [], sh, key, work, env, True, mac_out=dest) == dest
    assert d.run.call_count == 1
    assert list(mobile.iterdir()) == [sentinel] and sentinel.read_bytes() == b'leave me alone'
"#;

#[test]
#[ignore = "requires the installed Mac-only driver"]
fn mac_driver() -> Result<()> {
    let base = PathBuf::from(env::var_os("HOME").context("Missing HOME")?)
        .join("Library/Application Support/NX2AppleRust");
    let runtime = base.join("runtime").canonicalize()?;
    let entry = runtime.join("scripts/build_ipa_from_nsp.py");
    ensure!(entry.symlink_metadata()?.is_file(), "Invalid build driver");
    let mut digest = String::with_capacity(64);
    for byte in Sha256::digest(fs::read(&entry)?) {
        write!(digest, "{byte:02x}")?;
    }
    ensure!(
        fs::read_to_string(runtime.join(".feo-script"))?.trim() == digest,
        "Changed build driver"
    );
    let scratch = tempfile::tempdir()?;
    let status = Command::new(base.join("python/bin/python3"))
        .env_clear()
        .env("HOME", scratch.path())
        .env("CFFIXED_USER_HOME", scratch.path())
        .current_dir(scratch.path())
        .args(["-I", "-B", "-c", TRIALS])
        .arg(&runtime)
        .arg(scratch.path())
        .status()?;
    ensure!(status.success(), "Mac-only driver test failed");
    println!("Mac SDK checks and 200 Mac target, shader build and warm cache rounds passed");
    Ok(())
}
