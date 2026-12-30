//! Match the host's profile search order for an app's Resources and MacOS folders.
use anyhow::{Context, Result, ensure};
use std::{
    fs,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

#[path = "../../native/profile.rs"]
mod parser;

pub fn validate(res: &Path, id: &str) -> Result<()> {
    let mac = res
        .parent()
        .context("Missing Contents folder")?
        .join("MacOS");
    for dir in [res.join("dm"), mac.clone(), mac.join("dm"), res.to_owned()] {
        for name in ["game_profile.tsv", "profile.tsv"] {
            let path = dir.join(name);
            let file = match fs::OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
                .open(&path)
            {
                Ok(file) => file,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e).with_context(|| format!("Reading {}", path.display())),
            };
            ensure!(
                file.metadata()?.is_file(),
                "Expected a regular profile file"
            );
            let mut text = Vec::new();
            file.take((16 << 20) + 1).read_to_end(&mut text)?;
            let title = parser::primary_title(&mut text).map_err(|line| {
                anyhow::anyhow!("Invalid profile {} near line {line}", path.display())
            })?;
            // Secondary programs and derived game profiles can use different IDs.
            // Only the base program's title_id identifies the save namespace.
            ensure!(
                title.eq_ignore_ascii_case(id.as_bytes()),
                "Profile and app title IDs differ"
            );
            return Ok(());
        }
    }
    anyhow::bail!("Missing game profile. Rebuild this app before playing.")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn section(index: u32, title: u64) -> String {
        format!(
            "[program {index}]\nid\t0123456789ABCDEF\ntitle_id\t{title:016x}\n\
                 name\tfixture\nprogram_id\t0xabcd\nmodules\tmain sdk\n"
        )
    }

    #[test]
    fn validate_all_programs_but_match_only_base_title() {
        let tmp = tempfile::tempdir().unwrap();
        let res = tmp.path().join("Resources");
        fs::create_dir_all(res.join("dm")).unwrap();
        let file = res.join("game_profile.tsv");
        assert!(validate(&res, "0100000000000000").is_err());
        for i in 1..=200 {
            let title = 0x01ac_0000_0000_0000 + u64::from(i);
            let id = format!("{title:016X}");
            let primary = section(0, title);
            let other = section(i, title + 1);
            fs::write(&file, format!("{other}{primary}")).unwrap();
            validate(&res, &id).unwrap();
            assert!(validate(&res, &format!("{:016X}", title + 1)).is_err());
            fs::write(&file, format!("{primary}{other}fps_max\tnonsense\n")).unwrap();
            assert!(validate(&res, &id).is_err());
        }
    }

    #[test]
    fn module_profile_has_priority_and_cannot_be_a_symlink() {
        let tmp = tempfile::tempdir().unwrap();
        let res = tmp.path().join("Resources");
        fs::create_dir_all(res.join("dm")).unwrap();
        let fallback = res.join("game_profile.tsv");
        let preferred = res.join("dm/profile.tsv");
        fs::write(&fallback, section(0, 1)).unwrap();
        std::os::unix::fs::symlink(&fallback, &preferred).unwrap();
        assert!(validate(&res, "0000000000000001").is_err());
        fs::remove_file(&preferred).unwrap();
        fs::write(&preferred, section(0, 2)).unwrap();
        validate(&res, "0000000000000002").unwrap();
        assert!(validate(&res, "0000000000000001").is_err());
    }
}
