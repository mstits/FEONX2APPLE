//! Combine the registered profile's pipeline seeds with an alternate title's list.
use crate::metadata::regular;
use anyhow::{Result, bail, ensure};
use flate2::{Compression, bufread::GzDecoder, write::GzEncoder};
use std::{
    collections::HashSet,
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

// These optional text lists come from profiles. Bound both the stored bytes
// and the cumulative expansion across all members of a padded gzip stream.
const LIST_LIMIT: usize = 128 << 20;

fn append(reader: impl Read, bytes: &mut Vec<u8>, limit: usize) -> Result<()> {
    reader
        .take((limit - bytes.len()) as u64 + 1)
        .read_to_end(bytes)?;
    ensure!(bytes.len() <= limit, "Prewarm list exceeds {limit} bytes");
    Ok(())
}

fn decode(raw: Vec<u8>, limit: usize) -> Result<String> {
    if !raw.starts_with(&[0x1f, 0x8b]) {
        return Ok(String::from_utf8(raw)?);
    }
    // gzip.decompress accepts multiple members and zero padding between them.
    // A UTF-8 character can span two members, so decode the full byte stream.
    let mut rest = raw.as_slice();
    let mut bytes = Vec::new();
    while !rest.is_empty() {
        append(GzDecoder::new(&mut rest), &mut bytes, limit)?;
        while let Some(next) = rest.strip_prefix(&[0]) {
            rest = next;
        }
    }
    Ok(String::from_utf8(bytes)?)
}

pub(crate) fn read_text(path: &Path) -> Result<String> {
    let mut raw = Vec::new();
    append(regular(path)?, &mut raw, LIST_LIMIT)?;
    decode(raw, LIST_LIMIT)
}

fn read_list(path: &Path) -> Option<String> {
    match read_text(path) {
        Ok(text) => Some(text),
        Err(e) => {
            println!(
                "[RED] the prewarm list {} cannot be read, its rows are left out: {e:#}",
                path.display()
            );
            None
        }
    }
}

fn rows(text: &str) -> impl Iterator<Item = &str> {
    // str.splitlines boundaries. Empty rows, including those inside CRLF, are ignored.
    text.split([
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
    .filter(|r| !r.is_empty() && !r.starts_with('#'))
}

fn key(row: &str) -> &str {
    // Older render and mesh rows can omit the new zero-filled tail of the key.
    if row.starts_with("R\t") || row.starts_with("M\t") {
        row.trim_end_matches('0')
    } else {
        row
    }
}

fn merge(mut own: String, more: &str, title: &str) -> Option<String> {
    let mut seen: HashSet<_> = rows(&own).map(key).collect();
    let new: Vec<_> = rows(more).filter(|r| seen.insert(key(r))).collect();
    if new.is_empty() {
        return None;
    }
    if !own.is_empty() && !own.ends_with('\n') {
        own.push('\n');
    }
    own.push_str(&format!("# From the list of title {title}.\n"));
    for row in new {
        own.push_str(row);
        own.push('\n');
    }
    Some(own)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [own, more, title, dir] = args else {
        bail!("Expected profile list, title list, title ID and derived profile directory");
    };
    let title = title.to_str().unwrap_or_default();
    ensure!(
        title.len() == 16 && title.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid title ID"
    );
    let Some(more) = read_list(more) else {
        return Ok(());
    };
    let merged = if own.is_file()
        && let Some(text) = read_list(own)
    {
        let Some(merged) = merge(text, &more, &title.to_ascii_uppercase()) else {
            return Ok(()); // Preserve the existing copy byte for byte.
        };
        merged
    } else {
        more
    };

    ensure!(
        dir.symlink_metadata()?.is_dir(),
        "Invalid profile directory"
    );
    let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
    let mut gz = GzEncoder::new(&mut tmp, Compression::new(6));
    gz.write_all(merged.as_bytes())?;
    gz.finish()?;
    tmp.persist(dir.join("pso_manifest.tsv.gz"))?;
    // Retire a plain copy only after successfully publishing the preferred list.
    if let Err(e) = fs::remove_file(dir.join("pso_manifest.tsv"))
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn preserve_first_use_order_and_match_only_extensible_keys() {
        let own = "# profile\r\nR\tab00\r\nM\t-\tcd\nC\t13";
        let more = "# other\nR\tab\nC\t130\rM\t-\tcd0\x0cM\t-\tab\u{2028}R\tfe00\nR\tfe\n";
        assert_eq!(
            merge(own.into(), more, "A").unwrap(),
            format!("{own}\n# From the list of title A.\nC\t130\nM\t-\tab\nR\tfe00\n")
        );
        assert!(merge(own.into(), "# comment\nR\tab\nM\t-\tcd000", "A").is_none());
    }

    #[test]
    fn text_and_padded_gzip_members() -> Result<()> {
        let text = "# π\n";
        let mut bytes = Vec::new();
        for part in [&text.as_bytes()[..3], &text.as_bytes()[3..]] {
            let mut gz = GzEncoder::new(&mut bytes, Compression::fast());
            gz.write_all(part)?;
            gz.finish()?;
            bytes.extend_from_slice(&[0, 0]);
        }
        assert!(decode(bytes.clone(), text.len() - 1).is_err());
        assert_eq!(decode(bytes.clone(), text.len())?, text);
        assert_eq!(decode(text.as_bytes().to_vec(), LIST_LIMIT)?, text);
        bytes.truncate(bytes.len() - 3); // padding and one byte of the trailer
        assert!(decode(bytes, LIST_LIMIT).is_err());
        assert!(decode(vec![0xff], LIST_LIMIT).is_err());
        Ok(())
    }
}
