//! Compare asynchronous progress and no-follow folder accounting, including
//! incomplete siblings and stale images from previous runs.
mod support;
use anyhow::{Result, ensure};

const PROBE: &str = r#"
from pathlib import Path
import json,sys
root = Path(sys.argv[1])
installed = sys.argv[2] == 'installed'
sys.path.insert(0, str(root/'scripts'))
import build_ipa_from_nsp as d
assert Path(d.__file__) == root / 'scripts/build_ipa_from_nsp.py'
def audit(event, args):
    if event in ('subprocess.Popen','socket.connect'): raise AssertionError(event)
sys.addaudithook(audit)
if installed:
    calls = []
    plan = d._driver_plan
    def trace(stage, **kw):
        assert stage == 'main'
        calls.append(kw['op'])
        return plan(stage, **kw)
    d._driver_plan = trace
for i in range(256):
    base = Path('sample ü') / str(i)
    absent = d.tree_size(base)
    assert absent == (0,0)
    siblings = [11, 2, 23, 7][:i%5]
    paths = [base/'RomFS.img', *(base/d.pack_nup.PROGRAMS/f'{n}.img' for n in sorted(siblings))]
    progress = d.romfs_progress(base, dict.fromkeys(siblings))
    assert progress() is None
    for j, path in enumerate(paths):
        path.parent.mkdir(exist_ok=True, parents=True)
        path.write_bytes(bytes(100 + i + j))
    assert progress() is None
    active = i%len(paths)
    for j in range(active,len(paths)):
        paths[j].with_suffix('.img.part').write_bytes(bytes(i+j))
        if i%2: break
    current = progress()
    children = base/'files'/'nested'
    children.mkdir(parents=True)
    (children/'payload').write_bytes(bytes(11*i))
    (children/'loop').symlink_to('..')
    (children/'missing').symlink_to('absent')
    (children/'file').symlink_to('payload')
    if i%3: (base/'alias').hardlink_to(children/'payload')
    print(json.dumps([i, current, d.tree_size(base), d.tree_size(children), d.tree_size(children/'loop')]))
if installed:
    assert calls == ['tree','progress','progress','progress','tree','tree','tree']*256
"#;

#[test]
#[ignore = "requires the installed Mac driver and packer module"]
fn driver_measurements() -> Result<()> {
    let harness = support::Harness::load(&[(".feo-module", "dm/mac/libfeo_module.dylib")])?;
    let probe = |mode| -> Result<String> {
        let work = tempfile::tempdir()?;
        let result = harness.command(work.path(), PROBE, mode)?.output()?;
        ensure!(
            result.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&result.stderr)
        );
        let trace = String::from_utf8(result.stdout)?;
        ensure!(
            trace.lines().count() == 256,
            "Incomplete {mode} measurements"
        );
        Ok(trace)
    };
    let reference = probe("reference")?;
    let staged = probe("installed")?;
    for (index, (want, got)) in reference.lines().zip(staged.lines()).enumerate() {
        assert_eq!(want, got, "Measurement case {index}");
    }
    println!("256 synthetic image polls and no-follow tree measurements matched");
    Ok(())
}
