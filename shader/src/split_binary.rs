//! Shared field readers, stage classification and control validation for NVN containers.
use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

pub(crate) const CTL: &[u8; 4] = &0x98761234_u32.to_le_bytes();
pub(crate) const GFX: &[u8; 4] = &0x12345678_u32.to_le_bytes();
pub(crate) const COMPUTE: &[u8; 4] = &0x12345679_u32.to_le_bytes();
pub(crate) const STAGES: [&str; 9] = ["vs", "hs", "ds", "gs", "ps", "cs", "rt", "ts", "ms"];

// Check each header, table or descriptor before accessing its fixed fields.
// Use wide arithmetic for diagnostics on invalid 64-bit relative pointers.
pub(crate) fn span(d: &[u8], at: u128, size: usize, source: &str) -> Result<usize> {
    ensure!(
        at.saturating_add(size as u128) <= d.len() as u128,
        "{source}: {size:#x} bytes at {at:#x} lie outside the {:#x} bytes there are",
        d.len()
    );
    Ok(at as usize)
}

pub(crate) fn word(d: &[u8], at: usize) -> usize {
    u32::from_le_bytes(d[at..at + 4].try_into().unwrap()) as usize
}

pub(crate) fn pointer(d: &[u8], at: usize) -> u128 {
    u64::from_le_bytes(d[at..at + 8].try_into().unwrap()) as u128
}

pub(crate) fn nvn2(ctl: &[u8]) -> bool {
    ctl.len() >= 0x48 && ctl.starts_with(CTL) && word(ctl, 4) == 0xc9
}

pub(crate) fn ctl_len(ctl: &[u8]) -> usize {
    if nvn2(ctl) {
        return 0x48;
    }
    match word(ctl, 0x20) {
        n @ 0x760..0x880 => n,
        _ => 0x880,
    }
}

/// The first word of the SPH is relative to its own start. NVN1 callers
/// skip the code header, while NVN2 graphics starts with the SPH itself.
pub(crate) fn sph(code: &[u8]) -> Option<&'static str> {
    let header = u32::from_le_bytes(code.first_chunk().copied()?);
    match header >> 10 & 15 {
        0 if header & 31 == 1 => Some("vs"),
        n @ 1..=5 => Some(STAGES[n as usize - 1]),
        _ => None,
    }
}

pub(crate) fn stage(ctl: &[u8], code: &[u8], headerless: bool) -> Option<&'static str> {
    if nvn2(ctl) {
        return match ctl.get(0x56) {
            Some(5) => Some("cs"),
            Some(6) => Some("ts"),
            Some(7) => Some("ms"),
            Some(8) => Some("rt"),
            _ => sph(code),
        };
    }
    if code.starts_with(GFX) {
        sph(code.get(0x30..)?)
    } else if code.starts_with(COMPUTE)
        || (headerless
            && ctl.len() >= 0x754
            && [0x748, 0x74c, 0x750].iter().all(|&at| word(ctl, at) != 0))
    {
        Some("cs")
    } else {
        None
    }
}

// RT records include a second code length and an embedded module. Validate
// this before applying the ordinary NVN2 control-length check.
pub(crate) fn check_rt(ctl: &[u8], code_len: usize, source: &str) -> Result<()> {
    ensure!(
        nvn2(ctl) && ctl.len() >= 0x68 && ctl[0x56] == 8,
        "{source}: bad NVN2 ray-tracing control section"
    );
    let (size, offset) = (word(ctl, 0x5c), word(ctl, 0x60));
    ensure!(
        word(ctl, 0x64) == code_len,
        "{source}: RT control +0x64 does not match the code area length"
    );
    ensure!(
        size > 0 && offset >= 0x68 && offset.is_multiple_of(8) && offset + size <= ctl.len(),
        "{source}: RT metadata range lies outside the control section"
    );
    crate::rt::parse_module(&ctl[offset..offset + size], code_len, None)
        .with_context(|| format!("{source}: invalid RT metadata"))?;
    Ok(())
}

#[derive(Clone, Copy)]
pub(crate) struct Sections {
    pub(crate) ctl: usize,
    pub(crate) nc: usize,
    pub(crate) code: usize,
    pub(crate) nk: usize,
}

impl Sections {
    pub(crate) fn row(self, suffix: String, st: &str) -> Value {
        json!([suffix, st, self.ctl, self.nc, self.code, self.nk])
    }

    pub(crate) fn check(self, d: &[u8], st: &str, source: &str) -> Result<()> {
        let section = |start: usize, size: usize| d.get(start..).and_then(|tail| tail.get(..size));
        let ctl =
            section(self.ctl, self.nc).with_context(|| format!("{source}: bad control section"))?;
        let code =
            section(self.code, self.nk).with_context(|| format!("{source}: bad code area"))?;
        ensure!(
            ctl.len() >= 0x24 && ctl.starts_with(CTL) && ctl.len() >= ctl_len(ctl),
            "{source}: bad control section"
        );
        if nvn2(ctl) {
            ensure!(
                word(ctl, 0x44) == code.len(),
                "{source}: control +0x44 does not match the code area length"
            );
        } else {
            ensure!(
                code.starts_with(GFX) == (st != "cs"),
                "{source}: code area header magic does not match the stage"
            );
            ensure!(
                word(ctl, 0x704) == code.len(),
                "{source}: control +0x704 does not match the code area length"
            );
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncated_offsets_cannot_wrap_around_to_the_header() {
        assert_eq!(span(&[0; 4], 4, 0, "end").unwrap(), 4);
        assert!(span(&[0; 4], u128::MAX, 1, "outside").is_err());
        let bad = Sections {
            ctl: usize::MAX,
            nc: 1,
            code: 0,
            nk: 0,
        };
        assert!(bad.check(&[], "cs", "truncated").is_err());
    }

    #[test]
    fn control_version_selects_sph_and_thread_group_rules() {
        let mut ctl = [0_u8; 0x880];
        ctl[..4].copy_from_slice(CTL);
        ctl[0x748..0x754].fill(1);
        let word = 0x61_u32.to_le_bytes();
        assert_eq!(stage(&ctl, &word, false), None);
        assert_eq!(stage(&ctl, &word, true), Some("cs"));
        ctl[4] = 0xc9;
        assert_eq!(stage(&ctl, &word, true), Some("vs"));
        ctl[0x56] = 7;
        assert_eq!(stage(&ctl, &word, false), Some("ms"));
    }
}
