//! Exercise the rewrite coordinator with synthetic directories and a recording
//! process supervisor. No module is executed and no compiler is started.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, sys
from pathlib import Path
from types import SimpleNamespace
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen' and args[1][1:2] == ['driver-modules']:
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        calls += 1
sys.addaudithook(audit)

def record(event):
    return lambda *args, **kw: trace.append([event, args, kw])
d.PROG = SimpleNamespace(**{name: record(name) for name in ('stage', 'set', 'end', 'say')})
d.pg = SimpleNamespace(aarch64=lambda _: not arm32)
d.os.cpu_count = lambda: cores
d.build_id = lambda _: 'ab' * 16
d.fingerprint = lambda *args: key
d.patch_files = d.rewriter_tool_files = lambda *args: []
d.collect_nros = lambda *args, **kw: nros
def compiler(repo, folder, logs):
    trace.append(['compiler', str(folder)])
    return folder / 'arm32_xlate'
d.ensure_arm32_xlate = compiler

def parallel(items, jobs, make_cmd, log_path, *, env, tool, on_done):
    assert list(items) == names
    trace.append(['dispatch', min(jobs, len(items)), env, tool])
    for j, name in enumerate(items):
        log = log_path(name)
        cmd = list(map(str, make_cmd(name)))
        trace.append([name, cmd, str(log)])
        dest = Path(cmd[4]).parent if arm32 else Path(cmd[3])
        assert dest == staging and log.parent == logs
        if j == len(items)-1 and case in (6,7):
            log.write_text('line\n' * 43 + 'failure\n')
            raise d.proc_group.ParallelError(name, 13 if case == 6 else 0, [(9,'worker')], 0.5, log)
        for ext in extensions:
            if case == 5 and j == 0 and ext == 'fixups.tsv': continue
            (dest / f'{name}.{ext}').touch()
        on_done(j+1)
d.proc_group.run_parallel = parallel

repo, exe = Path('fixture tools'), Path('input files')
for i in range(256):
    arm32, case = bool(i & 1), (i // 2) % 8
    trace = []
    cores = (None,1,2,4,6,8,12,16,24)[i % 9]
    mods = ['main'] + [f'lib-{j}' for j in range((i*7) % 5)]
    if i & 32: mods.reverse()
    profile = SimpleNamespace(modules_in=lambda _: mods)
    parent = Path(f'case {i} 雪')
    logs, out = parent/'build logs', parent/'patched_v2.0'
    staging = parent/'patched_v2.0.partial'
    stamp = parent/'patched_v2.0.key'
    out.mkdir(parents=True)
    (out/'previous').touch()
    key = f'{i:064x}'
    has_manifest = not arm32 and bool(i & 16)
    nro = parent/'nro_v2.0'
    nros = {}
    if has_manifest:
        nro.mkdir()
        (nro/'nro.tsv').write_text('inventory\n')
        nros = {f'nro{j}':nro/f'nro{j}.nro' for j in range((i//32)%4)}
    names = mods + list(nros)
    extensions = ('bin','tr.bin','tr.idx','fixups.tsv') if arm32 else ('patched.bin','fixups.tsv','gates.tsv','changed.tsv')
    if case in (1,2,3,4):
        for name in names:
            for ext in extensions: (out/f'{name}.{ext}').touch()
        if case == 3: (out/f'{names[-1]}.fixups.tsv').unlink()
        if has_manifest != (case == 4): (out/'nro.tsv').touch()
    previous = key + ('0' if case == 2 else '') + '\r\nnotes\n'
    stamp.write_text(previous)
    env = {'MARK':str(i)}
    if i % 3: env['DM_REWRITE_J'] = ('',str(1+i%23),' 04 ')[i%5%3]
    original, before = env.copy(), calls
    try:
        assert d.rewrite('python fixture', repo, exe, out, env, logs, profile, romfs=Path('unused')) is profile
        assert case < 5
    except d.BuildError as err:
        assert case >= 5, str(err)
        trace.append(['error', str(err)])
    assert calls == before + int(installed) and env == original
    assert (out/'previous').exists() == (case in (1,5,6,7))
    assert (stamp.read_bytes() == previous.encode()) == (case in (1,5,6,7))
    assert any(t[0]=='dispatch' for t in trace) == (case != 1)
    if case in (0,2,3,4) and has_manifest: assert (out/'nro.tsv').read_text() == 'inventory\n'
    print(json.dumps([i, trace, sorted(p.name for p in out.iterdir()), stamp.read_text()], sort_keys=True))
    d.rmtree(parent)
"#;

fn probe(h: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = h.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} rewrite dispatch: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let text = String::from_utf8(out.stdout)?;
    ensure!(text.lines().count() == 256, "Incomplete {mode} trials");
    Ok(text)
}

#[test]
#[ignore = "requires the pinned checkout and installed Mac driver"]
fn driver_modules() -> Result<()> {
    let h = Harness::load(&[])?;
    let reference = probe(&h, "reference")?;
    let installed = probe(&h, "installed")?;
    for (n, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(expected, actual, "Rewrite dispatch case {n}");
    }
    println!(
        "256 ARM32 and ARM64 queues, cache decisions, failures and publication outcomes matched"
    );
    Ok(())
}
