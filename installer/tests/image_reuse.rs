//! Differential seed persistence and fast-refresh checks on synthetic images.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const TRIALS: &str = r#"
import json, struct, sys
from pathlib import Path
root, installed = Path(sys.argv[1]), sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
calls = []
def audit(event, args):
    if event == 'subprocess.Popen':
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        assert args[1][1] == 'image-reuse'
        calls.append(1)
sys.addaudithook(audit)
d.say = lambda *args: None
head = struct.Struct('<8sQQQ')
entry = struct.Struct('<QQIHBB')
footer = struct.Struct('<8sIBBHQQQ24s')
image = Path('cache room') / 'image ü.img'
image.parent.mkdir()

def base(i):
    count = 36000 if i == 0 else 1 + i % 5
    names = bytearray()
    rows = bytearray(entry.pack(1, count, 0, 0, 0, 0))
    data = bytes([i]) * (1 + i % 19)
    for j in range(count):
        name = f'file{j:05}'.encode() + b'X'*(i%8)
        rows.extend(entry.pack(32+j*len(data), len(data), len(names), len(name), 1, i%2))
        names.extend(name)
    return head.pack(b'DMROMFS1', 32 + count*len(data), len(rows)+len(names), count+1) + data*count + rows + names

def trailer(raw, i):
    at = (len(raw)+16383) & ~16383
    sub = head.pack(b'DMROMFS1', 32, 24, 1) + entry.pack(1,0,0,0,0,0)
    chain = b'A' * (i%25)
    return raw.ljust(at, b'\0') + sub + footer.pack(b'DMMSLTR1',1,1+i%3,i%2,len(chain),len(raw),at,len(sub),chain)

def identity(path, *labels):
    try: return d._romfs_image_identity(path, *labels)
    except (ValueError, OSError): return None

for i in range(224):
    raw = base(i)
    packed = trailer(raw, i)
    fields = [f'a {i}+._-', ['','ä ²𐍈','slash/💻','a\tb\n','e\u0301'][i%5], i]
    image.write_bytes(packed if i%3 else raw)
    value = identity(image, *fields)
    assert value and d._seed_romfs_candidate_matches(image, value)
    # Changing only guest payload or adding/removing the shader archive
    # never invalidates the index stamp of a seed.
    changed = bytearray(raw if i%3 else packed)
    changed[32] ^= 1
    image.write_bytes(changed)
    assert identity(image, *fields) == value
    if i%7 == 0:
        image.write_bytes(raw[:-1]+b'Z')
        assert not d._seed_romfs_candidate_matches(image, value)
    cases = [raw[:i%32], b'!' + raw[1:], raw[:-1], raw+b'bad', packed[:-1],
             packed[:-64]+b'!' + packed[-63:], packed[:-1]+b'\xff',
             raw[:8]+struct.pack('<Q',2**64-1)+raw[16:]]
    image.write_bytes(cases[(i//4)%len(cases)])
    assert identity(image) is None
    print(json.dumps(value))

if installed:
    assert len(calls) == 4*224 + 32, len(calls)
    image.write_bytes(base(2))
    alias = Path('redirect')
    alias.symlink_to(image)
    assert identity(alias) is None
    parent = Path('redirect folder')
    parent.symlink_to(image.parent)
    assert identity(parent / image.name) is None
    assert identity(image.parent) is None
"#;

fn probe(harness: &Harness, mode: &str) -> Result<String> {
    let folder = tempfile::tempdir()?;
    let out = harness.command(folder.path(), TRIALS, mode)?.output()?;
    ensure!(
        out.status.success(),
        "{mode} seed image check failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

#[test]
#[ignore = "requires the pinned engine and installed Mac build driver"]
fn image_reuse() -> Result<()> {
    let harness = Harness::load(&[])?;
    let expected = probe(&harness, "reference")?;
    let actual = probe(&harness, "installed")?;
    ensure!(
        expected.lines().count() == 224 && actual.lines().count() == 224,
        "Incomplete seed checks"
    );
    for (i, (want, got)) in expected.lines().zip(actual.lines()).enumerate() {
        assert_eq!(want, got, "Mismatch in seed image {i}");
    }
    println!(
        "224 clear-image seed identities, trailer checks and fast-refresh decisions matched the pin"
    );
    Ok(())
}
