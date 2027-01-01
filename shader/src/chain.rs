//! Hash the shader toolchain and profile inputs in the exact order used by
//! dmsh_chain.py. A profile is independent of the host chain identifier.
use anyhow::{Context, Result, bail, ensure};
use flate2::bufread::GzDecoder;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
};

fn string(value: &Value) -> Result<&str> {
    value.as_str().context("Expected a chain string")
}

fn array(value: &Value) -> Result<&[Value]> {
    value
        .as_array()
        .map(Vec::as_slice)
        .context("Expected a chain list")
}

// Names are part of the digest. In particular, preserve the '..' components
// of the inventory even though the OS will resolve them when opening files.
fn hash_file(h: &mut Sha256, name: &str, path: &Path, optional: bool) -> Result<()> {
    h.update(name);
    h.update([0]);
    if optional && !path.exists() {
        h.update(b"missing");
    } else {
        let mut file = File::open(path).with_context(|| format!("Reading {}", path.display()))?;
        let mut buf = [0u8; 32768];
        loop {
            match file.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => h.update(&buf[..n]),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }
    h.update([0]);
    Ok(())
}

fn digest(h: Sha256) -> String {
    let bytes = h.finalize();
    format!(
        "{:016x}",
        u64::from_be_bytes(bytes[..8].try_into().unwrap())
    )
}

fn version(fields: &Value) -> Result<String> {
    let gfx = Path::new(string(&fields["gfx"])?);
    let mut h = Sha256::new();
    for item in array(&fields["files"])? {
        let file = string(item)?;
        hash_file(&mut h, file, &gfx.join(file), false)?;
    }
    h.update(string(&fields["options"])?);
    Ok(digest(h)[..12].to_owned())
}

fn profile(rows: &Value) -> Result<String> {
    let mut text = String::new();
    for row in array(rows)? {
        let key = string(&row[0])?;
        if !key.starts_with("nvn_") && !key.starts_with("shader_") {
            continue;
        }
        text.push_str(key);
        text.push('\t');
        for (i, cell) in array(&row[1])?.iter().enumerate() {
            if i > 0 {
                text.push('\t');
            }
            text.push_str(string(cell)?);
        }
        text.push('\n');
    }
    Ok(text)
}

type Pairs = BTreeSet<(String, String)>;

fn whitespace(c: char) -> bool {
    c.is_whitespace() || ('\x1c'..='\x1f').contains(&c)
}

fn parse_pairs(text: &str, kind: Option<&str>, pairs: &mut Pairs) {
    let lines = [
        '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ];
    for line in text.split(lines) {
        let cols = if let Some(kind) = kind {
            let mut cols = line.split('\t');
            if cols.next() != Some(kind) {
                continue;
            }
            (cols.next(), cols.next())
        } else {
            if line.starts_with('#') {
                continue;
            }
            let mut cols = line.split(whitespace).filter(|s| !s.is_empty());
            (cols.next(), cols.next())
        };
        if let (Some(v), Some(g)) = cols
            && !v.is_empty()
            && !g.is_empty()
        {
            pairs.insert((v.chars().take(16).collect(), g.chars().take(16).collect()));
        }
    }
}

fn table(path: &Path, kind: Option<&str>, pairs: &mut Pairs) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let data = fs::read(path)?;
    if !data.starts_with(&[0x1f, 0x8b]) {
        parse_pairs(str::from_utf8(&data)?, kind, pairs);
        return Ok(());
    }
    // gzip.decompress accepts concatenated members and zero padding. A UTF-8
    // character or a table row may straddle the boundary between members.
    let mut src = data.as_slice();
    let mut out = Vec::new();
    while !src.is_empty() {
        GzDecoder::new(&mut src).read_to_end(&mut out)?;
        while let Some(tail) = src.strip_prefix(&[0]) {
            src = tail;
        }
    }
    parse_pairs(str::from_utf8(&out)?, kind, pairs);
    Ok(())
}

fn inputs(fields: &Value) -> Result<String> {
    let mut h = Sha256::new();
    for item in array(&fields["tables"])? {
        let name = string(&item[0])?;
        hash_file(
            &mut h,
            &format!("game/{name}"),
            Path::new(string(&item[1])?),
            true,
        )?;
    }
    let mut pairs = Pairs::new();
    table(
        Path::new(string(&fields["manifest"])?),
        Some("G"),
        &mut pairs,
    )?;
    if !pairs.is_empty() {
        h.update(b"game/pso_manifest.tsv G\0");
        for (v, g) in pairs {
            h.update(v);
            h.update(b"\t");
            h.update(g);
            h.update(b"\n");
        }
        h.update([0]);
    }
    h.update(profile(&fields["rows"])?);
    Ok(digest(h)[..12].to_owned())
}

// Preserve os.walk's directory exclusions, file suffixes and lack of
// symlink descent. Ordering is by relative POSIX name, not path components.
fn sources(gfx: &Path) -> Result<Vec<PathBuf>> {
    let mut files = vec![
        gfx.join("tools/dmsh_xlate/Program.cs"),
        gfx.join("tools/dmsh_xlate/dmsh_xlate.csproj"),
    ];
    let root = gfx
        .parent()
        .unwrap_or(Path::new(""))
        .join("third_party/ryujinx");
    let mut dirs = vec![root];
    while let Some(dir) = dirs.pop() {
        let Ok(children) = fs::read_dir(&dir) else {
            continue;
        };
        for child in children {
            let child = child?;
            let file = child.file_name();
            let name = file.to_str().context("Invalid translator filename")?;
            if name.starts_with('.') {
                continue;
            }
            let path = child.path();
            if path.is_dir() {
                if !matches!(name, "bin" | "obj") && !child.file_type()?.is_symlink() {
                    dirs.push(path);
                }
            } else if [".cs", ".csproj", ".glsl", ".props"]
                .iter()
                .any(|suffix| name.ends_with(suffix))
            {
                files.push(path);
            }
        }
    }
    files.sort_unstable_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
    Ok(files)
}

fn xlate(gfx: &Path, files_only: bool) -> Result<Value> {
    let files = sources(gfx)?;
    if files_only {
        return Ok(json!(files));
    }
    let root = gfx.parent().unwrap_or(Path::new(""));
    let mut h = Sha256::new();
    for path in files {
        let name = path
            .strip_prefix(root)?
            .to_str()
            .context("Invalid translator path")?;
        hash_file(&mut h, name, &path, false)?;
    }
    Ok(json!(digest(h)))
}

fn stamp(fields: &Value) -> Result<()> {
    let root = Path::new(string(&fields["lib"])?);
    let name = string(&fields["stamp"])?;
    ensure!(
        Path::new(name).file_name().is_some_and(|n| n == name),
        "Invalid library stamp name"
    );
    let game = string(&fields["game"])?;
    let inputs = string(&fields["digest"])?;
    let tmp = root.join(format!("{name}.tmp"));
    let text = format!(
        "# the game and the profile inputs this library was built from (dm/gfx/tools/dmsh_chain.py inputs)\ngame\t{game}\ninputs\t{inputs}\n"
    );
    fs::write(&tmp, text)?;
    fs::rename(tmp, root.join(name))?;
    Ok(())
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        "version" => Ok(json!(version(fields)?)),
        "profile" => Ok(json!(profile(&fields["rows"])?)),
        "pairs" => {
            let mut pairs = Pairs::new();
            for row in array(&fields["tables"])? {
                let kind = row[1].as_str().filter(|s| !s.is_empty());
                table(Path::new(string(&row[0])?), kind, &mut pairs)?;
            }
            Ok(json!(pairs))
        }
        "inputs" => Ok(json!(inputs(fields)?)),
        "stamp" => {
            stamp(fields)?;
            Ok(Value::Null)
        }
        "files" | "xlate" => xlate(Path::new(string(&fields["gfx"])?), action == "files"),
        _ => bail!("Unknown shader chain action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skip_unrelated_profile_rows_without_reordering() {
        let rows = json!([
            ["shader_x", ["a", "b"]],
            ["other", ["value"]],
            ["nvn_x", []],
            ["shader_x", ["c"]]
        ]);
        assert_eq!(
            profile(&rows).unwrap(),
            "shader_x\ta\tb\nnvn_x\t\nshader_x\tc\n"
        );
    }

    #[test]
    fn pipeline_records_use_tabs_and_truncate_by_character() {
        let mut pairs = Pairs::new();
        parse_pairs(
            "G\ta\tb\nG\ta\tb\nG x y\nK\tv\tg\nG\tx\t\nG\tλ123456789abcdefXYZ\tz",
            Some("G"),
            &mut pairs,
        );
        assert_eq!(
            pairs,
            Pairs::from([
                ("a".into(), "b".into()),
                ("λ123456789abcdef".into(), "z".into())
            ])
        );
        parse_pairs("  # name\u{2028}# skipped\nname\x1fvalue", None, &mut pairs);
        assert!(pairs.contains(&("#".into(), "name".into())));
        assert!(pairs.contains(&("name".into(), "value".into())));
    }
}
