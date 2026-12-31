//! The driver polls local capture inventories without spawning a process.
//! Exercise complete and partial records and a synthetic observation log.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import json, os, struct, sys, tempfile
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import Mock

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
d.PROG = Mock()
d.say = lambda *args: None
d.build_mac_host = lambda *args: None
d.rfs.source = lambda folder: folder
calls = set()
def audit(event, args):
    if event == 'subprocess.Popen':
        raise AssertionError('unexpected process during capture scan')
    if event == 'ctypes.dlsym':
        if args[1].startswith('feo_capture_'):
            assert Path(args[0]._name) == root / 'dm/mac/libfeo_module.dylib'
            calls.add(args[1])
sys.addaudithook(audit)

def table(keys):
    return sorted(keys) if keys is not None else None

def output(size):
    buf = bytearray(size)
    buf[:4] = bytes.fromhex('91688619')
    struct.pack_into('<I', buf, 0x44, size)
    return buf

for i in range(224):
    with tempfile.TemporaryDirectory(dir='.') as temp:
        folder = Path(temp)
        cap = folder / f'captured {i} λ'
        cap.mkdir()
        x, y, z = [f'{0xdeadbeef0000+i*13+j:016x}' for j in range(3)]
        profile = SimpleNamespace(table=lambda name: folder / name, get=lambda k, default: default)
        shader_map = profile.table('shader_map.tsv')
        if i % 7:
            shader_map.write_bytes(b'\xff\n' + (
                f'/glslc_capture/{x}.glslc#xyz\n/glslc_capture/{y.upper()}.glslc#\n'
                f'/glslc_capture/{x}.glslc#\r/glslc_capture/{z}.glslc\n'
                + (f'/glslc_capture/{y}.glslc#' if i%3 else '')).encode())
        for api, suffix in [('vk',''),('gl','.vert')]:
            if i % 5:
                lines = (f'# {x}\r\n {x}{suffix}\t \u2028 {y}{suffix}  \r  # indented\n{x}{suffix}' if i%4 else '# empty\n')
                profile.table(f'{api}_capture.tsv').write_text(lines)
        for name in [x+'.vert',y+'.frag',x+'.spv',x+'.vert.tmp',z+'.part',x.upper()+'.vert',
                     y.upper()+'.spv', '0'*15 + '.spv','z'*16 + '.spv', z+'.FRAG']:
            (cap/name).write_bytes(b'x'*(i%13))
        blob=output(0x48+i)
        (cap/(x+'.glslc')).write_bytes(blob)
        (cap/(y+'.glslc')).write_bytes(blob[:-1])
        (cap/(z+'.glslc')).write_bytes(b'0'+blob[1:])
        (cap/'pending.glslc.tmp').write_bytes(blob)
        (cap/'custom.glslc').write_bytes(blob[:i%73])
        gl = folder/'gl_shaders.tsv'
        if i % 4:
            gl.write_text('# abc\tx\ty\t/file\r\nmain\t1\tx\tmain\n' + ('ref\t2\ty\t/rom' if i & 1 else ''))
        log = folder/'log'
        if i % 9:
            stage = ['fragment','vertex','pixel'][i%3]
            log.write_bytes(b'\xff'+f'[gl] [RED] {stage} shader {x} ({i%8} bytes of GLSL) is not in the library'.encode())
        if i % 2:
            for source in (shader_map, gl, folder/'gl_capture.tsv', folder/'vk_capture.tsv'):
                if source.is_file():
                    shared = source.with_suffix('.shared')
                    source.rename(shared)
                    source.symlink_to(shared.name)
        result = [table(d.capture_wanted(profile,api)) for api in ('vk','gl')]
        result += [table(d.glslc_wanted(profile)),sorted(d.glslc_done(cap)), d.gl_capture_keys(cap),
                   sorted(d.capture_done(cap,'vk')), sorted(d.capture_done(cap,'gl')),
                   d.gl_table_only_main(gl), d.glslc_log_saw_gl_shaders(log)]
        if installed:
            for api in ('vk','gl'):
                assert d._capture_read(api + '-count',cap) == len(d.capture_done(cap,api))
        assert d.glslc_done(folder/'absent') == set()
        assert d.capture_done(folder/'absent','gl') == set()
        # A simulated empty GLSLC run may proceed only if we can recover
        # submitted keys and the compiler did not report an error.
        shader_map.write_text('')
        def fake_boot(host, patched, env, rd, logfile, seconds, done):
            assert done() is False
            entries = [f'[RED] shader {key} is not in the shader map' for key in (x,x,y)] if i%3 else []
            if i%5 == 0: entries.append('[RED] glslc: invalid header')
            logfile.write_text('\n'.join(entries))
        d.boot_mac=fake_boot
        try:
            observed = d.capture_glslc(root, {'v0':folder}, 'v0', folder/'patched', folder/'work', {}, folder, profile)
        except d.BuildError:
            assert i%3 == 0 or i%5 == 0
            observed=set()
        else:
            assert observed=={x,y} and i%3 and i%5
        # Exercise the actual polling callback. The only substitute for
        # elapsed time is a deterministic clock advanced by the fake host.
        api = 'gl' if i&1 else 'vk'
        suffix = '.vert' if api=='gl' else '.spv'
        tablefile=profile.table(api+'_capture.tsv')
        registered=bool(i&2)
        tablefile.write_text((x+suffix if api=='gl' else x) if registered else '')
        clock=[0.0]
        d.time=SimpleNamespace(time=lambda:clock[0])
        d.require_glslang=lambda *args:None
        d.subprocess=SimpleNamespace(run=lambda *args,**kw: SimpleNamespace(returncode=1))
        def poll_boot(host, patched, env, rd, logfile, seconds, done, group):
            path=Path(env[d.CAPTURES[api]['env']])
            assert done() is False
            (path/(x+suffix)).write_bytes(b'a')
            assert done() == registered
            if not registered:
                clock[0]=20.0
                assert done() is False
                clock[0]=20.25
                if api=='gl':
                    pending=path/'compiler.tmp'
                    pending.touch()
                    assert done() is False
                    pending.unlink()
                assert done() is True
        d.boot_mac=poll_boot
        out=d.capture_shaders(root,folder,folder/'patched',folder/'work',{},folder,profile,api)
        assert (out/(x+suffix)).read_bytes()==b'a'
        print(json.dumps([*result,sorted(observed)]))

if installed:
    assert calls == {'feo_capture_plan','feo_capture_free'}
    # Never follow a capture name to another file, directory or FIFO.
    cap = Path('unsafe')
    cap.mkdir()
    (cap/'file').write_bytes(output(0x48))
    (cap/'bad.glslc').symlink_to('file')
    (cap/(x+'.vert')).symlink_to('file')
    os.mkfifo(cap/'unexpected.glslc')
    (cap/(x+'.spv')).mkdir()
    assert not d.glslc_done(cap)
    assert not d.capture_done(cap,'gl') and not d.capture_done(cap,'vk')
    redirect = Path('link')
    redirect.symlink_to(cap)
    (cap/'real.glslc').write_bytes(output(0x48))
    assert not d.glslc_done(redirect)
    assert d.glslc_done(cap) == {'real.glslc'}
    broken = Path('broken.tsv')
    broken.symlink_to('absent-table.tsv')
    try: d.glslc_wanted(SimpleNamespace(table=lambda _: broken))
    except d.BuildError: pass
    else: raise AssertionError('broken table disabled capture requirements')
"#;

#[test]
#[ignore = "requires the installed Mac build driver"]
fn capture_plan() -> Result<()> {
    let h = Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let run = |mode: &str| -> Result<Vec<u8>> {
        let dir = tempfile::tempdir()?;
        let out = h.command(dir.path(), PROBE, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        ensure!(
            out.stdout.iter().filter(|&&b| b == b'\n').count() == 224,
            "Incomplete {mode} capture comparisons"
        );
        Ok(out.stdout)
    };
    ensure!(
        run("reference")? == run("installed")?,
        "Capture discovery changed"
    );
    println!("224 capture profile, GL/Vulkan/GLSLC inventory and offline evidence trials matched");
    Ok(())
}
