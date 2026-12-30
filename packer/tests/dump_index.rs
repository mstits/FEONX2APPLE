//! Discover extracted version and add-on folders using synthetic NPDM/NACP files.
use anyhow::{Result, ensure};
use serde_json::{Value, json};
use std::{fs, os::unix::fs::symlink, path::Path, process::Command};

const S1: u64 = 0x0100_AAAA_0000_0000;
const S2: u64 = 0x0400_BBBB_0000_0000;

fn version(src: &Path, id: u64, offset: u32) -> Result<()> {
    let mut bytes = vec![0; offset as usize];
    bytes[..4].copy_from_slice(b"META");
    bytes[0x20..0x24].copy_from_slice(b"ACI0"); // decoy in the header
    bytes[0x70..0x74].copy_from_slice(&offset.to_le_bytes());
    bytes[0x74] = 0x18;
    bytes.extend_from_slice(b"ACI0");
    bytes.resize(offset as usize + 0x10, 0);
    bytes.extend_from_slice(&id.to_le_bytes());
    fs::create_dir_all(src.join("exefs"))?;
    fs::create_dir_all(src.join("romfs"))?;
    fs::write(src.join("exefs/main.npdm"), bytes)?;
    Ok(())
}

fn control(dir: &Path, slot: usize, owner: u64, aoc: u64) -> Result<()> {
    let mut data = [0; 0x3080];
    data[slot * 0x300..][..5].copy_from_slice(b"Label");
    data[0x3070..0x3078].copy_from_slice(&aoc.to_le_bytes());
    data[0x3078..].copy_from_slice(&owner.to_le_bytes());
    fs::create_dir_all(dir)?;
    fs::write(dir.join("control.nacp"), data)?;
    Ok(())
}

fn scan(dir: &Path, input: &str, error: Option<&str>) -> Result<Value> {
    let result = Command::new(env!("CARGO_BIN_EXE_feo-pack"))
        .current_dir(dir)
        .args(["dump-scan", input])
        .output()?;
    let message = String::from_utf8_lossy(&result.stderr);
    if let Some(error) = error {
        ensure!(
            result.status.code() == Some(1)
                && result.stdout.is_empty()
                && !message.is_empty()
                && message.contains(error),
            "Expected {error:?}, got {result:?} {message}"
        );
        return Ok(Value::Null);
    }
    ensure!(result.status.success(), "{message}");
    Ok(serde_json::from_slice(&result.stdout)?)
}

#[test]
fn control_precedence_and_locale_slots_across_programs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("flat input");
    for i in 0..256_u64 {
        let is_s2 = i & 1 != 0;
        let app = (if is_s2 { S2 } else { S1 }) + i;
        let owner = S1 + ((i + 1) << 16);
        let explicit = if i & 2 != 0 { owner + 0x3000 } else { 0 };
        let aoc = if explicit != 0 {
            explicit
        } else {
            owner + 0x1000
        };
        let slot = (i >> 4) as usize;
        version(&root, app, 0x80 + (i as u32) * 37)?;
        let standard = root.join("control");
        let edition = standard.join("Acd_1");
        // The loose record loses when a directory supplies metadata. Only
        // S2 prefers the edition record. Localized names never identify DLC.
        let winner = if i & 4 == 0 {
            &root
        } else if is_s2 {
            &edition
        } else {
            &standard
        };
        if i & 4 != 0 {
            control(&root, slot, S1, S2)?;
            control(if is_s2 { &standard } else { &edition }, slot, S2, S1)?;
        }
        control(winner, slot, owner, explicit)?;
        let id = aoc + i + 1;
        let path = format!(
            "flat input/dlc/{id:016x}/{}romfs",
            if i & 8 == 0 { "" } else { "0/" }
        );
        fs::create_dir_all(tmp.path().join(&path))?;
        let index = scan(tmp.path(), "flat input", None)?;
        assert_eq!(index["app"], app);
        assert_eq!(index["base"], "flat input");
        assert_eq!(index["aoc_base"], aoc);
        assert_eq!(index["dlc"], json!([[id, path]]));
        fs::remove_dir_all(&root)?;
    }
    Ok(())
}

#[test]
fn split_edition_precedes_base_and_invalid_pairs_fall_back() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("dump");
    let second = root.join("game_switch2");
    version(&root.join("game_switch1"), S1, 0x80)?;
    version(&second, S2 + 17, 0xa0)?;
    version(&root.join("base"), S1 + 0x2000, 0x80)?;
    let index = scan(tmp.path(), "dump", None)?;
    assert_eq!(index["base"], "dump/game_switch1");
    assert_eq!(
        index["programs"],
        json!([
            [0, "dump/game_switch1", S1],
            [17, "dump/game_switch2", S2 + 17]
        ])
    );
    version(&second, S2, 0x80)?; // same program index as program zero
    let fallback = scan(tmp.path(), "dump", None)?;
    assert_eq!(fallback["programs"], json!([]));
    assert_eq!(fallback["app"], S1 + 0x2000);
    fs::write(second.join("exefs/main.npdm"), b"META")?;
    assert_eq!(scan(tmp.path(), "dump", None)?, fallback);
    fs::remove_dir_all(root.join("base"))?;
    scan(tmp.path(), "dump", Some("no base/exefs"))?;
    Ok(())
}

#[test]
fn newest_whole_update_supplies_code_and_partial_updates_supply_control() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("dump/updates");
    version(&root.join("9"), S1, 0x80)?;
    version(&root.join("10"), S2 + 2, 0x80)?;
    version(&root.join("preview"), S1, 0x80)?;
    control(&root.join("10"), 0, S1, S1 + 0x5000)?;
    // The newest update has no NPDM. Fall back to the selected app for
    // edition detection, and take each nonzero identity independently.
    control(&root.join("11/control"), 1, S2, S2 + 0x1000)?;
    control(&root.join("11/control/Acd_1"), 2, S1 + 0x2000, 0)?;
    let index = scan(tmp.path(), "dump", None)?;
    assert_eq!(index["app"], S2 + 2);
    assert!(index["base"].is_null());
    assert_eq!(index["aoc_base"], S1 + 0x5000);
    let mut updates = index["updates"].as_array().unwrap().clone();
    updates.sort_by_key(|row| row[0].as_u64());
    assert_eq!(
        updates,
        [
            json!([9, "dump/updates/9"]),
            json!([10, "dump/updates/10"]),
            json!([11, "dump/updates/11"])
        ]
    );
    fs::write(root.join("10/control.nacp"), [1; 0x307f])?;
    assert_eq!(scan(tmp.path(), "dump", None)?["aoc_base"], S1 + 0x3000);
    Ok(())
}

#[test]
fn dlc_id_limits_and_unique_romfs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("dump");
    version(&root.join("base"), S1 + 7, 0x80)?;
    let aoc = S1 + 0x1000;
    let dlc = root.join("dlc");
    for id in [aoc - 1, aoc, aoc + 2001] {
        let dir = dlc.join(format!("{id:016X}"));
        fs::create_dir_all(dir.join("romfs"))?;
        scan(tmp.path(), "dump", Some("is not a DLC of"))?;
        fs::remove_dir_all(dir)?;
    }
    for name in ["bad-title", "++0100AAAA00001002"] {
        let bad = dlc.join(name);
        fs::create_dir_all(bad.join("romfs"))?;
        scan(tmp.path(), "dump", Some("not a DLC title ID"))?;
        fs::remove_dir_all(bad)?;
    }
    let first = format!("dump/dlc/{:016X}", aoc + 1);
    let last = format!("dump/dlc/{:016X}", aoc + 2000);
    fs::create_dir_all(tmp.path().join(format!("{last}/romfs")))?;
    let dir = tmp.path().join(&first);
    fs::create_dir(&dir)?;
    scan(tmp.path(), "dump", Some("found 0"))?;
    for rom in ["romfs", "0/romfs", "1/romfs"] {
        fs::create_dir_all(dir.join(rom))?;
    }
    scan(tmp.path(), "dump", Some("found 2"))?;
    fs::remove_dir_all(dir.join("1"))?;
    let index = scan(tmp.path(), "dump", None)?;
    assert_eq!(
        index["dlc"],
        json!([
            [aoc + 1, format!("{first}/0/romfs")],
            [aoc + 2000, format!("{last}/romfs")]
        ])
    );
    // Hex spelling aliases resolve to the last directory in pathname order.
    // The first insertion still determines the title's place in the result.
    let alias = format!("dump/dlc/{:X}/romfs", aoc + 1);
    fs::create_dir_all(tmp.path().join(&alias))?;
    assert_eq!(
        scan(tmp.path(), "dump", None)?["dlc"],
        json!([[aoc + 1, alias], [aoc + 2000, format!("{last}/romfs")]])
    );
    Ok(())
}

#[test]
fn rejects_invalid_base_code_and_linked_inputs() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path().join("dump");
    let base = root.join("base");
    let code = base.join("exefs/main.npdm");
    version(&base, S1 + 0x800, 0x80)?;
    scan(tmp.path(), "dump", Some("not a base title ID"))?;
    fs::write(&code, b"META")?;
    scan(tmp.path(), "dump", Some("not an NPDM"))?;
    version(&base, S1, 0x80)?;
    fs::File::options().write(true).open(&code)?.set_len(0x97)?;
    scan(tmp.path(), "dump", Some("no ACI0 section"))?;
    fs::create_dir(root.join("updates"))?;
    fs::create_dir(root.join("dlc"))?;
    control(&base.join("control/Acd_1"), 0, S2, 0)?;
    version(&base, S2, 0x80)?;
    for link in [
        "base",
        "base/exefs/main.npdm",
        "base/control/Acd_1",
        "updates/1",
        "dlc/0400BBBB00001001",
    ] {
        let path = root.join(link);
        if !path.exists() {
            fs::create_dir_all(path.join("romfs"))?;
        }
        // The same tree with an ordinary directory or file must be valid.
        scan(tmp.path(), "dump", None)?;
        let outside = tmp.path().join("outside");
        fs::rename(&path, &outside)?;
        symlink(&outside, &path)?;
        scan(tmp.path(), "dump", Some(""))?;
        fs::remove_file(&path)?;
        fs::rename(&outside, &path)?;
    }
    Ok(())
}
