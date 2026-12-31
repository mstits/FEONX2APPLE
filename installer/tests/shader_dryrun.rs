//! Compare complete shader dry runs without real shader input or developer tools.
mod support;
use anyhow::{Result, ensure};
use std::{fs, os::unix::fs::PermissionsExt, path::Path};
use support::Harness;

// Builtins only. PATH contains just the stand-ins. Validate stage arguments
// and propagate the synthetic program text to the next tool.
const MOCK: &str = r#"#!/bin/sh
set -eu
bad() { echo "ERROR bad invocation $*" >&2; exit 9; }
case "$1" in
--target-language)
    [ "$2 $3 $4" = 'Spirv --target-api Vulkan' ] || bad "$@"
    shift 4
    kind=graphics
    if [ "$1" = --compute ]; then kind=compute; shift; fi
    [ "$#" = 2 ] || bad "$@"
    read -r got index mode < "$1" || bad code
    [ "$kind" = "$got" ] || bad stage
    case "$mode" in
      1) printf 'pass\r\n  /path/one/tool: ErRoR %s /two/files/src:1  \n' "$index"; exit 1 ;;
      2) printf 'note\n   tail with /full/path/c   \r\n' >&2; exit 0 ;;
      3) : > "$2"; exit 0 ;;
    esac
    printf '%s %s\n' "$index" "$mode" > "$2" ;;
--msl)
    [ "$#" = 8 ] && [ "$2 $3 $4 $5 $7" = '--msl-version 30200 --msl-argument-buffers --msl-texture-buffer-native --output' ] || bad "$@"
    read -r index mode < "$6"
    case "$mode" in
      4) printf 'unhandled Exce'; printf 'ption at /a/dir/src:%s\nerror 2' "$index" >&2; exit 2 ;;
      5) printf 'hint\rerror: %160s ü\n' "$index"; exit 3 ;;
    esac
    printf '%s %s\n' "$index" "$mode" > "$8" ;;
-sdk)
    [ "$#" = 8 ] && [ "$2 $3 $4 $5 $7" = "macosx metal -c $MIN_FLAG -o" ] || bad "$@"
    read -r index mode < "$6"
    case "$mode" in
      6) printf 'fatal\n ü %s\n' "$index" >&2; exit 4 ;;
      7) printf 'info\n  error: /tmp/a/c.metal:8\r\n'; exit 5 ;;
    esac
    : > "$8" ;;
*) bad "$@" ;;
esac
"#;

fn fixtures(dir: &Path, start: u32, count: u32) -> Result<()> {
    fs::create_dir(dir)?;
    for n in 0..count.div_ceil(8) {
        let compute = n.is_multiple_of(2);
        let prefix = if compute { "cs_" } else { "vs_" };
        let mut data = b"ignored prefix".to_vec();
        for i in (start + n * 8)..(start + (n + 1) * 8).min(start + count) {
            let mut record = [0u8; 0x38];
            record[..8].copy_from_slice(b"BTCDBTCD");
            let size = if i.is_multiple_of(9) { u32::MAX } else { 8 };
            record[0x28..0x2c].copy_from_slice(&size.to_le_bytes());
            data.extend(record);
            if !compute {
                data.extend([0x41; 0x30]);
            }
            let kind = if compute { "compute" } else { "graphics" };
            data.extend(format!("{kind} {i} {}\n", i % 8).as_bytes());
            data.extend([0x34, 0x12, 0x76, 0x98]);
            data.extend(i.to_le_bytes());
            data.extend([0x55; 7]);
        }
        fs::write(dir.join(format!("{prefix}{n:02} ü's.bin")), &data)?;
        fs::write(dir.join(format!("zz{n:02}.bin")), &data)?;
    }
    fs::write(dir.join("ignored.BIN"), b"BTCDBTCD")?;
    fs::write(dir.join("empty.bin"), b"none")?;
    Ok(())
}

const RUN: &str = r#"
import os, sys
from pathlib import Path
root = Path(sys.argv[1])
args = sys.argv[3:]
if sys.argv[2] == 'installed' and os.getenv('DIRECT'):
    pack = str(root / 'dm/mac/feo-pack')
    os.execv(pack, [pack, 'shader-dryrun', *args])
script = str(root / 'dm/gfx/tools/dmsh_dryrun.py')
os.execv(sys.executable, [sys.executable, '-I', '-B', script, *args])
"#;

fn compare(h: &Harness, dir: &Path, j: &str, count: Option<usize>) -> Result<()> {
    let mk = fs::read_to_string(h.graphics_tools(false).join("../../mac/min_os.mk"))?;
    let minimum = mk
        .split_once("MACOS_MIN := ")
        .unwrap()
        .1
        .split_whitespace()
        .next()
        .unwrap();
    let mut expected = None;
    for mode in ["reference", "installed", "direct"] {
        let dest = tempfile::tempdir_in(dir)?;
        let dest = dest.path();
        let direct = mode == "direct";
        let mut cmd = h.command(dir, RUN, if direct { "installed" } else { mode })?;
        if direct {
            cmd.env("DIRECT", "1");
        }
        if !j.is_empty() {
            cmd.env("J", j);
        }
        let result = cmd
            .env("PATH", dir)
            .env("SPIRV_CROSS", dir.join("cross"))
            .env("MIN_FLAG", format!("-mmacosx-version-min={minimum}"))
            .arg("packages")
            .arg(dir.join("shader tools"))
            .arg(dest)
            .output()?;
        ensure!(
            result.status.success() == count.is_some_and(|n| n > 0),
            "{mode} status {}: {}",
            result.status,
            String::from_utf8_lossy(&result.stderr)
        );
        let path = dest.join("dryrun.json");
        ensure!(path.exists() == count.is_some(), "{mode} report presence");
        let bytes = if let Some(n) = count {
            let bytes = fs::read(path)?;
            let rows: Vec<[String; 4]> = serde_json::from_slice(&bytes)?;
            ensure!(
                rows.len() == n && rows.iter().all(|r| !r[3].contains("bad invocation")),
                "{mode} incomplete or invalid stages"
            );
            bytes
        } else {
            Vec::new()
        };
        let observed = (result.stdout, bytes);
        if let Some(want) = &expected {
            assert_eq!(&observed, want, "{mode} mismatched J={j}");
        } else {
            expected = Some(observed);
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires pinned engine and installed shader dry run"]
fn shader_dryrun() -> Result<()> {
    let h = Harness::load(&[(".feo-shader-dryrun", "dm/gfx/tools/dmsh_dryrun.py")])?;
    let work = tempfile::tempdir()?;
    let dir = work.path().canonicalize()?;
    for name in ["xcrun", "shader tools", "cross"] {
        let file = dir.join(name);
        fs::write(&file, MOCK)?;
        fs::set_permissions(file, fs::Permissions::from_mode(0o700))?;
    }
    let input = dir.join("packages");
    for (start, count, j) in [(0, 24, "1"), (24, 192, "3"), (216, 24, "")] {
        fixtures(&input, start, count)?;
        compare(&h, &dir, j, Some(count as usize))?;
        fs::remove_dir_all(&input)?;
    }
    fixtures(&input, 0, 0)?;
    compare(&h, &dir, "2", Some(0))?;
    fs::write(input.join("short.bin"), b"BTCDBTCD")?;
    compare(&h, &dir, "1", None)?;
    fs::remove_dir_all(&input)?;
    fixtures(&input, 0, 1)?;
    compare(&h, &dir, "0", None)?;
    println!(
        "240 distinct synthetic shaders, duplicate records, empty and malformed inputs and invalid concurrency matched"
    );
    Ok(())
}
