//! Survey an existing Mac build in place. Only module bytes and the first
//! 32 bytes of other files leave each indexed image.
use crate::{
    check_formats::MAX_INDEX,
    dump, dump_files, files,
    metadata::regular,
    shaders::{Entry, Image},
};
use anyhow::{Context, Result, ensure};
use std::{
    collections::HashSet,
    fs::{self, File},
    io::{BufWriter, Write},
    os::unix::fs::{FileExt, MetadataExt},
    path::{Path, PathBuf},
};

fn field(name: &str) -> Result<()> {
    ensure!(
        !name.contains(|c: char| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}')),
        "Invalid survey field"
    );
    Ok(())
}

// Match os.walk's files-first depth-first order without recursion or storing
// all expanded paths. The index validates names, ranges and sibling ordering.
fn visit(image: &Image, mut file: impl FnMut(&str, Entry<'_>) -> Result<()>) -> Result<()> {
    let mut path = String::new();
    let mut todo = vec![(0, 0)];
    while let Some((index, prefix)) = todo.pop() {
        let dir = image.entry(index);
        path.truncate(prefix);
        if index != 0 {
            path.push_str(str::from_utf8(dir.name)?);
            path.push('/');
            ensure!(path.len() <= 64 << 10, "Survey path too long");
        }
        let len = path.len();
        let first = todo.len();
        for k in dir.start..dir.start + dir.size {
            let entry = image.entry(k as usize);
            let name = str::from_utf8(entry.name)?;
            field(name)?;
            if entry.directory {
                todo.push((k as usize, len));
            } else if name != ".listing" {
                path.truncate(len);
                path.push_str(name);
                file(&path, entry)?;
            }
        }
        todo[first..].reverse();
    }
    Ok(())
}

// Reuse one buffer regardless of the number and size of modules.
fn module(input: &File, entry: &Entry<'_>, dest: &Path, head: &[u8], buf: &mut [u8]) -> Result<()> {
    fs::create_dir_all(dest.parent().unwrap())?;
    let mut out = File::create_new(dest)?;
    out.write_all(head)?;
    let mut done = head.len() as u64;
    while done < entry.size {
        let chunk = buf.len().min((entry.size - done) as usize);
        input.read_exact_at(&mut buf[..chunk], entry.start + done)?;
        out.write_all(&buf[..chunk])?;
        done += chunk as u64;
    }
    Ok(())
}

fn manifest(out: &Path, images: &[PathBuf]) -> Result<usize> {
    let mut rows =
        BufWriter::with_capacity(256 << 10, File::create_new(out.join("romfs_manifest.tsv"))?);
    writeln!(rows, "# path\tbytes\tfirst 32 bytes (hex)")?;
    let mut seen = HashSet::new();
    let mut budget = 512usize << 20;
    let mut count = 0;
    let mut buf = Vec::new();
    let modules = out.join("romfs_nro");
    for (index, path) in images.iter().enumerate() {
        let tag = if index == 0 {
            String::new()
        } else {
            let id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .context("Invalid program name")?;
            field(id)?;
            format!("\tprogram:{id}")
        };
        let input = regular(path)?;
        let stamp = |m: fs::Metadata| (m.dev(), m.ino(), m.len(), m.ctime(), m.ctime_nsec());
        let before = stamp(input.metadata()?);
        let image = Image::from_file(input, path, MAX_INDEX)?;
        visit(&image, |name, entry| {
            budget = budget
                .checked_sub(name.len() + 1)
                .context("Oversized survey paths")?;
            if images.len() > 1 && !seen.insert(name.to_owned()) {
                return Ok(());
            }
            let mut bytes = [0; 32];
            let head = &mut bytes[..entry.size.min(32) as usize];
            image.file.read_exact_at(head, entry.start)?;
            write!(rows, "/{name}\t{}\t", entry.size)?;
            const HEX: &[u8; 16] = b"0123456789abcdef";
            let mut digits = [0; 64];
            for (&b, pair) in head.iter().zip(digits.as_chunks_mut::<2>().0.iter_mut()) {
                pair[0] = HEX[(b >> 4) as usize];
                pair[1] = HEX[(b & 15) as usize];
            }
            rows.write_all(&digits[..2 * head.len()])?;
            writeln!(rows, "{tag}")?;
            if entry
                .name
                .last_chunk::<4>()
                .is_some_and(|s| s.eq_ignore_ascii_case(b".nro"))
            {
                buf.resize(256 << 10, 0);
                module(&image.file, &entry, &modules.join(name), head, &mut buf)?;
            }
            count += 1;
            Ok(())
        })?;
        ensure!(
            stamp(regular(path)?.metadata()?) == before,
            "Image changed during survey"
        );
    }
    // The driver consumes this temporary survey immediately. Flush buffered
    // output before publication, without forcing a disk-wide sync.
    rows.flush()?;
    Ok(count)
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [src, out] = args else {
        anyhow::bail!("Expected a version directory and survey output");
    };
    let src = dump::folder(src)?;
    let dest = dump::destination(out, &src, std::slice::from_ref(&src), true)?;
    let stage = tempfile::tempdir_in(dest.parent().unwrap())?;
    let exefs = src.join("ExeFS");
    ensure!(dump_files::directory(&exefs)?, "Missing ExeFS");
    files::transfer(&exefs, &stage.path().join("ExeFS"))?;
    for name in ["control.nacp", "icon.jpg"] {
        if let Some(path) = dump_files::file(src.join(name))? {
            files::transfer(&path, &stage.path().join(name))?;
        }
    }
    let mut images = vec![src.join("RomFS.img")];
    let programs = src.join("romfs_programs");
    if dump_files::directory(&programs)? {
        for path in files::children(&programs)? {
            if path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("img"))
                && !dump_files::directory(&path)?
            {
                images.push(path);
            }
        }
    }
    let count = manifest(stage.path(), &images)?;
    files::swap(stage.path(), &dest, false)?;
    println!("{count}");
    Ok(())
}
