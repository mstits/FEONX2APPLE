//! Shader cache keys must agree with tool_inputs.py across worktrees. Hash the
//! sorted relative names, then each basename and a digest of its file contents.
use anyhow::{Context, Result, bail};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{
    fmt::Write,
    fs::File,
    io::{self, Read},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::LazyLock,
};

// Python repr(str) quotes and escapes each path in the package's name list.
// Unicode separators and controls are nonprinting, except ordinary space.
pub(crate) fn quoted(out: &mut String, s: &str) {
    static HIDDEN: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"[\p{C}\p{Z}]").unwrap());
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    out.push(quote);
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote || c == '\\' => {
                out.push('\\');
                out.push(c);
            }
            ' '..='~' => out.push(c),
            c if c.is_ascii() || HIDDEN.is_match(c.encode_utf8(&mut [0; 4])) => {
                let n = c as u32;
                match n {
                    ..=0xff => write!(out, "\\x{n:02x}"),
                    0x100..=0xffff => write!(out, "\\u{n:04x}"),
                    _ => write!(out, "\\U{n:08x}"),
                }
                .unwrap();
            }
            _ => out.push(c),
        }
    }
    out.push(quote);
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut result = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(result, "{byte:02x}").unwrap();
    }
    result
}

pub(crate) fn digest(path: &Path, buf: &mut [u8]) -> io::Result<sha2::digest::Output<Sha256>> {
    let mut file = File::options()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other("Expected a regular file"));
    }
    let mut hash = Sha256::new();
    loop {
        match file.read(buf) {
            Ok(0) => return Ok(hash.finalize()),
            Ok(n) => hash.update(&buf[..n]),
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        }
    }
}

fn fingerprint(repr: &str, paths: impl IntoIterator<Item = PathBuf>, buf: &mut [u8]) -> String {
    let mut hash = Sha256::new();
    hash.update(b"\0repr\0");
    hash.update(repr);
    hash.update(b"\0files\0");
    for path in paths {
        hash.update(path.file_name().unwrap_or_default().as_encoded_bytes());
        hash.update([0]);
        // An error anywhere in the stream replaces the entire inner digest.
        match digest(&path, buf) {
            Ok(bytes) => hash.update(bytes),
            Err(_) => hash.update(b"missing"),
        }
    }
    hex(&hash.finalize())
}

pub(crate) fn package(root: &Path, buf: &mut [u8]) -> Result<String> {
    let mut names = Vec::new();
    let mut todo = vec![root.to_owned()];
    while let Some(dir) = todo.pop() {
        let Ok(entries) = dir.read_dir() else {
            continue;
        };
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                todo.push(path);
            } else {
                names.push(
                    path.strip_prefix(root)?
                        .to_str()
                        .context("Invalid UTF-8 shader package name")?
                        .to_owned(),
                );
            }
        }
    }
    // Path::cmp compares components, but the reference sorts the whole string.
    names.sort_unstable();
    let mut repr = String::from("[");
    for (i, name) in names.iter().enumerate() {
        if i != 0 {
            repr.push_str(", ");
        }
        quoted(&mut repr, name);
    }
    repr.push(']');
    Ok(fingerprint(&repr, names.iter().map(|n| root.join(n)), buf))
}

pub(crate) fn output(
    key: &str,
    tables: impl IntoIterator<Item = PathBuf>,
    buf: &mut [u8],
) -> String {
    let mut repr = String::new();
    quoted(&mut repr, key);
    fingerprint(&repr, tables, buf)
}

pub fn run(args: &[PathBuf]) -> Result<()> {
    // Reuse a single buffer for the whole package, including large translators.
    let mut buf = vec![0; 1 << 20];
    match args {
        [mode, root] if mode == "package" => println!("{}", package(root, &mut buf)?),
        [mode, key, tables @ ..] if mode == "output" => {
            let key = key.to_str().context("Invalid shader package key")?;
            println!("{}", output(key, tables.iter().cloned(), &mut buf));
        }
        [mode, paths @ ..] if mode == "files" && !paths.is_empty() => {
            for path in paths {
                match digest(path, &mut buf) {
                    Ok(bytes) => println!("{}", hex(&bytes)),
                    Err(_) => println!("missing"),
                }
            }
        }
        _ => bail!("Expected shader-key package DIR, output KEY [TABLE ...] or files PATH ..."),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_nonprinting_names_and_minimize_quotes() {
        for (input, expected) in [
            ("a'b", r#""a'b""#),
            ("a'\"b", r#"'a\'"b'"#),
            ("é😀\u{200b}\n\x7f", r"'é😀\u200b\n\x7f'"),
        ] {
            let mut value = String::new();
            quoted(&mut value, input);
            assert_eq!(value, expected);
        }
    }

    #[test]
    fn stable_package_and_output_keys() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path();
        let buf = &mut [0; 2];
        assert_eq!(
            package(root, buf)?,
            "453887c33a80fca3c864ec096aa4bc1ed180d4e75d9b9684754ba76a4e061dfc"
        );
        for (name, data) in [
            ("a/x", "abc"),
            ("a.bin", ""),
            ("a/y", "xyz"),
            ("b/x", "duplicate name"),
        ] {
            let path = root.join(name);
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(path, data)?;
        }
        assert_eq!(
            package(root, buf)?,
            "d2fa38c3500df8c0b833b9c23f9788ba213d3b701fa00edc76227a5e3d5004f7"
        );
        let tables = ["a/x", "missing", "a.bin"].map(|t| root.join(t));
        assert_eq!(
            fingerprint("'x'", tables, buf),
            "a8cfd80ff326b5c8e0a7e1b3b1aab98c81b1044b88df0af9862c78e98ed3b4f8"
        );
        Ok(())
    }
}
