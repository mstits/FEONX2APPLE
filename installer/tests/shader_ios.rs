//! Check the shared Metal compiler identity, SDK lookup and per-source
//! flags. Tool resolution, compilation and linking all use test doubles.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, concurrent.futures, json, os, subprocess, sys
from pathlib import Path
from unittest.mock import patch

root = Path(sys.argv[1]) / 'dm'
installed = sys.argv[2] == 'installed'
sys.path[:0] = [str(root/'ios/tools'), str(root/'gfx/tools')]
calls = collections.Counter()
if installed:
    import dmsh_abi
    invoke = dmsh_abi._feo_shader
    def count(stage, action, **kwargs):
        assert stage == 'pch'
        calls[action] += 1
        return invoke(stage, action, **kwargs)
    dmsh_abi._feo_shader = count

import ios_metal as ios
assert not calls and Path(ios.__file__) == root/'ios/tools/ios_metal.py'
assert ios.IOS_FLAGS[0] == ios.IOS_MIN_FLAG and ios.METAL4 == b'vertex_value<'
assert 'bracket' not in ios.RECORD and '-isysroot' not in ios.RECORD
print(json.dumps([ios.IOS_MIN_FLAG, ios.IOS_FLAGS, ios.METAL, ios.METALLIB,
                  ios.METAL4, ios.METAL4_FLAG, ios.RECORD, ios.DEPTH], default=repr))

queries = [('-f', 'metal'), ('--show-sdk-path',), ('-f', 'metallib')]
def xcrun(cmd, **kwargs):
    assert ios._lock.locked() and cmd[:3] == ['xcrun','-sdk','iphoneos']
    assert kwargs == dict(text=True, check=True, capture_output=True)
    pos = queries.index(tuple(cmd[3:]))
    dev = os.environ.get('DEVELOPER_DIR', '')
    trace.append(('xcrun', dev, cmd))
    output = f'\t/{dev}/{i} λ/{["metal", "ios.sdk", "metallib"][pos]} \r\n'
    if broken == 1 + pos: output = '\u2002 \n'
    if broken == 4 + pos: raise OSError('unavailable')
    if broken == 7 + pos: raise subprocess.CalledProcessError(7, cmd)
    if broken == 10 + pos: output = None
    return subprocess.CompletedProcess(cmd, 0, output, '')

def compiler(cmd, source, air):
    trace.append(('compile', cmd, source, air))
    assert not ios._lock.locked() and ios.IOS_MIN_FLAG in cmd
    assert cmd[:4] == ios.METAL[:4] or (cmd[1] == '-isysroot' and cmd[2])
    if failure == 1: raise subprocess.CalledProcessError(12, cmd)

def linker(cmd, **kwargs):
    assert kwargs == {'check': True} and not ios._lock.locked()
    trace.append(('link', cmd))
    if failure == 2: raise subprocess.CalledProcessError(13, cmd)

def build(msl, air, lib):
    try:
        return ios.compile(msl, air, lib)
    except subprocess.CalledProcessError as e:
        return ['error', e.returncode, e.cmd]
    except OSError as e:
        return [type(e).__name__, e.errno, e.filename]

def developer(key):
    if key: os.environ['DEVELOPER_DIR'] = key
    else: os.environ.pop('DEVELOPER_DIR', None)

samples = [b'', b'vertex_value', b'vertex_value<', b'vertex_value <float>',
           b'\xff\0vertex_value<half3>\0\xff', b'/* vertex_value< */',
           b'Vertex_value<', b'vertex_value\n<', b'xvertex_value<<', b'vertex_value\x00<',
           b'vertex_value<float> v; vertex_value<int> x;', b'<vertex_value>']
with patch.object(ios.subprocess, 'run', xcrun), patch.object(ios.dmsh_pch, 'compile', compiler), \
     patch.object(ios.dmsh_pch, 'spawn_run', linker):
    for i in range(256):
        trace = []
        ios._tools.clear()
        key = f'Xcode {i} Ω' if i%3 else ''
        developer(key)
        broken, failure = i%13, (i//13)%3
        path = Path(f'fixture {i} α.metal')
        msl = [path, str(path), os.fsencode(path)][i%3]
        air = Path('output.air') if i&1 else 'a.air'
        lib = 'lib β' if i&2 else Path('b.metallib')
        data = b'x' * (4096-i if i%4 else i) + samples[i%len(samples)]
        if i%31 == 1: path.mkdir()
        elif i%31: path.write_bytes(data)
        first = build(msl, air, lib)
        if i%31 in (0, 1):
            assert not trace and not ios._tools
            if path.is_dir(): path.rmdir()
        elif broken:
            assert not ios._tools
        else:
            assert key in ios._tools

        # Retry an incomplete lookup, change the dialect for this source,
        # then switch developer directories and return to the cached tools.
        broken, failure = 0, (failure+1)%3
        path.write_bytes(b'vertex_value<' if ios.METAL4 not in data else b'\0')
        second = build(msl, air, lib)
        cached = ios.tools()
        assert isinstance(cached, tuple) and cached is ios._tools[key]
        developer('other')
        other = ios.tools()
        assert other != cached and len(ios._tools) == 2
        developer(key)
        assert ios.tools() is cached
        print(json.dumps([trace, first, second, cached, other], default=repr, separators=(',', ':')))
        path.unlink()

    ios._tools.clear()
    trace = []
    with concurrent.futures.ThreadPoolExecutor(4) as pool:
        resolved = list(pool.map(lambda _: ios.tools(), range(64)))
    assert len(trace) == 3 and all(entry is resolved[0] for entry in resolved)
if installed:
    assert calls['ios_flags'] == 512 and calls['ios_tools'] >= 513, calls
    assert set(calls) == {'ios_flags','ios_tools'}, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} shared Metal trials failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires pinned and installed shader tools"]
fn shader_ios() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-pch", "dm/gfx/tools/dmsh_pch.py"),
        (".feo-shader-ios", "dm/ios/tools/ios_metal.py"),
    ])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    ensure!(
        expected.lines().count() == 257 && actual.lines().count() == 257,
        "Incomplete shared Metal comparison"
    );
    for (i, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(got, want, "Shared Metal comparison row {i}");
    }
    println!("Shared Metal conventions and 256 synthetic toolchain and source cases matched");
    Ok(())
}
