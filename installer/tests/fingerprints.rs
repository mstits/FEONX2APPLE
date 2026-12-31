//! Compare complete build cache keys against the pinned driver. Reuse one
//! temporary filesystem so both processes see identical stat timestamps.
mod support;
use anyhow::{Result, ensure};
use std::{fs, os::unix::fs::symlink, path::Path};
use support::Harness;

const SIZES: [usize; 16] = [
    0,
    1,
    31,
    63,
    64,
    65,
    255,
    4095,
    4096,
    4097,
    65535,
    65536,
    65537,
    (1 << 20) - 1,
    1 << 20,
    (1 << 20) + 1,
];

fn fixtures(work: &Path) -> Result<()> {
    let tools = work.join("tools");
    fs::create_dir(&tools)?;
    for i in 0..257_u16 {
        fs::write(tools.join(format!("{i}.bin")), i.to_le_bytes())?;
    }
    for (i, size) in SIZES.into_iter().enumerate() {
        let folder = work.join(i.to_string());
        for name in ["a", "a.d", "empty"] {
            fs::create_dir_all(folder.join(name))?;
        }
        let data = vec![i as u8; size];
        fs::write(folder.join("a/shared.bin"), &data)?;
        fs::write(folder.join("a.d/shared.bin"), [255, 0, i as u8])?;
        fs::write(folder.join("a/.hidden"), b"hidden")?;
        fs::write(folder.join("text ü\t\n.txt"), format!("line {i}\r\n"))?;
        symlink("a/shared.bin", folder.join("link"))?;
        symlink("a", folder.join("dirlink"))?;
        symlink("no file", folder.join("broken"))?;
        let guest = work.join("guest").join(i.to_string());
        fs::create_dir_all(&guest)?;
        fs::write(guest.join("shared.bin"), data)?;
        fs::write(guest.join("empty"), [])?;
    }
    Ok(())
}

const PROBE: &str = r#"
import json, subprocess, sys
from pathlib import Path
from unittest.mock import patch

root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root / 'scripts'))
import build_ipa_from_nsp as driver
assert Path(driver.__file__) == root / 'scripts/build_ipa_from_nsp.py'
image = Path('virtual tree.img')
if not installed:
    driver.romfs_image.pack('guest', image)

calls, requests = [], []
if installed:
    plan = driver._driver_plan
    def trace(stage, **facts):
        if stage == 'fingerprint': requests.append(facts)
        return plan(stage, **facts)
    driver._driver_plan = trace
def audit(event, args):
    if event == 'subprocess.Popen' and args[1][1:2] == ['fingerprints']:
        assert installed and Path(args[0]) == root / 'dm/mac/feo-pack'
        calls.append(args[1][1])
sys.addaudithook(audit)

def trial(label, *items, env=None):
    calls.clear()
    requests.clear()
    result = driver.fingerprint(*items, env=env)
    assert not calls, (label, calls)
    if installed:
        assert len(requests) == 1 and requests[0]['op'] == 'items', label
        # Also exercise the standalone command on the identical normalized inputs.
        check = subprocess.run([root / 'dm/mac/feo-pack', 'fingerprints'], text=True,
                               input=json.dumps(requests[0]['items']), capture_output=True, check=True)
        assert check.stdout.strip() == result and calls == ['fingerprints'], label
    assert len(result) == 64 and all(c in '0123456789abcdef' for c in result)
    print(index, label, result)
    return result

# Keep stdout and stderr even on nonzero exit. Tool probes also drop Target.
version = ['/bin/sh', '-c', '''printf 'Tool %s\r\nTarget: mac\r\nInstalledDir: first\r\n' "$VERSION"
printf ' Target: keep\nInstalledDir: second\nBuild: %s\nTarget: host' "$VERSION" >&2
exit 3''']

class Interrupted:
    def __enter__(self): return self
    def __exit__(self, *args): pass
    def read(self, n):
        if hasattr(self, 'partial'): raise OSError('interrupted input')
        self.partial = True
        return b'prefix'

for index in range(int(sys.argv[3])):
    folder = Path(str(index))
    first, second = folder / 'a/shared.bin', folder / 'a.d/shared.bin'
    paths = [second, first, folder / 'text ü\t\n.txt', first]
    absent = folder / 'missing'
    virtual = driver.rfs.Path(image / folder)
    members = [virtual / 'shared.bin', virtual / 'empty', virtual / 'missing']
    # Python repr is part of the persistent key for every untagged object.
    trial('options', index, None, False, ('toolchain', index), ['files', index],
          {'stage': "quote'\x00\n", 'args': [folder, index + 0.25]})
    trial('order', ('files', paths), ('files', []), ('files', paths[::-1]))
    trial('iterator', ('files', (str(p) for p in paths)), '', ('files', [absent]))
    trial('links', ('files', [folder / 'link', folder / 'broken', folder / 'dirlink']))
    trial('tree', ('tree', folder), ('tree', absent), ('tree', first))
    trial('stat', ('stat', folder), ('stat', folder / 'empty'), ('stat', absent))
    # Cross the parallel reader threshold with nonlexical ordering and holes.
    size = (31,32,33,47,48,63,64,65,95,96,127,128,129,255,256,257)[index]
    tools = [Path('tools') / f'{(j*19+index)%263}.bin' for j in range(size)]
    trial('shader', driver.translator_key(first), ('files', tools), ('stat', folder), index)
    trial('mixed', ('files', paths + members), ('tree', folder), ('stat', virtual))
    trial('virtual', ('files', members), ('tree', virtual), ('stat', image))
    trial('virtual-missing', ('tree', virtual / 'missing'), ('files', [virtual]))
    settings = {'VERSION': f'{index}.0'}
    cmd = trial('cmd', ('cmd', version), env=settings)
    tool = trial('tool', ('tool', version), env=settings)
    assert cmd != tool
    trial('missing-command', index, ('tool', [absent]), ('cmd', [absent]))
    trial('combined', ('tool', version), ('files', [first]), ('cmd', version), env=settings)
    missing = trial('unreadable', ('files', [absent / first.name]), index)
    with patch.object(driver.rfs, 'open', side_effect=lambda *args: Interrupted()):
        failed = trial('partial', ('files', [first]), index)
        assert missing == failed
"#;

#[test]
#[ignore = "requires the pinned engine and installed Mac build driver"]
fn fingerprints() -> Result<()> {
    let harness = Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let work = tempfile::tempdir()?;
    fixtures(work.path())?;
    let probe = |mode: &str| -> Result<String> {
        let output = harness
            .command(work.path(), PROBE, mode)?
            .arg(SIZES.len().to_string())
            .output()?;
        ensure!(
            output.status.success(),
            "{mode} fingerprint check failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(String::from_utf8(output.stdout)?)
    };
    let expected = probe("reference")?;
    let actual = probe("installed")?;
    assert_eq!(expected.lines().count(), SIZES.len() * 16);
    assert_eq!(actual.lines().count(), expected.lines().count());
    for (want, got) in expected.lines().zip(actual.lines()) {
        assert_eq!(want, got, "Mac fingerprint differs from pinned driver");
    }
    println!(
        "256 stage keys matched for local and virtual files, metadata, options and tool versions"
    );
    Ok(())
}
