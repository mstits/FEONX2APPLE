//! Read the same indexed images as dmhost. NVN app images contain only the
//! runtime files, sorted by name and aligned for memory-mapped Metal reads.
use crate::files;
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashMap,
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Seek, SeekFrom, Write},
    os::unix::fs::{FileExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
};

#[path = "../../native/romfs.rs"]
pub(crate) mod romfs;

const HEADER: u64 = 32;
const ENTRY: usize = 24;
const MAGIC: &[u8; 8] = b"DMROMFS1";

fn open(path: &Path) -> Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .with_context(|| format!("Opening {}", path.display()))?;
    ensure!(
        file.metadata()?.is_file(),
        "Expected a regular file at {}",
        path.display()
    );
    Ok(file)
}

fn word(bytes: &[u8], start: usize) -> u64 {
    u64::from_le_bytes(bytes[start..start + 8].try_into().unwrap())
}

pub(crate) struct Image {
    pub(crate) file: File,
    index: Vec<u8>,
    pool: usize,
}

pub(crate) struct Entry<'a> {
    pub(crate) name: &'a [u8],
    pub(crate) start: u64,
    pub(crate) size: u64,
    pub(crate) directory: bool,
    pub(crate) damaged: bool,
}

impl Image {
    fn read(path: &Path) -> Result<Self> {
        Self::from_file(open(path)?, path, u64::MAX)
    }

    pub(crate) fn from_file(file: File, path: &Path, max_index: u64) -> Result<Self> {
        let len = file.metadata()?.len();
        let mut header = [0; HEADER as usize];
        file.read_exact_at(&mut header, 0)?;
        let (at, size, count) = (word(&header, 8), word(&header, 16), word(&header, 24));
        ensure!(
            &header[..8] == MAGIC
                && at >= HEADER
                && at <= len
                && size <= len - at
                && (1..=u32::MAX as u64).contains(&count)
                && count <= size / ENTRY as u64,
            "Invalid image header in {}",
            path.display()
        );
        let end = at + size;
        if end != len {
            ensure!(len - end >= 64, "Incomplete Metal trailer");
            let mut footer = [0; 64];
            file.read_exact_at(&mut footer, len - 64)?;
            ensure!(
                romfs::valid_trailer(&footer, end, len - 64) && footer[40..].is_ascii(),
                "Invalid Metal trailer"
            );
        }
        // Only the index is resident. Shader and game payloads can span many GB.
        ensure!(size <= max_index, "Image index too large");
        let mut index = Vec::new();
        index
            .try_reserve_exact(size as usize)
            .context("Image index too large")?;
        index.resize(size as usize, 0);
        file.read_exact_at(&mut index, at)?;
        ensure!(
            romfs::validate(&index, count as usize, at).is_some(),
            "Invalid image index in {}",
            path.display()
        );
        let image = Self {
            file,
            index,
            pool: count as usize * ENTRY,
        };
        // Image path lookup treats both slashes as directory separators.
        for k in 1..count as usize {
            ensure!(
                !image.entry(k).name.contains(&b'\\'),
                "Invalid image filename"
            );
        }
        Ok(image)
    }

    pub(crate) fn len(&self) -> usize {
        self.pool / ENTRY
    }

    // All offsets, name lengths and directory ranges have been checked by
    // romfs::validate, including strict sibling ordering and reachability.
    pub(crate) fn entry(&self, k: usize) -> Entry<'_> {
        let row = &self.index[k * ENTRY..][..ENTRY];
        let i = self.pool + u32::from_le_bytes(row[16..20].try_into().unwrap()) as usize;
        let n = u16::from_le_bytes([row[20], row[21]]) as usize;
        Entry {
            name: &self.index[i..i + n],
            start: word(row, 0),
            size: word(row, 8),
            directory: row[22] == 0,
            damaged: row[23] != 0,
        }
    }
    pub(crate) fn contains(&self, marker: &str) -> Result<bool> {
        ensure!(
            !marker.starts_with(['/', '\\']) && !marker.contains('\0'),
            "Invalid marker"
        );
        let mut current = self.entry(0);
        for part in marker
            .split(['/', '\\'])
            .filter(|s| !s.is_empty() && *s != ".")
        {
            ensure!(part != "..", "Invalid marker component");
            if !current.directory {
                return Ok(false);
            }
            let mut lo = current.start as usize;
            let end = lo + current.size as usize;
            let mut hi = end;
            while lo < hi {
                let mid = lo + (hi - lo) / 2;
                if self.entry(mid).name < part.as_bytes() {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            if lo == end {
                return Ok(false);
            }
            current = self.entry(lo);
            if current.name != part.as_bytes() {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub fn has_marker(rom: &Path, marker: &str) -> Result<bool> {
    Image::read(rom)?.contains(marker)
}

pub fn name_of(msl: &Path) -> String {
    let path = msl.to_string_lossy().replace('\\', "/");
    let path = path.trim_end_matches('/');
    let leaf = path.rsplit('/').next().unwrap_or_default();
    leaf.strip_suffix(".img").unwrap_or(leaf).to_owned()
}

fn app_file(name: &str) -> bool {
    name != "_b_build.json"
        && [".metallib", ".tsv", ".json"]
            .iter()
            .any(|suffix| name.ends_with(suffix))
}
fn chain_file(name: &str) -> bool {
    app_file(name) && !name.starts_with('.') && !name.contains(".tmp")
}
fn valid_name(name: &str) -> bool {
    !matches!(name, "" | "." | "..") && !name.contains(['/', '\\', '\0']) && name.len() <= 768
}

// A finished folder carries inputs.tsv and takes precedence over a stale
// image. Otherwise read the packed view, as the pinned shader tools do.
enum Library {
    Directory(Vec<PathBuf>),
    Packed(PathBuf, Image),
}

fn present(path: &Path, dir: bool) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(meta) => {
            ensure!(
                if dir { meta.is_dir() } else { meta.is_file() },
                "Unsupported input {}",
                path.display()
            );
            Ok(true)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

fn chain_entries(image: &Image) -> impl Iterator<Item = Result<(&str, u64, u64)>> {
    let root = image.entry(0);
    (root.start..root.start + root.size).filter_map(|k| {
        let e = image.entry(k as usize);
        let name = match str::from_utf8(e.name) {
            Ok(name) => name,
            Err(err) => return Some(Err(err.into())),
        };
        if !chain_file(name) {
            return None;
        }
        if e.directory || e.damaged {
            return Some(Err(anyhow::anyhow!("Invalid shader entry {name}")));
        }
        Some(Ok((name, e.start, e.size)))
    })
}

fn library(msl: &Path, chain: bool) -> Result<Library> {
    let mut folder = msl.to_owned();
    if chain {
        if folder.extension().is_some_and(|s| s == "img") {
            folder.set_extension("");
        }
        let mut raw = folder.as_os_str().to_owned();
        raw.push(".img");
        let packed = PathBuf::from(raw);
        let stamped = present(&folder, true)? && present(&folder.join("inputs.tsv"), false)?;
        if !stamped && present(&packed, false)? {
            let image = Image::read(&packed)?;
            let mut found = false;
            for entry in chain_entries(&image) {
                found |= entry?.0.ends_with(".metallib");
            }
            ensure!(found, "No shader libraries at {}", packed.display());
            return Ok(Library::Packed(packed, image));
        }
    }
    let files = files::selected(&folder, |name| {
        if chain {
            chain_file(name)
        } else {
            app_file(name)
        }
    })?;
    ensure!(
        files
            .iter()
            .any(|p| p.extension().is_some_and(|s| s == "metallib")),
        "No shader libraries at {}",
        folder.display()
    );
    Ok(Library::Directory(files))
}

fn supplemental(msl: &Path, tables: &Path) -> Result<Vec<PathBuf>> {
    if !name_of(msl).starts_with("b-") || !present(&tables.join("gl_capture.tsv"), false)? {
        return Ok(Vec::new());
    }
    let gl = msl.with_file_name("gl");
    ensure!(
        present(&gl, true)?,
        "Missing supplemental GL shaders at {}",
        gl.display()
    );
    let items = vec![gl.join("gl_shaders.metallib"), gl.join("gl_shaders.tsv")];
    for file in &items {
        ensure!(
            present(file, false)?,
            "Missing supplemental GL file {}",
            file.display()
        );
    }
    Ok(items)
}

pub fn inputs(msl: &Path, tables: &Path) -> Result<Vec<PathBuf>> {
    if msl.as_os_str().is_empty() {
        return Ok(Vec::new());
    }
    let mut all = match library(msl, name_of(msl).starts_with("b-"))? {
        Library::Directory(files) => files,
        Library::Packed(path, _) => vec![path],
    };
    all.extend(supplemental(msl, tables)?);
    Ok(all)
}

// The writer keeps only index metadata in memory. Identical source ranges
// share the first copy in the output, including zero-length payloads.
struct Writer<W> {
    out: W,
    offset: u64,
    rows: Vec<u8>,
    pool: Vec<u8>,
}
impl<W: Write> Writer<W> {
    fn new(mut out: W) -> Result<Self> {
        out.write_all(&[0; HEADER as usize])?;
        Ok(Self {
            out,
            offset: HEADER,
            rows: vec![0; ENTRY],
            pool: Vec::new(),
        })
    }
    fn payload(&mut self, source: &mut impl Read, size: u64) -> Result<u64> {
        let start = self
            .offset
            .checked_next_multiple_of(16)
            .context("Library too large")?;
        self.out
            .write_all(&[0; 16][..(start - self.offset) as usize])?;
        ensure!(
            io::copy(&mut source.take(size), &mut self.out)? == size,
            "Truncated shader"
        );
        self.offset = start.checked_add(size).context("Library too large")?;
        Ok(start)
    }
    fn entry(&mut self, name: &str, location: u64, size: u64) -> Result<()> {
        ensure!(valid_name(name), "Unsafe shader name");
        let off = u32::try_from(self.pool.len())?;
        self.rows.extend(location.to_le_bytes());
        self.rows.extend(size.to_le_bytes());
        self.rows.extend(off.to_le_bytes());
        self.rows.extend((name.len() as u16).to_le_bytes());
        self.rows.extend([1, 0]);
        self.pool.extend(name.as_bytes());
        Ok(())
    }
}
impl<W: Write + Seek> Writer<W> {
    fn finish(mut self) -> Result<()> {
        let total = (self.rows.len() / ENTRY) as u64;
        ensure!(total > 1 && total <= u32::MAX as u64, "Bad shader count");
        self.rows[..8].copy_from_slice(&1u64.to_le_bytes());
        self.rows[8..16].copy_from_slice(&(total - 1).to_le_bytes());
        let size = (self.rows.len() + self.pool.len()) as u64;
        self.out.write_all(&self.rows)?;
        self.out.write_all(&self.pool)?;
        self.out.rewind()?;
        self.out.write_all(MAGIC)?;
        self.out.write_all(&self.offset.to_le_bytes())?;
        self.out.write_all(&size.to_le_bytes())?;
        self.out.write_all(&total.to_le_bytes())?;
        self.out.flush()?;
        Ok(())
    }
}

fn subset(lib: Library, dst: &Path) -> Result<()> {
    let mut temp =
        tempfile::NamedTempFile::new_in(dst.parent().context("Missing shader output folder")?)?;
    let mut writer = Writer::new(BufWriter::with_capacity(512 * 1024, temp.as_file_mut()))?;
    match lib {
        Library::Directory(paths) => {
            for path in paths {
                let name = path
                    .file_name()
                    .and_then(|s| s.to_str())
                    .context("Invalid shader name")?;
                let mut file = open(&path)?;
                let size = file.metadata()?.len();
                let start = writer.payload(&mut file, size)?;
                writer.entry(name, start, size)?;
            }
        }
        Library::Packed(_, image) => {
            let mut source = &image.file;
            let mut placed = HashMap::new();
            for entry in chain_entries(&image) {
                let (name, at, size) = entry?;
                let start = if let Some(&existing) = placed.get(&(at, size)) {
                    existing
                } else {
                    source.seek(SeekFrom::Start(at))?;
                    let pos = writer.payload(&mut source, size)?;
                    placed.insert((at, size), pos);
                    pos
                };
                writer.entry(name, start, size)?;
            }
        }
    }
    writer.finish()?;
    temp.as_file()
        .set_permissions(fs::Permissions::from_mode(0o644))?;
    // Validate the finished on-disk bytes with the same parser used by the host.
    Image::read(temp.path())?;
    temp.persist_noclobber(dst)?;
    Ok(())
}

pub fn copy(msl: &Path, tables: &Path, name: Option<&str>, dest: &Path) -> Result<()> {
    fs::create_dir_all(dest)?;
    ensure!(
        dest.symlink_metadata()?.is_dir(),
        "Invalid shader output folder"
    );
    if msl.as_os_str().is_empty() {
        return Ok(());
    }
    let original = name_of(msl);
    let chain = original.starts_with("b-");
    let label = name.filter(|s| !s.is_empty()).unwrap_or(&original);
    ensure!(valid_name(label), "Invalid shader library name");
    let extra = supplemental(msl, tables)?;
    let lib = library(msl, chain)?;
    if chain {
        subset(lib, &dest.join(format!("{label}.img")))?;
    } else if let Library::Directory(paths) = lib {
        files::copies(&paths, &dest.join(label))?;
    } else {
        bail!("Only chain libraries can use packed shader images");
    }
    if !extra.is_empty() {
        files::copies(&extra, &dest.join("gl"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn directory_and_image_subsets_match() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let chain = root.join("b-01");
        let tables = root.join("tables");
        fs::create_dir(&tables)?;
        fs::create_dir(&chain)?;
        for name in [
            ".hidden.tsv",
            "._bad.metallib",
            "source.metal",
            "a.tmp.tsv",
            "_b_build.json",
        ] {
            fs::write(chain.join(name), b"omit")?;
        }
        fs::write(chain.join("shader.json"), "{}")?;
        fs::write(chain.join("inputs.tsv"), "fixture\n")?;
        let shader = chain.join("a_b.metallib");
        for i in 1..=200 {
            let bytes = vec![i as u8; i * 3];
            fs::write(&shader, &bytes)?;
            assert_eq!(
                inputs(&chain, &tables)?,
                [
                    shader.clone(),
                    chain.join("inputs.tsv"),
                    chain.join("shader.json")
                ]
            );
            let dest = root.join(format!("variant-{i}"));
            copy(&chain, &tables, None, &dest)?;
            let path = dest.join("b-01.img");
            let image = Image::read(&path)?;
            assert_eq!(image.entry(0).size, 3);
            let mut header = Vec::new();
            for entry in chain_entries(&image) {
                let (name, start, size) = entry?;
                assert_eq!(start % 16, 0);
                header.push(name);
                if name == "a_b.metallib" {
                    let mut got = vec![0; size as usize];
                    image.file.read_exact_at(&mut got, start)?;
                    assert_eq!(got, bytes);
                }
            }
            assert_eq!(header, ["a_b.metallib", "inputs.tsv", "shader.json"]);
            let folder = dest.join("b-01");
            assert_eq!(inputs(&folder, &tables)?, std::slice::from_ref(&path));
            let repack = dest.join("msl/p1");
            copy(&path, &tables, Some("b-02"), &repack)?;
            assert_eq!(fs::read(&path)?, fs::read(repack.join("b-02.img"))?);
            assert!(has_marker(&path, "a_b.metallib")?);
            assert!(!has_marker(&path, "_b_build.json")?);
            let mut malformed = fs::read(&path)?;
            malformed[8..16].copy_from_slice(&u64::MAX.to_le_bytes());
            fs::write(&path, malformed)?;
            assert!(inputs(&path, &tables).is_err());
        }
        Ok(())
    }

    #[test]
    fn packed_aliases_and_completed_folder_precedence() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let base = tmp.path();
        let image = base.join("b-chain.img");
        let mut writer = Writer::new(File::create(&image)?)?;
        let pos = writer.payload(&mut &b"abc"[..], 3)?;
        for name in ["a.metal", "a.metallib", "b.metallib"] {
            writer.entry(name, pos, 3)?;
        }
        writer.finish()?;
        let partial = base.join("b-chain");
        fs::create_dir(&partial)?;
        fs::write(partial.join("new.metallib"), "replacement")?;
        let dest = base.join("output");
        copy(&partial, base, None, &dest)?;
        let packed = Image::read(&dest.join("b-chain.img"))?;
        let subset = chain_entries(&packed).collect::<Result<Vec<_>>>()?;
        assert_eq!(subset, [("a.metallib", 32, 3), ("b.metallib", 32, 3)]);
        fs::write(partial.join("inputs.tsv"), "completed")?;
        assert_eq!(
            inputs(&image, base)?,
            [partial.join("inputs.tsv"), partial.join("new.metallib")]
        );
        assert!(copy(&partial, base, Some("../escape"), &dest).is_err());
        Ok(())
    }

    #[test]
    fn empty_standard_and_supplemental_libraries() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let base = tmp.path();
        let empty = base.join("empty");
        copy(Path::new(""), base, None, &empty)?;
        assert!(empty.is_dir() && empty.read_dir()?.next().is_none());
        let vk = base.join("vk");
        fs::create_dir(&vk)?;
        fs::write(vk.join("vk.tsv"), "table")?;
        assert!(inputs(&vk, base).is_err());
        fs::write(vk.join("vk.metallib"), "vk")?;
        copy(&vk, base, None, &base.join("standard"))?;
        assert_eq!(fs::read(base.join("standard/vk/vk.metallib"))?, b"vk");
        let chain = base.join("b-33");
        fs::create_dir(&chain)?;
        fs::write(chain.join("chain.metallib"), "compiled")?;
        fs::write(base.join("gl_capture.tsv"), "table")?;
        assert!(inputs(&chain, base).is_err());
        let gl = base.join("gl");
        fs::create_dir(&gl)?;
        fs::write(gl.join("gl_shaders.metallib"), "GL")?;
        assert!(inputs(&chain, base).is_err());
        fs::write(gl.join("gl_shaders.tsv"), "mapping")?;
        assert_eq!(inputs(&chain, base)?.len(), 3);
        copy(&chain, base, None, &base.join("combined"))?;
        assert_eq!(
            fs::read(base.join("combined/gl/gl_shaders.tsv"))?,
            b"mapping"
        );
        std::os::unix::fs::symlink("chain.metallib", chain.join("link.tsv"))?;
        assert!(inputs(&chain, base).is_err());
        Ok(())
    }

    #[test]
    fn nested_rom_marker() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let path = tmp.path().join("romfs.img");
        // Breadth-first tree: /data/marker. Empty file immediately before index.
        let mut image = MAGIC.to_vec();
        for value in [HEADER, 3 * ENTRY as u64 + 10, 3] {
            image.extend(value.to_le_bytes());
        }
        for (a, b, off, len, kind) in [
            (1u64, 1u64, 0u32, 0u16, 0u8),
            (2, 1, 0, 4, 0),
            (32, 0, 4, 6, 1),
        ] {
            image.extend(a.to_le_bytes());
            image.extend(b.to_le_bytes());
            image.extend(off.to_le_bytes());
            image.extend(len.to_le_bytes());
            image.extend([kind, 0]);
        }
        image.extend(b"datamarker");
        fs::write(&path, &image)?;
        assert!(has_marker(&path, "data/marker")?);
        assert!(has_marker(&path, "data\\marker")?);
        assert!(!has_marker(&path, "data/absent")?);
        assert!(has_marker(&path, "../data").is_err());
        image.push(0);
        fs::write(&path, image)?;
        assert!(has_marker(&path, "data/marker").is_err());
        Ok(())
    }
}
