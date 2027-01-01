// Cache identities must cover new Rust passes even when the author adds
// only a module and its call site. Keep the source text out of the installer.
#[path = "src/pass_inputs.rs"]
mod pass_inputs;

fn main() -> std::io::Result<()> {
    for (key, name, lock) in [
        (
            "FEO_RYU_INPUTS",
            "translator",
            "translator/packages.lock.json",
        ),
        ("FEO_SHADER_INPUTS", "shader", "Cargo.lock"),
        ("FEO_PACK_INPUTS", "packer", "Cargo.lock"),
    ] {
        for path in [
            format!("{name}/src"),
            format!("{name}/Cargo.toml"),
            lock.into(),
        ] {
            println!("cargo:rerun-if-changed=../{path}");
        }
        let revision = pass_inputs::revision(std::path::Path::new(".."), name, lock)?;
        println!("cargo:rustc-env={key}={revision}");
    }
    // A live shader follows the same offline transformations, but also
    // depends on the native worker that prepares its package.
    use sha2::{Digest, Sha256};
    let path = "../packer/src/shader_live.rs";
    println!("cargo:rerun-if-changed={path}");
    let digest = Sha256::digest(std::fs::read(path)?);
    let revision = digest
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    println!("cargo:rustc-env=FEO_LIVE_INPUTS={revision}");
    Ok(())
}
