//! Select NUP control records without decoding the game or loading entire
//! icons into memory. The metadata offsets are absolute in either TOC layout.
use super::{Source, Table, Worker, exists, hex, identity, wide, word};
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::Write,
    os::unix::fs::{FileExt, OpenOptionsExt},
    path::Path,
};
use tempfile::NamedTempFile;

const NACP_SIZE: usize = 0x4000;
const SHIFTED: &str = "its meta block uses type numbers one too low (upstream nup PR #20). Reading each record one type up";
const MARKED: &str = "its meta block has a shift marker, but its NACP or icon uses SPEC §5 numbering. The block is read as it is";

// Each subrange is checked against its enclosing block before it is read.
#[derive(Clone, Copy)]
struct Record<'a> {
    file: &'a File,
    offset: u64,
    len: usize,
}
impl<'a> Record<'a> {
    fn take(&mut self, len: usize) -> Option<Self> {
        let part = Self { len, ..*self };
        self.len = self.len.checked_sub(len)?;
        self.offset += len as u64;
        Some(part)
    }

    fn read(self, dst: &mut [u8]) -> Result<()> {
        ensure!(dst.len() <= self.len, "Truncated NUP control record");
        self.file.read_exact_at(dst, self.offset)?;
        Ok(())
    }

    fn image(self) -> Result<bool> {
        let mut signature = [0; 12];
        self.read(&mut signature[..self.len.min(12)])?;
        Ok(image(&signature))
    }

    fn write(mut self, out: &mut impl Write) -> Result<()> {
        let mut buf = vec![0; self.len.min(256 << 10)];
        while self.len > 0 {
            let n = self.len.min(buf.len());
            self.take(n).unwrap().read(&mut buf[..n])?;
            out.write_all(&buf[..n])?;
        }
        Ok(())
    }

    // Localized records use a byte-length tag then a little-endian u32 size.
    // Keep the first entry per tag, even if its image is empty.
    fn localized(mut self) -> Result<Option<Self>> {
        let (mut first, mut english, mut us) = (None, None, None);
        while self.len > 0 {
            let mut count = [0];
            self.take(1).unwrap().read(&mut count)?;
            let n = count[0] as usize;
            let Some(header) = self.take(n + 4) else {
                break;
            };
            let mut bytes = [0; 259];
            header.read(&mut bytes[..n + 4])?;
            let size = word(&bytes, n) as usize;
            let data = self.take(size.min(self.len)).unwrap();
            first.get_or_insert(data);
            if bytes[..n].eq_ignore_ascii_case(b"en-US") {
                us.get_or_insert(data);
            } else if bytes[..n].eq_ignore_ascii_case(b"en") {
                english.get_or_insert(data);
            }
        }
        Ok([us, english, first]
            .into_iter()
            .flatten()
            .find(|r| r.len > 0))
    }
}

fn image(bytes: &[u8]) -> bool {
    bytes.starts_with(b"\xff\xd8")
        || bytes.starts_with(b"\x89PNG")
        || (bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP"))
}

fn nacp_like(bytes: &[u8]) -> bool {
    if bytes.len() != NACP_SIZE || image(bytes) {
        return false;
    }
    // A title can start with META. Only an actual ACI0 identifies an NPDM.
    !bytes.starts_with(b"META") || super::scan::program_id(bytes).is_err()
}

fn grouped(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, digit) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(digit);
    }
    out
}

#[derive(Default)]
struct Metadata<'a> {
    nacp: Option<Vec<u8>>,
    icon: Option<Record<'a>>,
    display: Option<Record<'a>>,
    localized: Option<Record<'a>>,
    warnings: Vec<String>,
    shifted: bool,
}

impl<'a> Metadata<'a> {
    fn read(t: &Table<'a>, p: &[u8; 64], path: &Path, index: usize) -> Result<Self> {
        Self::visit(t, p, path, index, |_, _| {})
    }

    fn visit(
        t: &Table<'a>,
        p: &[u8; 64],
        path: &Path,
        index: usize,
        mut visit: impl FnMut(usize, Record<'a>),
    ) -> Result<Self> {
        let mut block = Record {
            file: &t.source.file,
            offset: wide(p, 32),
            len: word(p, 40) as usize,
        };
        let mut records = [None; 11];
        while let Some(header) = block.take(8) {
            let mut bytes = [0; 8];
            header.read(&mut bytes)?;
            let tag = u16::from_le_bytes([bytes[0], bytes[1]]) as usize;
            let payload = block.take(word(&bytes, 4) as usize).with_context(|| {
                format!(
                    "{}: package {index}: meta record {tag:#x} runs past its block",
                    path.display()
                )
            })?;
            visit(tag, payload);
            if let Some(slot) = records.get_mut(tag) {
                slot.get_or_insert(payload);
            }
        }
        // Some writers numbered all fields starting at zero. Actual control
        // data and image signatures take priority over the weaker markers.
        let marker = records[0].is_some() || records[7].is_some_and(|r| r.len != 32);
        let mut candidates = [None, None];
        for (candidate, record) in candidates.iter_mut().zip(&records[1..=2]) {
            if let Some(r) = record.filter(|r| r.len == NACP_SIZE) {
                let mut bytes = vec![0; NACP_SIZE];
                r.read(&mut bytes)?;
                *candidate = Some(bytes);
            }
        }
        let [low, spec] = candidates
            .each_ref()
            .map(|v| v.as_deref().is_some_and(nacp_like));
        let shifted = if low != spec {
            low
        } else {
            let low = records[2].map(Record::image).transpose()?.unwrap_or(false);
            let spec = records[3].map(Record::image).transpose()?.unwrap_or(false);
            if low != spec { low } else { marker }
        };
        let shift = usize::from(shifted);
        let mut warnings = vec![];
        if shifted {
            warnings.push(SHIFTED.to_owned());
        } else if marker {
            warnings.push(MARKED.to_owned());
        }
        let mut nacp = candidates[1 - shift].take();
        if nacp.is_none() {
            if let Some(r) = records[2 - shift] {
                warnings.push(format!(
                    "its NACP record is {} bytes, not 16,384 (0x4000): it is not a NACP, left out",
                    grouped(r.len)
                ));
            }
            if let Some(extent) = t.file(word(p, 8), b"control.nacp")?
                && extent.size == NACP_SIZE as u64
            {
                let mut data = Vec::with_capacity(NACP_SIZE);
                Worker::new().copy(&extent, &mut data)?;
                if nacp_like(&data) {
                    nacp = Some(data);
                }
            }
        }
        Ok(Self {
            nacp,
            icon: records[3 - shift],
            display: records[4 - shift],
            localized: records[10 - shift],
            warnings,
            shifted,
        })
    }

    fn choose_icon(&self) -> Result<Option<Record<'a>>> {
        if let Some(icon) = self.icon.filter(|x| x.len != 0) {
            return Ok(Some(icon));
        }
        Ok(self.localized.map(Record::localized).transpose()?.flatten())
    }
}

// For explicit Package.meta() inspection preserve unknown tags and their
// insertion order. Frame the reply with one JSON line of (tag,length) pairs
// and diagnostics, then stream each payload from this same descriptor.
pub(super) fn inspect(
    t: &Table<'_>,
    path: &Path,
    index: usize,
    out: &mut impl Write,
) -> Result<()> {
    let p = t.packages.get(index).context("Invalid package number")?;
    let mut seen = std::collections::HashSet::new();
    let mut records = Vec::new();
    let mut meta = Metadata::visit(t, p, path, index, |tag, r| {
        if seen.insert(tag) {
            records.push((tag, r));
        }
    })?;
    records.retain_mut(|(tag, record)| {
        *tag += usize::from(meta.shifted);
        if *tag == 2 {
            if record.len != NACP_SIZE {
                return false;
            }
            meta.nacp = None;
        }
        true
    });
    let mut sizes: Vec<_> = records.iter().map(|(tag, r)| (*tag, r.len)).collect();
    if let Some(loose) = &meta.nacp {
        sizes.push((2, loose.len()));
    }
    serde_json::to_writer(&mut *out, &(sizes, meta.warnings))?;
    writeln!(out)?;
    for (_, record) in records {
        record.write(out)?;
    }
    if let Some(loose) = meta.nacp {
        out.write_all(&loose)?;
    }
    Ok(())
}

pub(super) fn version_data(
    t: &Table<'_>,
    p: &[u8; 64],
    path: &Path,
    index: usize,
) -> Result<(Option<Vec<u8>>, Vec<u8>)> {
    let metadata = Metadata::read(t, p, path, index)?;
    let mut display = Vec::new();
    // A display label can have at most 15 bytes plus a leading 'v'.
    // Do not read an oversized record, even if its prefix looks valid.
    if let Some(record) = metadata.display.filter(|r| r.len <= 16) {
        display.resize(record.len, 0);
        record.read(&mut display)?;
    }
    Ok((metadata.nacp, display))
}

fn publish(out: &Path, nacp: Option<&[u8]>, icon: Option<Record<'_>>) -> Result<()> {
    let lock = File::options()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(out)?;
    lock.try_lock().context("Another NUP build is active")?;

    // Validate both destinations and finish both temporary files before
    // replacing either. An absent record removes stale output from older runs.
    let mut staged = vec![];
    for name in ["control.nacp", "icon.jpg"] {
        let path = out.join(name);
        let old = exists(&path)?;
        if old {
            identity(&path)?;
        }
        let file = match (name, nacp, icon) {
            ("control.nacp", Some(bytes), _) => {
                let mut file = NamedTempFile::new_in(out)?;
                file.write_all(bytes)?;
                Some(file)
            }
            ("icon.jpg", _, Some(record)) => {
                let mut file = NamedTempFile::new_in(out)?;
                record.write(file.as_file_mut())?;
                Some(file)
            }
            _ => None,
        };
        staged.push((path, old, file));
    }
    for (path, old, file) in staged {
        if let Some(file) = file {
            if old {
                file.persist(path)?;
            } else {
                file.persist_noclobber(path)?;
            }
        } else if old {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

pub(super) fn run(out: &Path, args: &[OsString]) -> Result<()> {
    ensure!(
        args.len() <= 12 && args.len().is_multiple_of(4),
        "Invalid control arguments"
    );
    let mut roles = BTreeMap::new();
    let mut sources = BTreeMap::new();
    let mut total = 0;
    for arg in args.as_chunks::<4>().0 {
        let role = arg[0].to_str().context("Invalid control role")?;
        let path = Path::new(&arg[1]);
        let index = arg[2]
            .to_str()
            .context("Invalid package number")?
            .parse::<usize>()?;
        ensure!(
            matches!(role, "selected" | "fallback" | "base")
                && roles.insert(role, (path, index)).is_none(),
            "Unknown or duplicate control role"
        );
        if let std::collections::btree_map::Entry::Vacant(entry) = sources.entry(path) {
            let source = Source::open(path)?;
            total += source.toc.len();
            ensure!(total <= 768 << 20, "Combined NUP indexes too large");
            entry.insert(source);
        }
        ensure!(
            arg[3] == OsStr::new(&hex(&sources[path].sha)),
            "Package index changed since selection"
        );
    }
    ensure!(roles.contains_key("selected"), "Missing selected package");
    let mut report = BTreeMap::new();
    let mut read = |role| -> Result<Metadata<'_>> {
        let Some(&(path, index)) = roles.get(role) else {
            return Ok(Metadata::default());
        };
        let table = sources[path].table()?;
        let p = table
            .packages
            .get(index)
            .context("Invalid package number")?;
        let mut data = Metadata::read(&table, p, path, index)?;
        report.insert(role, std::mem::take(&mut data.warnings));
        Ok(data)
    };

    // Standalone metadata fills individual missing records. The base game
    // supplies only a missing icon, never its own version or language data.
    let fallback = read("fallback")?;
    let mut selected = read("selected")?;
    selected.icon = selected.icon.or(fallback.icon);
    selected.localized = selected.localized.or(fallback.localized);
    let nacp = selected.nacp.as_deref().or(fallback.nacp.as_deref());
    let mut icon = selected.choose_icon()?;
    if icon.is_none() {
        icon = read("base")?.choose_icon()?;
    }
    publish(out, nacp, icon)?;
    println!("{}", serde_json::to_string(&report)?);
    Ok(())
}
