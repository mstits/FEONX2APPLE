//! Run both complete CLI rewriters on artificial guest modules. No title,
//! external patch profile, host launch or guest execution is involved.
mod support;
use anyhow::{Result, ensure};
use std::{fs, path::Path};
use support::Harness;

const FUNCTIONS: usize = 20;
const MODULES: usize = 10;
const HEADER: usize = 0x100;

// The ordinary CLI imports its sibling modules. Run from the selected tree
// with Python isolation and keep the rest of the environment empty.
const REWRITE: &str = r#"
from pathlib import Path
import hashlib, runpy, sys
root = Path(sys.argv[1])
mode = sys.argv[2]
tools = root / 'dm/tools'
sys.path.insert(0, str(tools))
seen = set()
def audit(event, args):
    if event == 'ctypes.dlopen' and args[0] == str(root / 'dm/mac/libfeo_module.dylib'):
        seen.add('module-load')
    if event == 'subprocess.Popen' and Path(args[0]).name == 'feo-pack':
        assert args[1][1] != 'module-load'
        assert Path(args[0]) == root / 'dm/mac/feo-pack'
        seen.add(args[1][1])
sys.addaudithook(audit)
sys.argv = [str(tools / 'patch_nso.py'), 'input.nso', mode, 'fixture']
runpy.run_path(sys.argv[0], run_name='__main__')
required = {'module-load','module-unwind','guest-order','guest-registers','changed-runs'}
if mode == 'installed':
    assert not required - seen, sorted(required - seen)
else:
    assert not seen, sorted(seen)
# The source manifests differ deliberately. Verify each against its own tree.
manifest = (Path(mode) / 'build_src.sha256').read_text().splitlines()
for name in ('patch_nso.py', 'nso_code.py'):
    digest = hashlib.sha256((tools / name).read_bytes()).hexdigest()
    assert f'{digest}  {name}' in manifest
"#;

fn words(dst: &mut [u8], start: usize, values: &[u32]) {
    for (i, value) in values.iter().enumerate() {
        let off = start + i * 4;
        dst[off..off + 4].copy_from_slice(&value.to_le_bytes());
    }
}

fn module(round: usize) -> Vec<u8> {
    let mut data = vec![0; HEADER + 0x4000];
    let (hdr, img) = data.split_at_mut(HEADER);
    hdr[..4].copy_from_slice(b"NSO0");
    hdr[0x40..0x50].fill((round + 1) as u8);
    for (i, (offset, size)) in [(0, 0x2000), (0x2000, 0x2000), (0x4000, 0)]
        .into_iter()
        .enumerate()
    {
        words(hdr, 0x10 + 16 * i, &[HEADER as u32 + offset, offset, size]);
        words(hdr, 0x60 + 4 * i, &[size]);
    }

    // MOD0, PC-relative unwind index, then a zR common information entry.
    words(img, 4, &[0x20]);
    img[0x20..0x24].copy_from_slice(b"MOD0");
    words(
        img,
        0x30,
        &[0x3000 - 0x20, 0x300c - 0x20 + 8 * FUNCTIONS as u32],
    );
    words(
        img,
        0x3000,
        &[0x3b031b01, 0x3200 - 0x3004, FUNCTIONS as u32],
    );
    words(img, 0x3200, &[16, 0]);
    img[0x3208..0x3211].copy_from_slice(&[1, b'z', b'R', 0, 4, 0x78, 0x1e, 1, 0x1b]);
    for i in 0..FUNCTIONS {
        let n = (round * FUNCTIONS + i) as u32;
        let pc = 0x100 + i * 0x80 + 4 * round;
        let fde = 0x3240 + i * 0x18;
        // Each function has its own ADD immediate and alternates between
        // reading X18 and writing W18. Exclusive load/store upgrades by
        // themselves must stay out of the rewriter's changed-word map.
        let add = if n.is_multiple_of(2) {
            0x91000240
        } else {
            0x11000012
        } | (n << 10);
        let code = [add, 0x885f7c41, 0x88047c43, 0xd65f03c0];
        words(img, pc, &code);
        words(
            img,
            0x300c + i * 8,
            &[(pc as u32).wrapping_sub(0x3000), (fde - 0x3000) as u32],
        );
        words(
            img,
            fde,
            &[
                16,
                (fde + 4 - 0x3200) as u32,
                (pc as u32).wrapping_sub((fde + 8) as u32),
                (code.len() * 4) as u32,
            ],
        );
    }
    data
}

fn rewrite(harness: &Harness, work: &Path, mode: &str, round: usize) -> Result<()> {
    let out = work.join(mode);
    fs::create_dir(&out)?;
    let mut cmd = harness.command(work, REWRITE, mode)?;
    let result = cmd
        .env(
            "DM_REWRITE_J",
            if round.is_multiple_of(2) { "1" } else { "2" },
        )
        .output()?;
    ensure!(
        result.status.success(),
        "Rewrite {round} ({mode}): {}\n{}",
        String::from_utf8_lossy(&result.stderr),
        String::from_utf8_lossy(&result.stdout)
    );

    let patched = fs::read(out.join("fixture.patched.bin"))?;
    let changes = fs::read_to_string(out.join("fixture.changed.tsv"))?;
    let mut expected = format!("# BUILD_ID\t{}\n", format!("{:02x}", round + 1).repeat(16));
    for i in 0..FUNCTIONS {
        let pc = 0x100 + i * 0x80 + 4 * round;
        ensure!(
            patched[pc + 4..pc + 8] == 0x885ffc41u32.to_le_bytes(),
            "Missing acquire at {pc:#x}"
        );
        ensure!(
            patched[pc + 8..pc + 12] == 0x8804fc43u32.to_le_bytes(),
            "Missing release at {pc:#x}"
        );
        expected.push_str(&format!("{pc:#x}\t0x4\n"));
    }
    ensure!(
        changes == expected,
        "Unexpected changed-word map in {mode}, module {round}: {changes}"
    );
    Ok(())
}

#[test]
#[ignore = "requires pinned checkout and installed Mac rewriter"]
fn rewrite_pipeline() -> Result<()> {
    let harness = Harness::load(&[
        (".feo-rewrite", "dm/tools/patch_nso.py"),
        (".feo-module", "dm/mac/libfeo_module.dylib"),
        (".feo-unwind", "dm/tools/nso_code.py"),
    ])?;
    for round in 0..MODULES {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let original = module(round);
        fs::write(root.join("input.nso"), &original)?;
        for mode in ["reference", "installed"] {
            rewrite(&harness, root, mode, round)?;
            ensure!(
                fs::read(root.join("input.nso"))? == original,
                "Changed input in {mode}"
            );
        }
        for suffix in [
            "patched.bin",
            "fixups.tsv",
            "gates.tsv",
            "sites.tsv",
            "cuts.tsv",
            "obs.tsv",
            "changed.tsv",
        ] {
            let file = format!("fixture.{suffix}");
            ensure!(
                fs::read(root.join("reference").join(&file))?
                    == fs::read(root.join("installed").join(&file))?,
                "Output differs in module {round}: {file}"
            );
        }
    }
    println!(
        "200 synthetic functions matched through the complete guest-module rewriting pipeline"
    );
    Ok(())
}
