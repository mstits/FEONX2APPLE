//! Launcher capabilities from the imported symbols of rewritten ARM32/ARM64
//! images. Only the main module and registered NROs drive display settings.
use crate::{files, metadata::regular};
use anyhow::{Context, Result, ensure};
use regex::bytes::Regex;
use std::{
    collections::BTreeSet,
    fs::File,
    io::{BufReader, Read, Seek, SeekFrom},
    os::unix::fs::FileExt,
    path::{Path, PathBuf},
    sync::LazyLock,
};

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub audio_mic: bool,
    pub vi_hdr: bool,
    pub vi_res: bool,
}

#[derive(Default)]
struct Imports {
    mic: bool,
    hdr: bool,
    max_res: bool,
    display: bool,
}

const HDR: &[u8] = b"_ZN2nn2vi21QueryDisplayHdrStatus";
const MAX_RES: &[u8] = b"_ZN2nn2vi31QueryDisplayBufferMaxResolution";
const DISPLAYS: &[u8] = b"_ZN2nn2vi12ListDisplays";
const DEFAULT_RES: &[u8] = b"_ZN2nn2oe27GetDefaultDisplayResolution";

// Only actual imported open calls require recording consent. An SDK that
// provides these symbols or an enumeration-only title does not need it.
pub(crate) const OPENS: [&str; 6] = [
    "_ZN2nn5audio15OpenInputStreamEPNS0_15InputStreamTypeEPvmRKNS0_15AudioDeviceNameERKNS0_12StreamFormatEi",
    "_ZN2nn5audio15OpenInputStreamEPNS0_15InputStreamTypeEPNS_2os11SystemEventEPvmRKNS0_15AudioDeviceNameERKNS0_12StreamFormatEii",
    "_ZN2nn5audio11OpenAudioInEPNS0_7AudioInEPNS_2os11SystemEventEPKcRKNS0_16AudioInParameterE",
    "_ZN2nn5audio11OpenAudioInEPNS0_7AudioInEPKcRKNS0_16AudioInParameterE",
    "_ZN2nn5audio18OpenDefaultAudioInEPNS0_7AudioInEPNS_2os11SystemEventERKNS0_16AudioInParameterE",
    "_ZN2nn5audio18OpenDefaultAudioInEPNS0_7AudioInERKNS0_16AudioInParameterE",
];

fn number(bytes: &[u8]) -> u64 {
    let mut word = [0; 8];
    word[..bytes.len()].copy_from_slice(bytes);
    u64::from_le_bytes(word)
}

struct Symbols {
    entries: u64,
    strings: u64,
    string_size: Option<u64>,
    hash: Option<u64>,
    width: usize,
}

fn symbols(dynamic: &[u8], word: usize) -> Option<Symbols> {
    let mut tags = [None; 12];
    for entry in dynamic.chunks_exact(2 * word).take(4096) {
        let key = number(&entry[..word]);
        if key == 0 {
            break;
        }
        if let Some(tag) = tags.get_mut(key as usize) {
            tag.get_or_insert(number(&entry[word..]));
        }
    }
    let width = if word == 8 { 24 } else { 16 };
    if tags[11].is_some_and(|v| v != width) {
        return None;
    }
    Some(Symbols {
        entries: tags[6]?,
        strings: tags[5]?,
        string_size: tags[10],
        hash: tags[4],
        width: width as usize,
    })
}

// Read only the dynamic table, then stream symbol records. File size bounds
// every range, including the symbol count provided by a DT_HASH table.
fn imports(file: &File) -> Result<Imports> {
    let size = file.metadata()?.len();
    if size < 8 {
        return Ok(Imports::default());
    }
    let mut header = [0; 8];
    file.read_exact_at(&mut header, 0)?;
    let offset = number(&header[4..]);
    if offset + 8 > size {
        return Ok(Imports::default());
    }
    file.read_exact_at(&mut header, offset)?;
    if &header[..4] != b"MOD0" {
        return Ok(Imports::default());
    }
    let delta = i32::from_le_bytes(header[4..].try_into()?);
    let Some(start) = offset
        .checked_add_signed(i64::from(delta))
        .filter(|v| *v < size)
    else {
        return Ok(Imports::default());
    };
    let mut dynamic = vec![0; (size - start).min(4096 * 16) as usize];
    file.read_exact_at(&mut dynamic, start)?;
    let Some(table) = symbols(&dynamic, 8).or_else(|| symbols(&dynamic, 4)) else {
        return Ok(Imports::default());
    };
    if table.strings >= size || table.entries >= size {
        return Ok(Imports::default());
    }
    let stride = table.width as u64;
    let count = match table.hash {
        Some(hash) if hash <= size - 8 => {
            file.read_exact_at(&mut header, hash)?;
            number(&header[4..])
        }
        Some(_) => return Ok(Imports::default()),
        None => table.strings.saturating_sub(table.entries) / stride,
    };
    if count < 2 || count > (size - table.entries) / stride {
        return Ok(Imports::default());
    }
    let mut input = BufReader::new(file);
    input.seek(SeekFrom::Start(table.entries + stride))?;
    let mut record = [0; 24];
    let strings_len = table.string_size.unwrap_or(size - table.strings);
    if strings_len > size - table.strings {
        return Ok(Imports::default());
    }
    let mut found = Imports::default();
    // Adjacent symbols commonly use consecutive names. Read a window of
    // the string table instead of issuing a syscall per imported symbol.
    let mut window = vec![0u8; strings_len.min(64 * 1024) as usize];
    let mut start = strings_len;
    let mut filled = 0;
    for _ in 1..count {
        input.read_exact(&mut record[..table.width])?;
        let section = if table.width == 24 { 6 } else { 14 };
        if record[section..section + 2] != [0, 0] {
            continue;
        }
        let at = number(&record[..4]);
        if at >= strings_len {
            return Ok(Imports::default());
        }
        let cached = at
            .checked_sub(start)
            .and_then(|i| window[..filled].get(i as usize..))
            .and_then(c_string);
        let name = if let Some(name) = cached {
            name
        } else {
            start = at;
            filled = (strings_len - start).min(window.len() as u64) as usize;
            file.read_exact_at(&mut window[..filled], table.strings + start)?;
            let Some(name) = c_string(&window[..filled]) else {
                return Ok(Imports::default());
            };
            name
        };
        found.mic |= OPENS.iter().any(|s| s.as_bytes() == name);
        found.hdr |= name.starts_with(HDR);
        found.max_res |= name.starts_with(MAX_RES);
        found.display |= name.starts_with(DISPLAYS) || name.starts_with(DEFAULT_RES);
    }
    Ok(found)
}

fn c_string(bytes: &[u8]) -> Option<&[u8]> {
    bytes.iter().position(|&b| b == 0).map(|end| &bytes[..end])
}

pub(crate) fn microphone<'a>(paths: impl Iterator<Item = &'a PathBuf>) -> Result<bool> {
    for path in paths {
        let name = path
            .file_name()
            .context("Missing module name")?
            .as_encoded_bytes();
        if name.ends_with(b".bin") && !name.ends_with(b".tr.bin") && imports(&regular(path)?)?.mic {
            return Ok(true);
        }
    }
    Ok(false)
}

fn game_modules(paths: &[PathBuf]) -> Result<BTreeSet<String>> {
    let mut names = BTreeSet::from([String::from("main")]);
    if let Some(table) = paths.iter().find(|p| p.ends_with("nro.tsv")) {
        const LIMIT: u64 = 16 * 1024 * 1024;
        let mut rows = String::new();
        regular(table)?.take(LIMIT + 1).read_to_string(&mut rows)?;
        ensure!(rows.len() as u64 <= LIMIT, "Oversized NRO index");
        for name in rows.lines().filter_map(|row| row.split_whitespace().next()) {
            if name == "refused" || name.starts_with('#') {
                continue;
            }
            ensure!(
                !matches!(name, "." | "..")
                    && !name.contains(['/', '\\', ':'])
                    && !name.chars().any(char::is_control),
                "Invalid NRO name in {}",
                table.display()
            );
            names.insert(name.to_owned());
        }
    }
    // Compare names against the validated directory listing. No table
    // entry is used to open a path. A patched image takes precedence.
    let files: BTreeSet<_> = paths
        .iter()
        .filter_map(|p| p.file_name()?.to_str())
        .collect();
    Ok(names
        .into_iter()
        .filter_map(|stem| {
            [format!("{stem}.patched.bin"), format!("{stem}.bin")]
                .into_iter()
                .find(|file| files.contains(file.as_str()))
        })
        .collect())
}

fn sdk(name: &str) -> bool {
    let Some(base) = name.strip_suffix(".bin") else {
        return false;
    };
    let stem = base.strip_suffix(".patched").unwrap_or(base);
    stem == "sdk"
        || stem
            .strip_prefix("subsdk")
            .is_some_and(|suffix| !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()))
}

fn ounce(path: &Path) -> Result<bool> {
    const MARKER: &str = "spec: Ounce";
    static SEARCH: LazyLock<Regex> = LazyLock::new(|| Regex::new(MARKER).unwrap());
    let mut file = regular(path)?;
    let mut buf = vec![0; 64 * 1024];
    let mut keep = 0;
    loop {
        let read = file.read(&mut buf[keep..])?;
        if read == 0 {
            return Ok(false);
        }
        let n = keep + read;
        if SEARCH.is_match(&buf[..n]) {
            return Ok(true);
        }
        keep = n.min(MARKER.len() - 1);
        buf.copy_within(n - keep..n, 0);
    }
}

pub fn detect(folders: &[&Path]) -> Result<Capabilities> {
    let mut caps = Capabilities::default();
    for folder in folders {
        let paths = files::selected(folder, |name| name == "nro.tsv" || name.ends_with(".bin"))?;
        let games = game_modules(&paths)?;
        let mut display = false;
        let mut sdks = Vec::new();
        for path in &paths {
            let name = path
                .file_name()
                .and_then(|s| s.to_str())
                .context("Invalid module name")?;
            if sdk(name) {
                sdks.push(path);
            }
            let game = games.contains(name);
            let audio = !caps.audio_mic && name.ends_with(".bin") && !name.ends_with(".tr.bin");
            if game || audio {
                let found = imports(&regular(path)?)?;
                caps.audio_mic |= audio && found.mic;
                caps.vi_hdr |= game && found.hdr;
                caps.vi_res |= game && found.max_res;
                display |= game && found.display;
            }
        }
        // Lower-level resolution queries require an Ounce SDK in this
        // same program. Never pair a query with another program's SDK.
        if display && !caps.vi_res {
            for path in sdks {
                if ounce(path)? {
                    caps.vi_res = true;
                    break;
                }
            }
        }
    }
    Ok(caps)
}

#[cfg(test)]
// Minimal MOD0 fixtures. Alternate the two symbol widths and both
// supported ways of counting entries. Index zero is the null symbol.
pub(crate) fn module(word: usize, hashed: bool, defined: bool, symbol: &str) -> Vec<u8> {
    let mut image = vec![0; 256];
    image[4] = 16;
    image[16..20].copy_from_slice(b"MOD0");
    image[20] = 16;
    let width = if word == 4 { 16 } else { 24 };
    let strings = 256 + width * 2;
    let mut pos = 32;
    for v in [
        6usize,
        256,
        5,
        strings,
        11,
        width,
        if hashed { 4 } else { 0 },
        128,
    ] {
        image[pos..pos + word].copy_from_slice(&v.to_le_bytes()[..word]);
        pos += word;
    }
    image[132] = 2;
    image.resize(strings, 0);
    image[256 + width] = 1;
    image[256 + width + if width == 16 { 14 } else { 6 }] = u8::from(defined);
    image.push(0);
    image.extend(symbol.as_bytes());
    image.push(0);
    image
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    const QUERY: &str =
        "_ZN2nn2vi21QueryDisplayHdrStatusEPbPNS0_15HdrOutputFormatEPtPKNS0_7DisplayE";
    const MAX: &str =
        "_ZN2nn2vi31QueryDisplayBufferMaxResolutionEPNS0_19BufferMaxResolutionEPKNS0_7DisplayE";
    const LIST: &str = "_ZN2nn2vi12ListDisplaysEPNS0_11DisplayInfoEi";
    const RES: &str = "_ZN2nn2oe27GetDefaultDisplayResolutionEPiS1_";

    #[test]
    fn programs_and_module_scopes() -> Result<()> {
        let root = tempfile::tempdir()?;
        let main = root.path().join("p0");
        let other = root.path().join("p1");
        fs::create_dir(&main)?;
        fs::create_dir(&other)?;
        assert_eq!(detect(&[&main, &other])?, Capabilities::default());
        fs::write(main.join("main.tr.bin"), module(8, true, false, OPENS[0]))?;
        fs::write(other.join("sdk.bin"), b"spec: Ounce")?;
        fs::write(other.join("refused.bin"), module(8, false, false, QUERY))?;
        fs::write(other.join("extra.bin"), module(8, false, false, MAX))?;
        for i in 0..200 {
            let word = if i % 2 == 0 { 4 } else { 8 };
            let image = |name, defined| module(word, i % 4 < 2, defined, name);
            let mode = i % 5;
            let symbol = [MAX, LIST, RES, MAX, "ListAudioIns"][mode];
            fs::write(main.join("main.bin"), image(symbol, mode == 3))?;
            let ounce = i % 7 < 4;
            let spec = if ounce { "spec: Ounce" } else { "spec: NX" };
            fs::write(main.join("subsdk12.patched.bin"), spec)?;
            let listed = i % 3 != 0;
            let mut rows = String::from("# name\tsha\nrefused\t0\n");
            if listed {
                rows.push_str("loop\tff\t8\nloop\tff\t8\n");
            }
            fs::write(other.join("nro.tsv"), rows)?;
            let defined = i % 11 < 3;
            fs::write(other.join("loop.patched.bin"), image(QUERY, defined))?;
            fs::write(other.join("loop.bin"), image(QUERY, !defined))?;
            let mic = i % 13 < 8;
            let open = OPENS[i % OPENS.len()];
            fs::write(other.join("other.bin"), image(open, !mic))?;
            let expected = Capabilities {
                audio_mic: mic,
                vi_hdr: listed && !defined,
                vi_res: mode == 0 || (matches!(mode, 1 | 2) && ounce),
            };
            assert_eq!(detect(&[&main, &other])?, expected, "round {i}");
            assert_eq!(detect(&[&other, &main])?, expected, "round {i}");
        }
        Ok(())
    }

    #[test]
    fn marker_boundary_and_symbol_matching() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let mut marker = vec![0xff; 64 * 1024 - 5];
        marker.extend(b"spec: Ounce");
        fs::write(dir.join("nro.tsv"), "loop\t01\n")?;
        fs::write(dir.join("loop.bin"), module(4, false, false, LIST))?;
        fs::write(
            dir.join("main.bin"),
            module(4, false, false, &format!("{QUERY}{}", "X".repeat(256))),
        )?;
        fs::write(
            dir.join("other.bin"),
            module(4, false, false, &format!("{}x", OPENS[0])),
        )?;
        for (name, accepted) in [
            ("subsdkx.bin", false),
            ("sdk0.bin", false),
            ("subsdk.bin", false),
            ("sdk.tr.bin", false),
            ("sdk.bin", true),
            ("subsdk012.bin", true),
            ("sdk.patched.bin", true),
        ] {
            let path = dir.join(name);
            fs::write(&path, &marker)?;
            assert_eq!(
                detect(&[dir])?,
                Capabilities {
                    audio_mic: false,
                    vi_hdr: true,
                    vi_res: accepted
                },
                "{name}"
            );
            fs::remove_file(path)?;
        }
        Ok(())
    }

    #[test]
    fn several_imports_across_windows() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let path = dir.join("main.bin");
        let mut image = module(8, true, false, QUERY);
        let strings = 256 + 4 * 24;
        image.resize(strings + 65536, 0);
        image[56..64].copy_from_slice(&(strings as u64).to_le_bytes());
        image[132] = 4;
        for (i, (offset, symbol)) in [(1usize, QUERY), (128, MAX), (65530, OPENS[2])]
            .into_iter()
            .enumerate()
        {
            let pos = 256 + (i + 1) * 24;
            image[pos..pos + 24].fill(0);
            image[pos..pos + 4].copy_from_slice(&(offset as u32).to_le_bytes());
            let at = strings + offset;
            let end = at + symbol.len();
            if end >= image.len() {
                image.resize(end + 1, 0);
            }
            image[at..end].copy_from_slice(symbol.as_bytes());
            image[end] = 0;
        }
        fs::write(&path, &image)?;
        assert_eq!(
            detect(&[dir])?,
            Capabilities {
                audio_mic: true,
                vi_hdr: true,
                vi_res: true
            }
        );
        // A damaged trailing record disqualifies the whole module.
        image.pop();
        fs::write(&path, image)?;
        assert_eq!(detect(&[dir])?, Capabilities::default());
        Ok(())
    }

    #[test]
    fn invalid_tables_and_truncations() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let target = dir.join("main.patched.bin");
        let valid = module(8, true, false, QUERY);
        for cut in 0..valid.len() {
            fs::write(&target, &valid[..cut])?;
            assert_eq!(detect(&[dir])?, Capabilities::default(), "cut at {cut}");
        }
        for (offset, len) in [
            (4, 4),
            (20, 4),
            (40, 8),
            (56, 8),
            (72, 8),
            (88, 8),
            (132, 4),
            (280, 4),
        ] {
            let mut damaged = valid.clone();
            damaged[offset..offset + len].fill(0xff);
            fs::write(&target, damaged)?;
            assert_eq!(detect(&[dir])?, Capabilities::default(), "offset {offset}");
        }
        // DT_STRSZ excludes the trailing NUL, even though the file has one.
        let mut damaged = valid.clone();
        damaged[96] = 10;
        damaged[104] = (QUERY.len() + 1) as u8;
        fs::write(&target, damaged)?;
        assert_eq!(detect(&[dir])?, Capabilities::default());
        Ok(())
    }

    #[test]
    fn reject_unsafe_module_sources() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("patch");
        fs::create_dir(&dir)?;
        let outside = root.path().join("outside.bin");
        fs::write(&outside, module(8, true, false, QUERY))?;
        let table = dir.join("nro.tsv");
        for invalid in [
            ".",
            "..",
            "/bad",
            "../outside",
            "bad/name",
            "back\\slash",
            "disk:outside",
            "x\0y",
        ] {
            fs::write(&table, format!("{invalid}\t0\n"))?;
            assert!(detect(&[&dir]).is_err(), "{invalid:?}");
        }
        fs::write(&table, [0xff])?;
        assert!(detect(&[&dir]).is_err());
        fs::remove_file(&table)?;
        symlink(&outside, &table)?;
        assert!(detect(&[&dir]).is_err());
        fs::remove_file(&table)?;
        symlink(&outside, dir.join("main.bin"))?;
        assert!(detect(&[&dir]).is_err());
        Ok(())
    }
}
