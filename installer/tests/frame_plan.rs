//! Compare only the stack-frame planner and its edits on generated AArch64
//! words. No module loading or guest execution is involved.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import capstone, ctypes, hashlib, json, random, re, struct, sys
from pathlib import Path

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
script = root / 'dm/tools/patch_nso.py'
source = script.read_text()
start = source.index('def odd_sp_frames(')
code = compile(source[start:source.index('def trinity_completer_sites(', start)], str(script), 'exec')
md = capstone.Cs(capstone.CS_ARCH_ARM64, capstone.CS_MODE_ARM)
md.detail = True
seen = set()
def audit(event, args):
    assert event != 'subprocess.Popen', 'frame planning must stay in process'
    if event == 'ctypes.dlsym': seen.add(args[1])
sys.addaudithook(audit)
if installed:
    _feo_ctypes = ctypes
    _feo_module = ctypes.CDLL(str(root / 'dm/mac/libfeo_module.dylib'))
    # The installed pass must not ask the Python decoder to walk the image.
    def forbidden(*args): raise AssertionError('unexpected Python decoding')
    md.disasm = forbidden

SUB, ADD, NOP = 0xd10003ff, 0x910003ff, 0xd503201f
def frame(n, *body):
    return [SUB | n << 10, *body, ADD | n << 10]

def trial(i):
    rng = random.Random(0x5350 + i)
    size = rng.randrange(1, 4096) | 1
    words = [NOP]
    # Across all rounds every 12-bit size occurs, including aligned frames
    # and the 15 cases that require rounding into the shifted form.
    for n in range(i * 16, i * 16 + 16):
        words.extend(frame(n, 0x94000002, 0xd4000521))
    words.extend(frame(size, *([NOP] * (62 + i % 4))))
    words.extend(frame(size, *([NOP] * rng.randrange(9))))
    # Wrong closing amount, a shifted sub, a nested frame, then one random
    # word at a time (including undecodable instructions).
    words.extend([SUB | size << 10, ADD | (size ^ 1) << 10, SUB | (1 << 22) | size << 10, ADD | size << 10])
    words.extend(frame(size, *frame((size % 4094) + 1)))
    for w in (0xd65f03c0, 0x14000002, 0x54000020, 0xb5000041, 0xd63f0000,
              0xd61f0000, 0x910003e1, 0x910043ff, 0xa9bf7bfd, 0xf84087e0,
              0xf87f6be1, 0xf85f83e1, 0xf94003fd, 0xa9407bfd, 0xffffffff):
        words.extend(frame(size, w))
    for _ in range(8): words.extend(frame(size, rng.getrandbits(32)))
    # Generate accesses ending exactly at, just beyond, and inside a frame.
    # Vary signed, unscaled, narrow, scalar, vector, and pair transfers.
    for op, width in ((0x390003e0,1),(0x398003e0,1),(0x794003e0,2),(0x798003e0,2),
                      (0xb98003e0,4),(0xb90003e0,4),(0xf94003e0,8),(0xfd0003e0,8),
                      (0x3dc003e0,16),(0x7d4003e0,2),(0xbd4003e0,4)):
        slot = (i * 7 + width) % 90
        n = (slot + 1) * width + (i % 3 - 1)
        words.extend(frame(n, op | slot << 10 | rng.randrange(32)))
    for op in (0x384003e0,0x380003e0,0x388003e0,0x784003e0,0x780003e0,0x788003e0,0xb88003e0):
        words.extend(frame(7, op | ((i % 12 - 2) & 511) << 12))
    for op in (0xa90007e0, 0x294007e0, 0xad0007e0, 0x6d4007e0):
        words.extend(frame(31 + i % 40, op | ((i % 8 - 1) & 127) << 15))
    # Conditional input spans, excluded bodies and duplicate spans exercise
    # stable ordering. A dense run forces the output buffer to grow.
    split = 4 * len(words)
    words.extend(frame(27, NOP))
    words.extend(frame(31, 0xf90003e1))
    if i % 9 == 0: words += frame(7) * 70
    spans = [(i % 4, split + 4), (split + 4, 4 * len(words))]
    if i % 7 == 0: spans += [(0, 0), (split, split + 12)]
    if i % 13 == 0: spans.append((4, 16))
    if i == 113: spans = []
    if i == 167: spans = [(1, 2), (3, 3)]
    img = bytearray(struct.pack(f'<{len(words)}I', *words))
    original = bytes(img)
    stats = []
    env = dict(globals(), IMG=img, CODE_RANGES=spans, stat=stats.append)
    exec(code, env)
    found = env['odd_sp_frames'](original, spans, md)
    assert stats == ['sp_frame'] * len(found)
    # Rust must have released its exported buffer before the image grows.
    img.extend(b'!')
    adjusted = [env['sp_adjust'](op, n) for op in (SUB, ADD)
                for n in (i * 16, i * 16 + 15, 4096, 0xfff000)]
    for invalid in (4097, 0xfffffe, 0x1000000):
        try: env['sp_adjust'](SUB, invalid)
        except AssertionError: pass
        else: raise AssertionError('unexpected immediate')
    print(json.dumps([i, found, adjusted, hashlib.sha256(img).hexdigest()]))

for i in range(256): trial(i)
if installed: assert {'feo_frame_plan', 'feo_sp_adjust'} <= seen
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} frame trials failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the installed Mac rewriter and pinned Capstone"]
fn frame_plan() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-rewrite", "dm/tools/patch_nso.py"),
        (".feo-module", "dm/mac/libfeo_module.dylib"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete frame comparisons"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "ARM64 frame mismatch in trial {i}");
    }
    println!("256 ARM64 stack-frame plans and edits matched the pinned rewriter");
    Ok(())
}
