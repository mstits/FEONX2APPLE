//! Compare control metadata, C1 views, feedback layouts and diagnostics
//! against the pinned Ampere helpers. No title or Metal compiler is needed.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import collections, hashlib, json, random, struct, sys
from pathlib import Path

tools = Path(sys.argv[1]) / 'dm/gfx/tools'
sys.path.insert(0, str(tools))
import dmsh_abi
assert 'dmsh_ampere' not in sys.modules
import dmsh_ampere as amp
assert Path(amp.__file__) == tools / 'dmsh_ampere.py'
assert (amp.CTL_MAGIC, amp.CTL_VERSION, amp.EARLY_FRAGMENT_TESTS, amp.STREAM_OUT_RAW) == (
        0x98761234, 0xc9, 0x5b, 0xa7)
installed = sys.argv[2] == 'installed'
if installed:
    calls = collections.Counter()
    def watch(name):
        original = getattr(dmsh_abi._feo_shader, name)
        def wrapper(*args):
            calls[name] += 1
            return original(*args)
        setattr(dmsh_abi._feo_shader, name, wrapper)
    for name in ('ampere', 'local', 'ampere_feedback'): watch(name)

rng = random.Random(30169)
def digest(value):
    return hashlib.sha256(json.dumps(value, separators=(',', ':')).encode()).hexdigest()

def outcome(fn, *args):
    try: value = fn(*args)
    except (struct.error, ValueError) as error:
        return type(error).__name__, str(error)
    if isinstance(value, (bytes, bytearray, memoryview)):
        return type(value).__name__, value.hex()
    return value

def headers(ctl, code):
    return [amp.is_nvn2(ctl), outcome(amp.code_len, ctl), outcome(amp.inst_len, ctl),
            outcome(amp.c1_segment, ctl, code), amp.compute_local_memory(ctl),
            amp.sph_local_memory(code), amp.early_fragment_tests(ctl)]

def metadata(i, view):
    ctl = bytearray(rng.randbytes(0x6c + i % 157))
    code = bytearray(rng.randbytes(16 + i % 113))
    magic, version = amp.CTL_MAGIC, amp.CTL_VERSION
    if i % 5 == 0: magic ^= 1 << (i % 32)
    if i % 5 == 1: version ^= 1 << (i % 32)
    struct.pack_into('<II', ctl, 0, magic, version)
    struct.pack_into('<I', ctl, 0x38, (0, 0xffffffff, len(code), rng.getrandbits(32))[i % 4])
    n = len(code)
    pair = [(0,n), (n,n), (n-1,n), (3,2), (1,n+1), (0,0), (1,0xffffffff), (2,i%n)][i % 8]
    struct.pack_into('<II', ctl, 0x40, *pair)
    ctl[0x5b] = (0, 1, 128, 255)[i % 4]
    if i % 11 == 0: struct.pack_into('<I', ctl, 0x68, 0)
    if i % 13 == 0: struct.pack_into('<III', code, 4, 0xffffffff, 0xff000000, i % 64)
    full = headers(view(ctl), view(code))
    short = headers(view(ctl[:i % 109]), view(code[:i % 17]))
    return full, short

def feedback(i, view, raw):
    # Layout 1 has parallel stride/stream/count arrays followed by one
    # attribute/start/width block for each output buffer.
    base = 0xcc + i % 37
    buffers = 1 + i % 4
    ctl = bytearray(base + 4 + buffers * 4)
    ctl[0x54] = buffers
    ctl[0xa7] = (1 + i % 255) if raw else 0
    struct.pack_into('<I', ctl, base, 1)
    offsets = []
    for b in range(buffers):
        count = 128 if (i+b) % 31 == 0 else rng.randrange(1, 17)
        attributes = bytes(rng.randrange(0x20, 0xa0 if raw else 0x40) for _ in range(count))
        starts = bytes(0 if raw else rng.randrange(4) for _ in range(count))
        widths = bytes(1 if raw else rng.randrange(1, 5-s) for s in starts)
        stride_pos = base + 4 + 2*b
        count_pos = base + 4 + 3*buffers + b
        struct.pack_into('<H', ctl, stride_pos, sum(widths)*4)
        ctl[count_pos] = count
        offsets.append((stride_pos, count_pos, len(ctl), count))
        ctl += attributes + starts + widths
    end = len(ctl)
    struct.pack_into('<II', ctl, 0xc4, base, end)
    ctl += rng.randbytes(i % 5)
    layout = amp.transform_feedback(view(ctl))
    assert len(layout) == 4 and sum(bool(row) for row in layout) == buffers
    assert all(list(row) == ['stride','outputs'] for row in layout if row)

    # Fail a chosen stream, including nonzero indices and conflicting faults
    # where the two layouts validate stride and component order differently.
    bad = bytearray(ctl)
    stride_pos, count_pos, a, count = offsets[(i//4) % buffers]
    case = (i//4) % 16
    if case == 0: struct.pack_into('<I', bad, 0xc4, 0xcb)
    if case == 1: struct.pack_into('<I', bad, 0xc8, 0xffffffff)
    if case == 2: struct.pack_into('<I', bad, 0xc8, base+3)
    if case == 3: struct.pack_into('<I', bad, base, 2)
    if case == 4: bad[0x54] = [0, 5, 255][i % 3]
    if case == 5: struct.pack_into('<I', bad, 0xc8, base+4+4*buffers-1)
    if case == 6: bad[count_pos-buffers] = rng.randrange(1,256)
    if case == 7: bad[count_pos] = (0,129,255)[i % 3]
    if case == 8: struct.pack_into('<I', bad, 0xc8, end-1)
    if case == 9: bad[stride_pos] ^= 1
    if case == 10: bad[a] = 0x1f
    if case == 11: bad[a] = 0xa0 if raw else 0x40
    if case == 12: bad[a+count] = 1 if raw else 4
    if case == 13: bad[a+2*count] = 0
    if case == 14: bad[a+2*count] = 5
    if case == 15: bad[a] = 0; bad[stride_pos] ^= 3
    diagnostic = outcome(amp.transform_feedback, view(bad))
    assert diagnostic[0] == 'ValueError'
    for start, limit in ((0, end), (base, 0), (base, base)):
        struct.pack_into('<II', bad, 0xc4, start, limit)
        assert amp.transform_feedback(view(bad)) is None
    assert amp.transform_feedback(view(ctl[:i % 0xcc])) is None
    return layout, diagnostic

for i in range(384):
    view = (bytes, bytearray, memoryview)[i % 3]
    print(digest(metadata(i, view)), digest(feedback(i, view, True)), digest(feedback(i, view, False)))
if installed:
    assert calls['ampere'] >= 384*6, calls
    assert calls['local'] == 384*2 and calls['ampere_feedback'] == 384*12, calls
"#;

fn run(harness: &Harness, mode: &str) -> Result<String> {
    let dir = tempfile::tempdir()?;
    let result = harness.command(dir.path(), TRIALS, mode)?.output()?;
    ensure!(
        result.status.success(),
        "{mode} Ampere control reader failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    let rows = String::from_utf8(result.stdout)?;
    ensure!(
        rows.lines().count() == 384,
        "Incomplete {mode} Ampere comparison"
    );
    Ok(rows)
}

#[test]
#[ignore = "requires setup and pinned shader tools"]
fn shader_ampere() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-shader", "dm/mac/libfeo_shader.dylib"),
        (".feo-shader-abi", "dm/gfx/tools/dmsh_abi.py"),
        (".feo-shader-ampere", "dm/gfx/tools/dmsh_ampere.py"),
    ])?;
    let reference = run(&harness, "reference")?;
    let installed = run(&harness, "installed")?;
    for (i, (expected, actual)) in reference.lines().zip(installed.lines()).enumerate() {
        assert_eq!(
            expected, actual,
            "Ampere case {i} (control, scalar, packed)"
        );
    }
    println!(
        "384 Ampere control, scalar and packed feedback trials each matched the pinned reader"
    );
    Ok(())
}
