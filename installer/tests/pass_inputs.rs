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
