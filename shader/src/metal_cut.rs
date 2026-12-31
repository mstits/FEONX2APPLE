//! Split one Apple Metal library into the base and ordered side libraries.
//! Each entry has a self-contained bitcode module, public and private metadata,
//! and an OFFT tag locating all three. Preserve opaque tags and the list tail.
use anyhow::{Context, Result, bail, ensure};
use std::collections::{BTreeMap, BTreeSet};

fn bytes(src: &[u8], at: usize, len: usize) -> Result<&[u8]> {
    src.get(at..)
        .and_then(|s| s.get(..len))
        .context("an unreadable library (truncated section)")
}

fn u32_at(src: &[u8], at: usize) -> Result<usize> {
    Ok(u32::from_le_bytes(bytes(src, at, 4)?.try_into()?) as usize)
}

fn u64_at(src: &[u8], at: usize) -> Result<usize> {
    Ok(usize::try_from(u64::from_le_bytes(
        bytes(src, at, 8)?.try_into()?,
    ))?)
}

fn metadata(src: &[u8], at: &mut usize) -> Result<std::ops::Range<usize>> {
    let begin = *at;
    let size = u32_at(src, begin)?;
    bytes(src, begin + 4, size)?;
    *at += 4 + size;
    Ok(begin..*at)
}

struct Function<'a> {
    name: &'a str,
    entry: &'a [u8],
    relocations: Vec<usize>,
    public: &'a [u8],
    private: &'a [u8],
    code: &'a [u8],
}

fn function<'a>(
    entry: &'a [u8],
    public: &'a [u8],
    private: &'a [u8],
    code: &'a [u8],
) -> Result<Function<'a>> {
    let (mut name, mut offset, mut size) = (None, None, None);
    let mut relocations = Vec::new();
    let mut at = 4;
    loop {
        let tag = bytes(entry, at, 4).map_err(|_| anyhow::anyhow!("an unterminated tag list"))?;
        at += 4;
        if tag == b"ENDT" {
            break;
        }
        let len = usize::from(u16::from_le_bytes(bytes(entry, at, 2)?.try_into()?));
        at += 2;
        let data = bytes(entry, at, len)?;
        match tag {
            b"NAME" => name = Some(std::str::from_utf8(data)?.trim_end_matches('\0')),
            b"OFFT" => {
                ensure!(
                    len == 24,
                    "an unreadable library (unpack requires a buffer of 24 bytes)"
                );
                offset = Some(u64_at(data, 16)?);
                relocations.push(at);
            }
            b"MDSZ" => {
                ensure!(
                    len == 8,
                    "an unreadable library (unpack requires a buffer of 8 bytes)"
                );
                size = Some(u64_at(data, 0)?);
            }
            _ => {}
        }
        at += len;
    }
    let name = name.context("an unreadable library (b'NAME')")?;
    let offset = offset.context("an unreadable library (b'OFFT')")?;
    let size = size.context("an unreadable library (b'MDSZ')")?;
    Ok(Function {
        name,
        entry: &entry[..at],
        relocations,
        public,
        private,
        code: bytes(code, offset, size)?,
    })
}

struct Library<'a> {
    header: &'a [u8],
    extra: usize,
    tail: &'a [u8],
    functions: Vec<Function<'a>>,
}

impl<'a> Library<'a> {
    fn parse(src: &'a [u8]) -> Result<Self> {
        ensure!(
            src.starts_with(b"MTLB") && u64_at(src, 16)? == src.len(),
            "not a whole Metal library"
        );
        let first = u64_at(src, 24)?;
        let span = u64_at(src, 32)?;
        let public = u64_at(src, 40)?;
        let private = u64_at(src, 56)?;
        let code = u64_at(src, 72)?;
        ensure!(
            code.checked_add(u64_at(src, 80)?) == Some(src.len()),
            "its bitcode is not last"
        );
        ensure!(
            88 <= first && first <= public && public <= private && private <= code,
            "an unreadable library (invalid sections)"
        );
        let mut functions = Vec::new();
        let count = u32_at(src, first)?;
        let (mut p, mut q) = (public, private);
        let mut at = first + 4;
        for _ in 0..count {
            let entry = bytes(&src[..public], at, u32_at(src, at)?)?;
            let pub_meta = metadata(&src[..private], &mut p)?;
            let priv_meta = metadata(&src[..code], &mut q)?;
            functions.push(function(
                entry,
                &src[pub_meta],
                &src[priv_meta],
                &src[code..],
            )?);
            at += entry.len();
        }
        let extra = span
            .checked_sub(at - first - 4)
            .context("an unreadable library (short function section)")?;
        Ok(Self {
            header: &src[..first],
            extra,
            tail: src
                .get(at..public)
                .context("an unreadable library (function table)")?,
            functions,
        })
    }

    fn take(&self, members: &[&Function<'_>]) -> Result<Vec<u8>> {
        let mut out = self.header.to_vec();
        out.extend_from_slice(&u32::try_from(members.len())?.to_le_bytes());
        let (mut p, mut q, mut c) = (0usize, 0usize, 0usize);
        for f in members {
            let start = out.len();
            out.extend_from_slice(&(f.entry.len() as u32).to_le_bytes());
            out.extend_from_slice(&f.entry[4..]);
            for &fix in &f.relocations {
                for (i, value) in [p, q, c].into_iter().enumerate() {
                    let field = start + fix + i * 8;
                    out[field..field + 8].copy_from_slice(&(value as u64).to_le_bytes());
                }
            }
            p += f.public.len();
            q += f.private.len();
            c += f.code.len();
        }
        let first = self.header.len();
        let size = self
            .extra
            .checked_add(out.len() - first - 4)
            .context("an unreadable library (function size)")?;
        out.extend_from_slice(self.tail);
        let public = out.len();
        for f in members {
            out.extend_from_slice(f.public);
        }
        for f in members {
            out.extend_from_slice(f.private);
        }
        for f in members {
            out.extend_from_slice(f.code);
        }
        for (index, value) in [
            out.len(),
            first,
            size,
            public,
            p,
            public + p,
            q,
            public + p + q,
            c,
        ]
        .into_iter()
        .enumerate()
        {
            let field = 16 + index * 8;
            out[field..field + 8].copy_from_slice(&(value as u64).to_le_bytes());
        }
        Ok(out)
    }
}

/// Keep original function order within each output. Return the unclaimed
/// functions first, then one library per group (even if empty).
pub(crate) fn cut(lib: &[u8], groups: &[Vec<String>]) -> Result<Vec<Vec<u8>>> {
    let library = Library::parse(lib)?;
    let names: BTreeSet<_> = library.functions.iter().map(|f| f.name).collect();
    let mut assigned = BTreeMap::new();
    let mut duplicate = false;
    for (i, group) in groups.iter().enumerate() {
        for name in group {
            duplicate |= assigned
                .insert(name.as_str(), i + 1)
                .is_some_and(|j| j != i + 1);
        }
    }
    if let Some(missing) = assigned.keys().find(|n| !names.contains(**n)) {
        bail!("no function {missing}");
    }
    ensure!(!duplicate, "a function in two groups");
    let mut pieces = vec![Vec::new(); groups.len() + 1];
    for f in &library.functions {
        pieces[assigned.get(f.name).copied().unwrap_or(0)].push(f);
    }
    pieces.iter().map(|piece| library.take(piece)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_groups_and_rejected_sections() -> Result<()> {
        let mut lib = vec![0u8; 92];
        lib[..4].copy_from_slice(b"MTLB");
        for (at, value) in [(16, 92u64), (24, 88), (40, 92), (56, 92), (72, 92)] {
            lib[at..at + 8].copy_from_slice(&value.to_le_bytes());
        }
        assert_eq!(cut(&lib, &[vec![]])?, [lib.clone(), lib.clone()]);
        assert_eq!(
            cut(&lib, &[vec!["lost".into()]]).unwrap_err().to_string(),
            "no function lost"
        );
        for n in 0..lib.len() {
            assert!(cut(&lib[..n], &[]).is_err());
        }
        lib[88..].fill(255);
        assert!(cut(&lib, &[]).is_err());
        lib[72..80].fill(255);
        assert!(cut(&lib, &[]).is_err());
        Ok(())
    }
}
