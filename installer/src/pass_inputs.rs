//! Fingerprint the same flat source sets used by native/id.sh. Relative
//! filenames and lengths distinguish moves and adjacent file boundaries.
use sha2::{Digest, Sha256};
use std::{fmt::Write, fs, io, path::Path};

pub fn revision(root: &Path, name: &str, lock: &str) -> io::Result<String> {
    let mut files = vec![
        Path::new(lock).to_owned(),
        Path::new(name).join("Cargo.toml"),
    ];
    let src = Path::new(name).join("src");
    for entry in fs::read_dir(root.join(&src))? {
        let name = entry?.file_name();
        if name.as_encoded_bytes().starts_with(b".") {
            continue;
        }
        let file = src.join(name);
        if file.extension().is_some_and(|ext| ext == "rs") {
            files.push(file);
        }
    }
    files.sort_unstable();
    let mut hash = Sha256::new();
    for file in files {
        let data = fs::read(root.join(&file))?;
        let path = file.as_os_str().as_encoded_bytes();
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path);
        hash.update((data.len() as u64).to_le_bytes());
        hash.update(data);
    }
    let mut hex = String::with_capacity(64);
    for byte in hash.finalize() {
        write!(&mut hex, "{byte:02x}").unwrap();
    }
    Ok(hex)
}
