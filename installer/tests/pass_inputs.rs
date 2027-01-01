#[path = "../src/pass_inputs.rs"]
mod pass_inputs;
use std::{fs, io, path::Path};

#[test]
fn tracks_rust_passes_independently_of_checkout_and_creation_order() -> io::Result<()> {
    let a = tempfile::tempdir()?;
    let b = tempfile::tempdir()?;
    let id = |root: &Path| pass_inputs::revision(root, "shader", "Cargo.lock");
    for root in [a.path(), b.path()] {
        fs::create_dir_all(root.join("shader/src"))?;
        fs::write(root.join("shader/Cargo.toml"), b"manifest")?;
        fs::write(root.join("Cargo.lock"), b"lock")?;
    }
    let src = a.path().join("shader/src");
    let mirror = b.path().join("shader/src");
    fs::write(src.join("lib.rs"), b"a")?;
    fs::write(src.join("pass.rs"), b"bc")?;
    fs::write(mirror.join("pass.rs"), b"bc")?;
    fs::write(mirror.join("lib.rs"), b"a")?;
    let initial = id(a.path())?;
    assert_eq!(initial, id(b.path())?);
    fs::write(src.join("lib.rs"), b"ab")?;
    fs::write(src.join("pass.rs"), b"c")?;
    assert_ne!(initial, id(a.path())?);
    fs::write(src.join("lib.rs"), b"a")?;
    fs::write(src.join("pass.rs"), b"bc")?;
    fs::write(src.join("notes.txt"), b"ignored")?;
    fs::write(src.join("._lib.rs"), b"metadata")?;
    assert_eq!(initial, id(a.path())?);
    let mut revisions = std::collections::HashSet::new();
    for i in 0..200u32 {
        let pass = src.join(format!("pass_{i}.rs"));
        fs::write(&pass, b"")?;
        assert!(revisions.insert(id(a.path())?));
        fs::write(&pass, i.to_le_bytes())?;
        assert!(revisions.insert(id(a.path())?));
        fs::remove_file(pass)?;
    }
    assert!(!revisions.contains(&initial));
    assert_eq!(initial, id(a.path())?);
    fs::write(a.path().join("Cargo.lock"), b"changed")?;
    assert_ne!(initial, id(a.path())?);
    fs::remove_file(a.path().join("shader/Cargo.toml"))?;
    assert!(id(a.path()).is_err());
    Ok(())
}

#[test]
fn nested_passes_and_tables_are_part_of_the_translator_identity() -> io::Result<()> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let id = || pass_inputs::revision(root, "translator", "Cargo.lock");
    let src = root.join("translator/src/backend");
    fs::create_dir_all(&src)?;
    fs::write(root.join("translator/Cargo.toml"), b"manifest")?;
    fs::write(root.join("Cargo.lock"), b"lock")?;
    let empty = id()?;
    fs::write(src.join("mod.rs"), b"fn a() {}")?;
    let pass = id()?;
    assert_ne!(empty, pass);
    let table = src.join("opcodes.bin");
    fs::write(&table, [1, 2])?;
    let with_data = id()?;
    assert_ne!(pass, with_data);
    fs::write(&table, [2, 1])?;
    assert_ne!(with_data, id()?);
    std::os::unix::fs::symlink(root, src.join("loop"))?;
    assert!(id().is_err());
    Ok(())
}
