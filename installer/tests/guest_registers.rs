//! Compare register reads, kernel-facing operations and spin candidates in a
//! single scan. Only the rewriter's code-range pass runs, with generated words.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const SCAN: &str = r#"
import capstone, hashlib, json, random, re, struct, subprocess, sys
from capstone import Cs, CS_ARCH_ARM64, CS_MODE_ARM
from pathlib import Path

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
_FEO_PACK = root / 'dm/mac/feo-pack'
path = root / 'dm/tools/patch_nso.py'
source = path.read_text()
start = 'def _feo_guest_registers(' if installed else 'md_lite = Cs('
body = source[source.index(start):source.index('# Take the instruction table per function')]
code = compile(body, str(path), 'exec')
calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == _FEO_PACK and args[1][1] == 'guest-registers'
        calls.append(args[1][1])
sys.addaudithook(audit)

def fixture(i):
    rnd = random.Random(i ^ 0x524547)
    words = [0xd503201f, 0x91006240, 0x2a1203e0, 0xf9400242, 0xaa0a03f2,
             0x91006020, 0xffffffff, 0xaa1203e0, 0xd503201f]
    # Include system register and stack operations on every operand, even
    # where the primary classification overrides an x18 operand.
    for r in (0, 18, 31, i % 32):
        words += [base | r for base in (0xd53bd040, 0xd51bd040, 0xd53bd060,
                                         0xd53be020, 0xd53be040, 0xd53b0020)]
        words += [0xcb2063ff | (r << 16), 0xd4000001 | (rnd.randrange(65536) << 5)]
    # Candidate branches include same-target collisions, the 512-byte
    # boundary and a target immediately outside that window.
    for d in (1, 0, -1, -2, -127, -128, -129, -8192, -rnd.randint(1, 200)):
        words += [0x14000000 | (d & 0x3ffffff)]
        words += [base | ((d & 0x7ffff) << 5) for base in
                  (0x54000000, 0x54000010, 0x34000012, 0x35000012, 0xb4000012, 0xb5000012)]
        words += [base | ((d & 0x3fff) << 5) for base in (0x36000012, 0x37000012, 0xb6000012, 0xb7000012)]
    words.extend(rnd.getrandbits(32) for _ in range(13 + i * 2))
    rnd.shuffle(words)
    # Cross the old 16 KiB and 1 MiB boundaries and the new 256 KiB chunks.
    n = (4096,65536,262144,524288)[i-220] if i >= 220 else 512 + i * 8
    raw = bytearray(struct.pack('<' + 'I' * len(words), *words))
    raw.extend(struct.pack('<I', 0xd503201f) * (n - len(words)))
    raw += struct.pack('<IIII', 0xffffffff, 0xaa1203e0, 0x17ffffff, 0x91000240)
    for off in range(16384, len(raw)-8, 16384):
        struct.pack_into('<III', raw, off-4, 0x2a1203e0, 0xffffffff, 0xaa1203e0)
    if i % 4 == 0: return raw, [(0, len(raw))]
    split = 4 * rnd.randint(1, len(words)-6)
    struct.pack_into('<I', raw, split, 0xaa1203e0)
    return raw, [(0, 0), (0, split), (split+4, split+4), (split+4, len(raw))]

for i in range(224):
    raw, ranges = fixture(i)
    initial = bytes(raw)
    env = dict(globals(), IMG=raw, CODE_RANGES=ranges, WORKERS=1 if not installed else (1,2,4,12)[i%4])
    before = len(calls)
    exec(code, env)
    assert bytes(raw) == initial and len(calls) == before + int(installed)
    report = [sorted(env['x18']), list(env['kinds'].items()), list(env['spin_cand'].items())]
    if i % 32 == 0:
        assert env['x18_words'](0, len(raw)) == env['x18']
        assert env['find_x18_words']() == env['x18']
        assert env['x18_words'](8,8) == set()
    print(hashlib.sha256(json.dumps(report).encode()).hexdigest())

if installed:
    wheel = Path(capstone._cs._name).resolve()
    for lib, payload in [
        (Path.cwd() / 'untrusted', struct.pack('<II', 1, 0)),
        (wheel, struct.pack('<II', 9, 0)),
        (wheel, struct.pack('<IIII', 1, 1, 0, 32) + b'short'),
        (wheel, struct.pack('<IIII', 1, 1, 32, 16)),
        (wheel, struct.pack('<II', 1, 0) + b'extra'),
    ]:
        proc = subprocess.run([_FEO_PACK, 'guest-registers', lib], input=payload, capture_output=True)
        assert proc.returncode != 0 and not proc.stdout
"#;

fn trial(harness: &Harness, mode: &str) -> Result<String> {
    let work = tempfile::tempdir()?;
    let out = harness.command(work.path(), SCAN, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} guest scan failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned rewriter and installed Mac packer with Capstone"]
fn guest_registers() -> Result<()> {
    let harness = Harness::load(&[(".feo-rewrite", "dm/tools/patch_nso.py")])?;
    let reference = trial(&harness, "reference")?;
    let installed = trial(&harness, "installed")?;
    ensure!(
        reference.lines().count() == 224 && installed.lines().count() == 224,
        "Incomplete guest scans"
    );
    for (i, (a, b)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(a, b, "Guest scan mismatch in trial {i}");
    }
    println!(
        "224 guest register, system operation and short branch scans matched the pinned rewriter"
    );
    Ok(())
}
