//! Compare translator requests, raw instruction files, c1, and diagnostics
//! without starting the translator, compiling a title, or loading a profile.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import ast, contextlib, hashlib, io, json, os, random, struct, sys
from pathlib import Path
tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_ampere, dmsh_meshstage, dmsh_tess
installed = sys.argv[2] == 'installed'
if installed:
    from dmsh_abi import _feo_shader
    calls = 0
    original = _feo_shader.job
    def watched(record, *args):
        global calls
        calls += 1
        return original(record, *args)
    _feo_shader.job = watched
source = (tools / 'dmsh_build.py').read_text()
need = {'job_for', 'vertex_ab', 'tf_layout', 'unity_acescc_lut', 'early_fragment_tests',
        'early_killer', 'early_flag', 'kills_pixels', 'ps_omap'}
for node in ast.parse(source).body:
    if isinstance(node, ast.FunctionDef) and node.name in need:
        exec(compile(ast.Module([node], []), 'dmsh_build.py', 'exec'))

def feedback(ctl, n, ampere):
    if not ampere:
        b = (n // 3) % 4
        struct.pack_into('<H', ctl, 0x6dc + 2*b, 12 if n % 3 else 13)
        ctl[0x6e8+b] = 2
        struct.pack_into('BB', ctl, 0xdc + 128*b, 0x20, 0x3f)
        struct.pack_into('BB', ctl, 0x4dc + 128*b, 1, 2)
        return
    raw = n % 2
    buffers = (n // 2) % 4 + 1
    ctl[0x54], ctl[0xa7] = buffers, raw
    base = 0xd0
    struct.pack_into('<I', ctl, base, 1)
    pos = base + 4 + buffers * 4
    for b in range(buffers):
        struct.pack_into('<H', ctl, base + 4 + b * 2, 8 if raw else 12)
        ctl[base + 4 + 3 * buffers + b] = 2
        ctl[pos:pos+6] = bytes([0x9f,0x21,0,0,1,1] if raw else [0x3f,0x21,3,2,1,2])
        pos += 6
    struct.pack_into('<II', ctl, 0xc4, base, pos)
    error = (n // 4) % 8
    if error == 1: ctl[0xc8:0xcc] = b'\xff'*4
    if error == 2: ctl[base] = 2
    if error == 3: ctl[base + 4 + 2 * buffers] = 1
    if error == 4: ctl[pos-6] = 31
    if error == 5: ctl[base+4] += 1
    if error == 6: ctl[pos-1] = 0

def build(stage, ampere, n):
    ctl = bytearray(0x140 if ampere else 0x880)
    struct.pack_into('<II', ctl, 0, 0x98761234, 0xc9 if ampere else 1)
    start = 0 if ampere else 0x30
    code = bytearray(start + 0x80) + rng.randbytes(16 * (1 + n % 11))
    if stage == 'ps':
        if n % 13 == 0: code = bytearray(rng.randbytes(start + 4304))
        ctl[0x5b if ampere else 0x718] = n & 1
        struct.pack_into('<I', code, start, 0x8000 if n & 2 else 0)
        struct.pack_into('<II', code, start + 72, 0 if n & 4 else 0xf0012000, 2 if n & 8 else 0)
    elif stage in ('hs', 'ds'):
        vals = [[4,7,0x8e7a,0][n%4],[0x202,0x8e7b,0x8e7c,n][(n//3)%4],n%2,0x900+n%3]
        struct.pack_into('<4I', ctl, 0x58 if ampere else 0x738, *vals)
        if ampere: struct.pack_into('<4I', ctl, 0x68, *(n >> k & 1 for k in range(4)))
    elif stage in ('ts','ms'):
        ctl[0x56] = 6 if stage == 'ts' else 7
        payload = [0,1,16384,16385,32767,65535][n%6]
        struct.pack_into('<HHHBBHHIB', ctl, 0x58, 32+n, payload, 13*n, (n//2)%2,
                         n%4, (n*11)%257, (n*7)%500, len(code), 0x80 if n & 1 else 0)
        struct.pack_into('<3I', code, 4, n*0x1010101, n*1000, 30+n)
        code[0x35] = 0xf8
        code[0x36+n%16] = 0x3e
        if n % 7 == 1: struct.pack_into('<H', code, 0x80, 0xf984)
    elif stage in ('vs','gs'):
        if n % 5: feedback(ctl, n, ampere)
        if stage == 'vs' and not ampere and n % 2:
            code = bytearray(0x180)
            struct.pack_into('<I', code, 0, 0x12345678)
            struct.pack_into('<I', code, 0x30, 1)
            struct.pack_into('<Q', code, 0x88, 0xe30000000007000f)
            struct.pack_into('<I', code, 0xc0, 0x401)
            struct.pack_into('<6I', ctl, 0x748, 0x30, 0x70, 0, 0xc0, 0x70, 0)
            struct.pack_into('<II', ctl, 0x700, 0xa0, 0xc0)
            code[0xa0:0xc0] = rng.randbytes(32)
            if n % 8 == 1: ctl[0x748] = 0xff
            if n % 8 == 3: code[-1] = 1
            return bytes(0x38) + code + ctl
    elif stage == 'cs':
        if ampere:
            ctl[0xa9:0xbc] = rng.randbytes(19)
            struct.pack_into('<I', ctl, 0x68, n*256)
        elif n % 2:
            code = bytearray(0x100) + rng.randbytes(128)
            struct.pack_into('<I', code, 0, 0x12345679)
            if n % 6 == 1: code[0xff] = 0x80
    if ampere:
        struct.pack_into('<I', ctl, 0x38, len(code))
        if stage == 'ms': code += rng.randbytes(0x80)
        if n == 30: ctl[0x56] = 8
        if stage in ('vs','ps','hs','ds','gs') and n == 31: del ctl[0x48:]
    prefix = len(code)
    code += rng.randbytes((n%5)*64)
    struct.pack_into('<II', ctl, 0x40 if ampere else 0x700, prefix, len(code) + (9999 if n==0 else 0))
    return bytes(0x38) + code + ctl

rng = random.Random(8305)
root = Path('job space λ')
root.mkdir()
count = 0
for ampere in (False,True):
    for stage in ('vs','gs','ps','hs','ds','cs') + (('ts','ms') if ampere else ()):
        for n in range(224):
            count += 1
            key = f'{count:016x}'
            rec = bytes(build(stage,ampere,n))
            path = root / (key + '.bin')
            FACTS = {} if n%3 == 0 else {key: {} if n%3 == 1 else {
                'tex': {'5':'2D'}, 'local':[1,n,3], 'shared':2048, 'debug':False, 'fout':{'2':'uint'}}}
            if n == 8: FACTS[key]['c1'] = 'ff'
            for option, bit in (('XLATE_DEBUG',1), ('XLATE_REDUCED',2)):
                os.environ[option] = ('0','1','other','')[n//bit%4]
            window = io.StringIO()
            try:
                with contextlib.redirect_stdout(window):
                    job, constants = job_for(key, stage+'-fixture',rec,root)
                assert job['code'] == str(path)
                if stage == 'ms':
                    mesh = job['mesh_stage']
                    assert all(isinstance(pair,tuple) for pair in mesh['vertex'] + mesh['primitive'])
                result = [job, constants.hex(), hashlib.sha256(path.read_bytes()).hexdigest()]
                path.unlink()
            except (SystemExit,ValueError) as e:
                assert not path.exists()
                result = [type(e).__name__,str(e)]
            print(json.dumps([stage,ampere,n,window.getvalue(),result], sort_keys=True,separators=(',',':')))
if installed: assert calls == count == 3136, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let output = harness.command(dir.path(), TRIALS, mode)?.output()?;
    ensure!(
        output.status.success(),
        "{mode} shader jobs: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let rows = String::from_utf8(output.stdout)?;
    ensure!(
        rows.lines().count() == 3136,
        "Incomplete {mode} job comparison"
    );
    Ok(rows)
}

#[test]
#[ignore = "requires setup and pinned shader tools"]
fn job_plan() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-batch", "dm/gfx/tools/dmsh_build.py"),
    ])?;
    let expected = run(&harness, "reference")?;
    let actual = run(&harness, "installed")?;
    for (i, (reference, installed)) in expected.lines().zip(actual.lines()).enumerate() {
        ensure!(
            reference == installed,
            "Job {i}: {reference} != {installed}"
        );
    }
    println!("3136 synthetic Maxwell and Ampere jobs matched the pinned builder");
    Ok(())
}
