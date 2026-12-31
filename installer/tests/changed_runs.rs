//! Compare the installed changed-map adapter with only the corresponding
//! function and writer from the pin. Never invoke a real module rewrite.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const PROBE: &str = r#"
import random, struct, subprocess, sys
from pathlib import Path

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
path = root / 'dm/tools/patch_nso.py'
script = path.read_text()
start = script.index('def _feo_changed_runs():' if installed else 'def changed_runs():')
stop = script.index("with open(P('obs.tsv'),", start)
code = compile(script[start:stop], str(path), 'exec')
_FEO_PACK = root / 'dm/mac/feo-pack'

calls = 0
def audit(event, args):
    global calls
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == _FEO_PACK and args[1][1] == 'changed-runs'
        calls += 1
sys.addaudithook(audit)

def P(ext):
    return Path('module β.part.' + ext)

for i in range(256):
    rng = random.Random(73000 + i)
    BUILD_ID = f'{i:032x}'
    TEXT_END = [0, 1, 2, 3, 4, 8, 16, 28, 4092, 4096, 4097, 4100,
                8192, 131068, 131072, 131100][i % 16]
    ORIG_TEXT = rng.randbytes(TEXT_END)
    IMG = bytearray(ORIG_TEXT)
    if i & 16:
        IMG.extend(rng.randbytes(17))
    count = TEXT_END // 4
    ORDERED, win_spans, spin_regions = set(), [], []
    if i & 32 and count:
        if i & 128:
            IMG[:TEXT_END] = rng.randbytes(TEXT_END)
        for j in range(min(count, 48)):
            at = 4 * rng.randrange(count)
            old = struct.unpack_from('<I', ORIG_TEXT, at)[0]
            if j % 3 != 0: ORDERED.add(at)
            value = old | 0x8000
            if j % 3 == 2: value ^= 1
            struct.pack_into('<I', IMG, at, value)
        if TEXT_END % 4: IMG[TEXT_END - 1] ^= 1
    if i & 64 and count:
        for j in range(6):
            lo = rng.randrange(count)
            n = min(count - lo, 1 + j)
            if j & 1:
                win_spans.extend([(4 * lo, 4 * (lo + n))] * 2)
            else:
                pre = min(j, n - 1)
                addr = 4 * (lo + pre)
                node = {'ins': range(n)}
                if pre: node['pre'] = pre
                spin_regions.append({'R': [addr], 'nodes': {addr: node}})
        for boundary in (4096, 131072):
            if TEXT_END > boundary + 4:
                win_spans.extend([(boundary, boundary + 8), (boundary - 8, boundary)])
    if i & 128 and not i & 32 and TEXT_END:
        IMG[0] ^= 1
        IMG[TEXT_END - 1] ^= 1
    P('patched.bin').write_bytes(IMG + b'padding after image')
    P('changed.tsv').write_bytes(b'old report')
    exec(code)
    actual = P('changed.tsv').read_bytes()
    assert actual.startswith(f'# BUILD_ID\t{BUILD_ID}\n'.encode())
    saved = Path(f'expected-{i}')
    if installed:
        assert calls == i + 1 and actual == saved.read_bytes(), i
    else:
        saved.write_bytes(actual)
assert calls == (256 if installed else 0)
"#;

#[test]
#[ignore = "requires the pinned engine and installed changed-word map writer"]
fn changed_runs() -> Result<()> {
    let harness = Harness::load(&[(".feo-rewrite", "dm/tools/patch_nso.py")])?;
    let work = tempfile::tempdir()?;
    for mode in ["reference", "installed"] {
        let out = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode} changed-word trials failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    println!("256 changed-word maps matched the pinned rewriter byte for byte");
    Ok(())
}
