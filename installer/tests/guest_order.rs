//! Compile only the two exclusive-access passes. No guest module or
//! disassembler is needed. The same synthetic word stream goes through both.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import hashlib, json, random, re, struct, subprocess, sys
from pathlib import Path

root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
source = root / 'dm/tools/patch_nso.py'
text = source.read_text()
start = text.index('def _feo_guest_order(' if installed else 'def exclusive_order_sites(')
stop = text.index('def odd_sp_frames(', start)
passes = compile(text[start:stop], str(source), 'exec')
pack = root / 'dm/mac/feo-pack'
calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert Path(args[0]) == pack
        calls.append(args[1][1:])
sys.addaudithook(audit)

def branch(kind, delta):
    if kind < 2: return (0x14000000, 0x94000000)[kind] | (delta & 0x3ffffff)
    if kind < 5: return (0x54000000, 0x34000002, 0xb5000003)[kind-2] | ((delta & 0x7ffff) << 5)
    return (0x36000004, 0xb7000005)[kind-5] | ((delta & 0x3fff) << 5)

def trial(i):
    rng = random.Random(90083 + i)
    words = [rng.getrandbits(32) for _ in range(160 + i)]
    for size in range(4):
        for j, base in enumerate([0x085f7c00, 0x08007c00, 0x887f0000, 0x88200000]):
            w = base | size << 30 | rng.randrange(1024)
            pos = 8 + size * 8 + j * 2
            words[pos:pos+2] = [w, w | 0x8000]
    words[41:46] = [0x88a47c41, 0x48247c40, 0x885f0041, 0x88dffc41, 0x885f7c41]
    spans = [(0, 164), (184, 4 * (len(words) - 1))]
    for site in range(4):
        at = 64 + 12 * site
        width = ((i + site) % 4) << 30
        rt, rn, rv, ws = rng.sample([r for r in range(29) if r != 18], 4)
        frame = 29 if (i + site) & 4 else 31
        if site == 1:
            # A mismatched register or a writeback spill must not rewrite.
            rn = 18
        ld = width | 0x085f7c00 | rn << 5 | rt
        st = width | 0x08007c00 | ws << 16 | rn << 5 | rv
        if i & 1: ld |= 0x8000
        if i & 2: st |= 0x8000
        if i & 8: spill = 0x38000000 | rng.randrange(512) << 12
        else: spill = 0x39000000 | rng.randrange(4096) << 10
        spill |= width | frame << 5 | rt
        retry = 0x35ffffa0 | ws | ((i & 16) << 27)
        if site == 2:
            # Branch from either side to the first word (valid) or an
            # interior word (invalid), with all signed immediate widths.
            src = 2 if i & 32 else len(words) - 8
            words[src] = branch(i % 7, at + (i // 7) % 4 - src)
        if site == 3:
            bad = i % 8
            if bad == 0: spill ^= 1
            if bad == 1: st ^= 0x40000000
            if bad == 2: st ^= 32
            if bad == 3: retry ^= 32
            if bad == 4: ld |= 31
            if bad == 5: st |= 31 << 16
            if bad == 6: spill = 0x38000400 | frame << 5 | rt
            if bad == 7: spans[1:] = [(184, at * 4 + 12), (at * 4 + 12, spans[1][1])]
        words[at:at+4] = [ld, spill, st, retry]
    if i % 16 == 0: spans.insert(1, (168, 168))
    if i % 32 == 0: spans[0] = (1, 163)
    if i == 254: spans = []
    if i == 255: spans = [(0, 0)]
    img = bytearray(struct.pack(f'<{len(words)}I', *words))
    original = bytes(img)
    stats = {}
    def stat(name): stats[name] = stats.get(name, 0) + 1
    ns = dict(_FEO_PACK=pack, subprocess=subprocess, re=re, struct=struct, IMG=img,
              CODE_RANGES=spans, stats=stats, stat=stat)
    calls.clear()
    exec(passes, ns)
    assert calls == ([['guest-order', 'both']] if installed else [])
    extra = None
    if i % 8 == 0:
        extra = [ns['exclusive_order_sites'](original, spans),
                 ns['exclusive_swap_spill_sites'](original, spans)]
    print(json.dumps([i, hashlib.sha256(img).hexdigest(), sorted(ns['ORDERED']), stats, extra],
                     sort_keys=True))

for i in range(256): trial(i)
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let temp = tempfile::tempdir()?;
    let out = harness.command(temp.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} exclusive-access trials failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the installed Mac executable rewriter and pinned engine"]
fn guest_order() -> Result<()> {
    let harness = Harness::load(&[(".feo-rewrite", "dm/tools/patch_nso.py")])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 256 && installed.lines().count() == 256,
        "Incomplete exclusive-access comparisons"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Exclusive-access mismatch in trial {i}");
    }
    println!("256 ARM64 ordering and stack-spill rewrites matched the pinned CPU passes");
    Ok(())
}
