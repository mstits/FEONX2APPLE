// SPDX-License-Identifier: MIT
//! Compare startup policy, argument handling and diagnostics. Synthetic
//! callbacks stop the command at the build boundary before opening inputs.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import argparse, contextlib, io, json, os, sys
from pathlib import Path
from types import ModuleType, SimpleNamespace
from unittest.mock import patch

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
path = root / 'dm/gfx/tools/pso_offline.py'
sys.path.insert(0, str(path.parent))
import dmsh_abi as abi
source = compile(path.read_bytes(), str(path), 'exec')
calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack', args[0]
        assert args[1][1:] == ['pso-config'], args[1]
        calls.append('config')
sys.addaudithook(audit)

def ordinary(n):
    args = ['--msl', f'mock library {n}', '--work=temporary', '--out', 'results']
    if n & 1: args += ['--game', 'fixture']
    if not n & 1 or n & 2: args += ['--pairs', 'pairs A', '--pairs=β.tsv']
    if n & 2: args += ['--script-only', '--no-compute', '--script-only']
    if n & 4: args += ['--gpu=g18p,g17p', '--os-min', f'{24 + n%4}.0', '--platform', 'macos']
    if n & 8: args += ['--batch-size', str(n % 13), '--part-pipelines=' + str(n * 19)]
    if n & 16: args += ['--jobs', str(n % 9 - 2), '--base-jobs=+3', '--jobs=' + str(n % 11)]
    if n & 32: args += ['--depth=zero', '--prewarm-host', 'mock host', '--out=changed']
    if n & 64: args += ['--manifest=table 1', '--manifest', 'table 2', '--shader-map=one', '--shader-map=two']
    if n & 128: args += ['--work', 'tmp λ', '--gpu=--target', '--platform=ios', '--msl=folder=two']
    return args

# Keep argparse's precise Python-version-specific diagnostics, including
# abbreviated switches, negative limits and nonstandard integer forms.
def exceptional(n):
    cases = [
        ['--help'], ['--msl'], ['--unknown'], ['--platform=other'], ['--pairs'],
        ['--batch-size', '-1'], ['--part-pipelines=-3'], ['--jobs', '1.5'],
        ['--jobs=1_023'], ['--part-pipelines', '٠٠١'], ['--depth', 'bad'],
        ['--gpu', '-'], ['--gpu', '-unknown'], ['--script-only=1'], ['--p'],
        ['--plat', 'macos'], ['--no-c'], ['--batch-size='], ['--out='],
        ['--base-jobs', str(2**100)], ['--pairs=\udcfe'], ['--pairs='],
        ['--jobs', ' 24 '], ['--batch-size=-2', '--batch-size=0'],
    ]
    return ordinary(n) + cases[n % len(cases)]

def trial(n):
    # Exercise the direct-script startup separately. These cases always exit
    # during usage or validation, before the library view or scratch lease.
    direct = n >= 328
    argv = ordinary(n) if n < 256 else exceptional(n)
    if direct:
        argv = (['--help'], [], ['--msl=L','--work=W','--out=O'],
                ['--out=O','--work=W','--msl=L','--pairs=P','--batch-size=-3'])[n % 4]
    cpus = [None,0,1,2,3,4,6,8,10,12,14,16,24,32,48,128][n % 16]
    def sysconf(name):
        if n % 23 == 0: raise ValueError(name)
        if n % 29 == 0: raise OSError(name)
        return 16384 if name == 'SC_PAGE_SIZE' else ((n * 13 % 129) << 16) - (n % 3)
    # Shift the ABI bindings so a hard-coded function constant cannot pass.
    names = ['BORDER_FC','BLEND_ZERO_FC','BLEND_ROUND_FC','POOL_MARK_FC',
             'SPARSE_OFF_FC','SB_FITS_FC','GMEM_WIDE_FC','MWA_FC']
    values = {key: 7 * n + i for i,key in enumerate(names)}
    values['BLEND_FC_DYNAMIC'] = 0x80000000 + n
    module = ModuleType('__main__' if direct else 'pso_offline')
    module.__file__ = str(path)
    output, errors = io.StringIO(), io.StringIO()
    events, defaults = [], None
    calls.clear()
    # On ordinary inputs the Rust reader must supply the entire namespace.
    no_parser = (patch.object(argparse, 'ArgumentParser', side_effect=AssertionError('unexpected parser'))
                 if installed and n < 256 else contextlib.nullcontext())
    with patch.object(sys, 'path', sys.path.copy()), patch.object(sys, 'argv', [path.name, *argv]), \
         patch.object(os, 'cpu_count', lambda: cpus), patch.object(os, 'sysconf', sysconf), \
         patch.dict(abi.VALUES, values), contextlib.redirect_stdout(output), \
         contextlib.redirect_stderr(errors), no_parser:
        try:
            exec(source, vars(module))
            assert not direct
            p = module
            table = p.host_constants('ios', '27.0')
            assert table == p.HOST_CONSTANTS == p.host_constants('macos', None)
            table.clear()
            assert p.HOST_CONSTANTS and p.host_constants()
            defaults = [p.BATCH, p.MAX_FAILED, p.COMPUTE_BATCH, p.JOBS, p.BASE_JOBS,
                        p.PART_OBJECT_BYTES, p.PART_BYTES, p.ARCHIVE_MAX_BYTES, p.PART_PIPELINES,
                        list(p.HOST_CONSTANTS.items()), p.mwa_on('ios','26.6'),
                        p.rop_f16_for('ios'), p.rop_f16_for('macos')]
            if n % 13 == 0:
                p.BATCH, p.JOBS, p.BASE_JOBS = n + 1, 5, 7
            def load(name):
                events.append(('profile', name))
                def table(name):
                    events.append(('table', name))
                    return Path('mock') / name
                return SimpleNamespace(id='fixture', table=table, manifest=lambda: table('pre.tsv'),
                                       get=lambda *_: 'bad' if n % 37 == 0 else 'zero')
            def build(a, lib, out, work, scratch):
                events.append(('build', list(vars(a).items()), str(lib), str(out), str(work), scratch))
                return 71
            p.Scratch = lambda path: contextlib.nullcontext('mock lease')
            p.build = build
            with patch.dict(sys.modules, game=SimpleNamespace(load=load)), \
                 patch.object(p.shader_lib, 'view', lambda name: Path(name)):
                result = ('returned', p.main(None if n % 2 else argv))
        except SystemExit as e:
            result = ('exit', e.code)
    if installed: assert len(calls) == (1 if direct else 2), calls
    return [defaults, result, events, output.getvalue(), errors.getvalue()]

for n in range(352):
    print(json.dumps(trial(n), separators=(',',':')))
"#;

#[test]
#[ignore = "requires the pinned engine and installed offline Metal builder"]
fn pso_config() -> Result<()> {
    let harness = Harness::load(&[(".feo-pso", "dm/gfx/tools/pso_offline.py")])?;
    let work = tempfile::tempdir()?;
    let run = |mode| -> Result<String> {
        let output = harness.command(work.path(), TRIALS, mode)?.output()?;
        ensure!(
            output.status.success(),
            "{mode} Metal configuration failed after {} trials: {}",
            output.stdout.iter().filter(|&&b| b == b'\n').count(),
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let reference = run("reference")?;
    let installed = run("installed")?;
    assert_eq!(reference.lines().count(), 352);
    assert_eq!(installed.lines().count(), 352);
    for (i, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(expected, actual, "Metal configuration trial {i}");
    }
    println!("352 Metal configuration and CLI comparisons matched");
    Ok(())
}
