// SPDX-License-Identifier: MIT
//! Compare the complete prewarm update, including the host cache, planner,
//! worker callbacks, partial failures and final user diagnostics. Only the
//! external host, Xcode commands and scratch leases are synthetic.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import contextlib, hashlib, io, json, os, random, re, shutil, sys
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'dm/gfx/tools'))
import pso_offline as p
assert Path(p.__file__) == root / 'dm/gfx/tools/pso_offline.py'
os.environ['DM_PSO_ARCH_TRIM'] = '0'
calls = []
def audit(event, args):
    if event != 'subprocess.Popen': return
    assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
    command, = args[1][1:]
    assert command in ('pso-prebuild','pso-records','metal-jobs','pso-pairs'), command
    calls.append(command)
sys.addaudithook(audit)

def digest(data):
    return hashlib.sha256(data).hexdigest()

def hashed(value):
    return digest(json.dumps(value, separators=(',', ':')).encode())

def trial(n, folder):
    rng = random.Random(2976 + n)
    case = n % 24
    out, work, lib, tables = [folder / name for name in ('app λ','work','libs','tables')]
    for d in (out, work, lib, tables): d.mkdir()
    for name in ('applegpu_old-prewarm-00.mtl4a','old-prewarm-00.keys','prewarm.tsv','keep.mtl4a'):
        (out/name).write_text('previous')
    host = folder / 'host 🚀'
    if case == 3: host.mkdir()
    elif case != 2: host.write_text(f'fake exporter {n}')
    shader = tables / 'shader_map.tsv'
    if case != 4: shader.write_text(f'map {n}')
    manifest = folder / 'rows'
    rows = '' if case == 1 else ''.join(f'R\t{n}-{i}\nM\t{n}-{i}\n' for i in range(1 + n%7))
    manifest.write_text('C\tignored\n' + rows + rows)
    (lib/'inputs.tsv').write_text('synthetic')
    platform = 'ios' if case in (15,16) else 'macos'
    archs = ['applegpu_a','applegpu_b'][:2 if case in (11,12,15,18,20,21) else 1]
    opts = SimpleNamespace(prewarm_host=None if case == 0 else host, platform=platform,
        os_min='27.0' if n%3 else None, shader_map=[shader], manifest=[manifest],
        batch_size=rng.choice([0,3,4,7]))
    trace, snapshots, old = [], [], {}
    name = f'f λ {n}'
    entries = []
    for i in range(0 if case == 8 else 5 + n%6):
        kind = rng.choice(p.PIPELINE_KINDS)
        desc = {'z': [False,-0.0,7.5e-8], 'a': 1<<73, 'label': f'{n}:{i} 🚀'}
        desc[rng.choice(p.PIPELINE_FN_FIELDS)] = rng.choice(['fnd:spec','fnd:'+name,'missing'])
        entries.append(dict(kind=kind, key=f'{n*100+i+1:016x}', desc=desc, sparse_fallback_key=f'{100000+i:x}'))
    doc = dict(pipelines=entries,
        libraries=[dict(label='A',path='old'),dict(path='lib 🚀',label='A')],
        function_descriptors=dict(
            library_function_descriptors=[dict(label=name,library='missing'),
                                          dict(name='fn',label=name,library='lib:A')],
            specialized_function_descriptors=[dict(function_descriptor='fnd:'+name,label='spec')]))
    def external(cmd, *, stdout, stderr, env, cwd):
        assert cmd == [str(host.resolve())] and stderr == p.subprocess.STDOUT
        trace.append(['export',env.get('DM_PSO_PREBUILD_DEPTH'),env.get('DM_NVN_ROP_F16'),
                      env['DM_NVN_METALWA'],Path(env['DM_PSO_MANIFEST']).read_text()])
        if case == 5: raise OSError('synthetic launch error')
        if case == 6:
            print('prebuild error λ',file=stdout)
            return SimpleNamespace(returncode=7)
        if case != 7:
            stage = Path(env['DM_PSO_PREBUILD_OUT'])
            (stage/'prewarm_export.json').write_text(json.dumps(doc))
            (stage/'prewarm.tsv').write_text(f'export\t{n}\nfiles\t99\n')
        print(f'host: pipeline prebuild: exported {len(entries)} descriptors',file=stdout)
        return SimpleNamespace(returncode=0)
    def compiler(cfg,batch,dst,bwork,arch,platform,osmin,library,sparse_out):
        trace.append(['compile',hashed(cfg),hashed(batch),dst.name,bwork.name,arch,platform,osmin])
        if case == 10: raise KeyboardInterrupt('cancel')
        if case == 17: raise OSError('synthetic disk error')
        if case in (9,20) or case in (11,15) and arch == archs[0]:
            raise p.PrewarmFailed('synthetic Metal failure')
        dst.write_bytes(hashed(cfg).encode())
        if case in (12,16,21,22):
            sparse_out.add((0,batch[-1]['kind']))
        if case in (12,13,16,18,22):
            return [(0,batch[0]['kind'],f'synthetic omission {n} λ')]
        return []
    def version(platform):
        trace.append(['toolchain',platform])
        if case == 19: raise OSError('toolchain missing')
        return f'compiler {n}'
    class Scratch:
        def sub(self,name,need):
            trace.append(['lease',name,need])
            return None if n%2 else folder / ('lease-' + name)
    def run():
        calls.clear()
        text = io.StringIO()
        with contextlib.redirect_stdout(text), patch.object(p.subprocess, 'run', external), \
             patch.multiple(p, compile_prewarm_batch=compiler, tool_version=version, os_min_default=lambda platform:'28.0'):
            extra = dict(rows=rows if opts.prewarm_host else '') if installed and n%2 else {}
            try:
                result = p.update_prewarm(opts,lib,out,work,archs,bool(n%2),scratch=Scratch(),**extra)
            except KeyboardInterrupt as e:
                result = type(e).__name__,str(e)
        if installed:
            assert calls.count('pso-prebuild') == 1
            assert calls.count('pso-records') == calls.count('metal-jobs') <= 1
        artifacts = []
        for path in sorted(out.iterdir()):
            now = path.stat().st_ino,path.stat().st_mtime_ns
            artifacts.append((path.name, digest(path.read_bytes()), old.get(path.name) == now))
            old[path.name] = now
        # Paths inside host failure messages and elapsed times vary by run.
        log = text.getvalue().replace(str(Path.cwd()),'<cwd>')
        log = re.sub(r'(?<= in )\d+ s|(?<=, )\d+ s', '<duration>', log)
        snapshots.append([result,log,list(trace),artifacts])
        trace.clear()
    run()
    if case in (12,13,14,16,18,21,22,23):
        run()
        if case == 23:
            opts.prewarm_host = None
            run()
    return hashed(snapshots)

for n in range(240):
    folder = Path(f'case {n}')
    folder.mkdir()
    try:
        print(n, trial(n,folder), flush=True)
    finally:
        shutil.rmtree(folder)
"#;

#[test]
#[ignore = "requires the pinned engine and installed prewarm controller"]
fn pso_prebuild() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let run = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let result = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode} prewarm update failed after {} trials: {}",
            result.stdout.iter().filter(|&&b| b == b'\n').count(),
            String::from_utf8_lossy(&result.stderr)
        );
        Ok(String::from_utf8(result.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    ensure!(
        reference.lines().count() == 240 && installed.lines().count() == 240,
        "Incomplete prewarm update trials"
    );
    for (a, b) in reference.lines().zip(installed.lines()) {
        assert_eq!(a, b, "Divergent prewarm update");
    }
    println!("240 synthetic prewarm updates matched the pinned host controller");
    Ok(())
}
