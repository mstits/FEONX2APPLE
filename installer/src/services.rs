//! The service dispatcher walks __DATA,swsf as an array of two-pointer
//! sf_service_ent records. Ordinary text symbol checks miss these statics.
use anyhow::{Context, Result, ensure};
use std::{collections::HashSet, path::Path, process::Command};

pub(crate) const REGISTRATIONS: &[&str] = &[
    "feo_bt_service",
    "feo_btm_service",
    "feo_hid_service",
    "feo_irs_service",
];

pub(crate) fn validate(host: &Path) -> Result<()> {
    // Sort by address and retain private symbols for the pinned C audio service.
    let nm = Command::new("/usr/bin/nm").arg("-mnU").arg(host).output()?;
    ensure!(nm.status.success(), "Cannot inspect host service table");
    check(std::str::from_utf8(&nm.stdout)?)
        .with_context(|| format!("Invalid service table in {}", host.display()))
}

fn check(symbols: &str) -> Result<()> {
    let mut expected: HashSet<_> = REGISTRATIONS.iter().copied().collect();
    expected.insert("sf_service_sf_audren");
    let mut previous = None;
    for (address, entry) in symbols
        .lines()
        .filter_map(|line| line.split_once(" (__DATA,swsf) "))
    {
        let address = u64::from_str_radix(address.trim(), 16)?;
        ensure!(
            address.is_multiple_of(8)
                && previous.is_none_or(|prev| address.checked_sub(prev) == Some(16)),
            "Misaligned or noncontiguous service entry at {address:#x}"
        );
        previous = Some(address);
        let name = match entry {
            "non-external _sf_service_sf_audren" => "sf_service_sf_audren",
            _ => entry
                .strip_prefix("external _")
                .context("Expected a strong Rust service")?,
        };
        ensure!(
            expected.remove(name),
            "Unexpected or duplicate service {name}"
        );
    }
    ensure!(expected.is_empty(), "Missing service entries {expected:?}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linked_service_layout() {
        let table = "100004008 (__DATA,swsf) non-external _sf_service_sf_audren
100004018 (__DATA,swsf) external _feo_hid_service
100004028 (__DATA,swsf) external _feo_bt_service
100004038 (__DATA,swsf) external _feo_btm_service
100004048 (__DATA,swsf) external _feo_irs_service";
        check(table).unwrap();
        for (from, to) in [
            ("4018", "401c"),
            ("4048", "4050"),
            ("feo_btm_service", "feo_bt_service"),
            ("external _feo_hid", "weak external _feo_hid"),
            ("(__DATA,swsf)", "(__DATA,__data)"),
        ] {
            assert!(check(&table.replacen(from, to, 1)).is_err(), "{from}");
        }
    }
}
