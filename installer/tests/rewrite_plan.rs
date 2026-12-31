//! Compare the rewrite job budget and completion contract with the pinned tool.
//! The new ARM64 contract additionally requires the changed-word map.
mod support;
use anyhow::{Result, ensure};
use support::Harness;

const CASES: &str = r#"
import json, os, sys
from pathlib import Path
from unittest.mock import patch
root, installed = Path(sys.argv[1]), sys.argv[2]=='installed'
sys.path.insert(0, str(root/'scripts'))
import build_ipa_from_nsp as d
for i in range(240):
    count, cores = (i % 11 + 1), (1,2,4,6,8,10,12,14,16,24,32,48,64)[i%13]
    actual = max(2, cores)
    explicit = None if i%3 else 1+i%27
    arm32 = bool(i&1)
    manifest = bool(i&2)
    names = ['main']+[f'module-{j}' for j in range(1,count)]
    expected = [min(count,actual), explicit or max(1,min(actual,2*actual//count))]
    tree = Path(str(i))
    tree.mkdir()
    ext = ['bin','tr.bin','tr.idx','fixups.tsv'] if arm32 else ['patched.bin','fixups.tsv','gates.tsv']
    for j,name in enumerate(names):
        for k,field in enumerate(ext):
            if (i+3*j+k)%13: (tree/f'{name}.{field}').touch()
        if not arm32: (tree/f'{name}.changed.tsv').touch()
    if i&4: (tree/'nro.tsv').touch()
    if installed:
        with patch.object(d.os,'cpu_count',return_value=cores):
            values = d._feo_rewrite_plan(tree, names, manifest, arm32, explicit)
        assert values[:2] == expected
        result = values[2]
        if not arm32:
            scratch = tree/'main.changed.tsv'
            scratch.unlink()
            assert 'main.changed.tsv' in d.missing_rewrite_outputs(tree,names,manifest)
            scratch.symlink_to('main.fixups.tsv')
            assert 'main.changed.tsv' in d.missing_rewrite_outputs(tree,names,manifest)
    else:
        result = d.missing_rewrite_outputs(tree,names,manifest,arm32=arm32)
    print(json.dumps([i,result]))
"#;
#[test]
#[ignore = "requires the pinned checkout and installed executable coordinator"]
fn rewrite_plan() -> Result<()> {
    let harness = Harness::load(&[])?;
    let run = |mode: &str| -> Result<Vec<u8>> {
        let tmp = tempfile::tempdir()?;
        let out = harness.command(tmp.path(), CASES, mode)?.output()?;
        ensure!(
            out.status.success(),
            "{mode}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        ensure!(
            out.stdout.iter().filter(|&&b| b == b'\n').count() == 240,
            "Incomplete {mode} trial"
        );
        Ok(out.stdout)
    };
    ensure!(
        run("reference")? == run("installed")?,
        "Rewrite output contract changed"
    );
    println!(
        "240 worker budgets and rewrite output inventories matched. Missing or linked ARM64 maps invalidate reuse."
    );
    Ok(())
}
