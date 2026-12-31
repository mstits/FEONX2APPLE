fn main() {
    println!("cargo:rerun-if-changed=native");
    println!("cargo:rerun-if-changed=src/jobs/nup.rs");
    println!("cargo:rerun-if-changed=src/jobs/components.rs");
    for path in [
        "runner",
        "installer",
        "packer",
        "shader",
        "translator",
        "tools/src",
        "Cargo.toml",
        "Cargo.lock",
    ] {
        println!("cargo:rerun-if-changed={path}");
    }
    let version = std::process::Command::new("/bin/sh")
        .arg("native/id.sh")
        .output()
        .expect("calculate the local engine revision");
    assert!(version.status.success());
    let id = std::str::from_utf8(&version.stdout).unwrap().trim();
    assert!(id.len() == 64 && id.bytes().all(|b| b.is_ascii_hexdigit()));
    println!("cargo:rustc-env=FEO_REVISION={id}");
}
