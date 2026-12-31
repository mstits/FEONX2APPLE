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
    Ok(())
}
