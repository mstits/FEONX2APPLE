//! Build the Mac translator from the pinned export. Keep SDK artifacts out
//! of the runtime and preserve the independent Metal and SPIRV-Cross pins.
use crate::{hash, pinned, read, run};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::{fs, path::Path, process::Command};

const BINARY: &str = "a6e4a4021ffec38a764de386b9e13233c07fc62489bda97c6abcdf198ad8dfe0";
const SOURCE: &str = "c3ef3714b4418bee";
const PACKAGES: &[u8] = include_bytes!("../../translator/packages.lock.json");

// Mirror dmsh_chain.xlate_source_sha. Relative POSIX names are sorted as
// strings, not path components. Neither timestamps nor build paths enter it.
fn source_id(dm: &Path) -> Result<String> {
    let mut files = vec![
        String::from("gfx/tools/dmsh_xlate/Program.cs"),
        String::from("gfx/tools/dmsh_xlate/dmsh_xlate.csproj"),
    ];
    let mut dirs = vec![dm.join("third_party/ryujinx")];
    while let Some(dir) = dirs.pop() {
        for child in fs::read_dir(&dir)? {
            let child = child?;
            let kind = child.file_type()?;
            ensure!(
                !kind.is_symlink(),
                "Unexpected link under {}",
                dir.display()
            );
            let name = child.file_name();
            let name = name.to_str().context("Invalid translator filename")?;
            if name.starts_with('.') {
                continue;
            }
            if kind.is_dir() {
                if !matches!(name, "bin" | "obj") {
                    dirs.push(child.path());
                }
            } else if [".cs", ".csproj", ".glsl", ".props"]
                .iter()
                .any(|suffix| name.ends_with(suffix))
            {
                files.push(
                    child
                        .path()
                        .strip_prefix(dm)?
                        .to_str()
                        .context("Invalid translator path")?
                        .to_owned(),
                );
            }
        }
    }
    files.sort_unstable();
    let mut digest = Sha256::new();
    for file in files {
        let path = dm.join(&file);
        ensure!(path.symlink_metadata()?.is_file(), "Invalid source {file}");
        digest.update(file.as_bytes());
        digest.update([0]);
        digest.update(fs::read(path)?);
        digest.update([0]);
    }
    Ok(format!(
        "{:016x}",
        u64::from_be_bytes(digest.finalize()[..8].try_into()?)
    ))
}

fn build(tree: &Path, stage: &Path, cpu: &str, source: &str) -> Result<()> {
    for (from, to) in [
        ("dm/third_party/ryujinx", "ryujinx"),
        ("dm/gfx/tools/dmsh_xlate", "dmsh_xlate"),
    ] {
        run(Command::new("/bin/cp")
            .arg("-R")
            .arg(tree.join(from))
            .arg(stage.join(to)))?;
    }
    let project = stage.join("dmsh_xlate");
    fs::write(project.join("packages.lock.json"), PACKAGES)?;
    run(Command::new("rustc")
        .env("ZERO_AR_DATE", "1")
        .args([
            "--edition=2024",
            "--crate-type=staticlib",
            "--crate-name=feo_ryu",
            "-Copt-level=3",
        ])
        .arg(format!("-Ctarget-cpu={cpu}"))
        .arg("translator/src/lib.rs")
        .arg("-o")
        .arg(project.join("libfeo_ryu.a")))?;
    for action in ["restore", "publish"] {
        let mut cmd = Command::new("dotnet");
        cmd.current_dir(stage)
            .env("ZERO_AR_DATE", "1")
            .env("DOTNET_NOLOGO", "1")
            .env("DOTNET_CLI_TELEMETRY_OPTOUT", "1")
            .args([
                action,
                "dmsh_xlate/dmsh_xlate.csproj",
                "-r",
                "osx-arm64",
                "-p:RuntimeFrameworkVersion=10.0.16",
                "-p:DebugType=None",
                "--disable-build-servers",
                "-m:1",
            ])
            .arg(format!("-p:PathMap={}=/_/dmsh", stage.display()))
            .arg(format!("-p:RyuSrc={}/ryujinx", stage.display()));
        if action == "restore" {
            cmd.args([
                "--locked-mode",
                "--source",
                "https://api.nuget.org/v3/index.json",
            ]);
        } else {
            cmd.args(["-c", "Release", "-o", "out", "--no-restore"])
                .arg(format!("-p:XlateSourceSha={source}"));
        }
        run(&mut cmd).with_context(|| format!("Failed to {action} the arm64 shader translator"))?;
    }
    Ok(())
}

pub(crate) fn apply(tree: &Path, cpu: &str) -> Result<()> {
    let sdk = read(Command::new("dotnet").arg("--version")).context(
        "Install an arm64 .NET SDK with NativeAOT support to build the shader translator",
    )?;
    println!("Building the {cpu} shader translator with Rust and .NET SDK {sdk}");
    let dm = tree.join("dm");
    let tools = dm.join("gfx/tools");
    let lock = tools.join("dmsh_chain.lock");
    let pins = pinned(
        &lock,
        "d207ab2e8665a61102d8e977886239696e4c2f0cf9a44f27af5acedf23971a79",
    )?;
    let proj = tools.join("dmsh_xlate/dmsh_xlate.csproj");
    let project = pinned(
        &proj,
        "5118072b71e24de00a56c267450ad031f05dac7477ceb9adfa7713e7a3218633",
    )?;
    let exe = tools.join("dmsh_xlate_bin/dmsh_xlate");
    ensure!(
        exe.symlink_metadata()?.is_file() && hash(&fs::read(&exe)?) == BINARY,
        "Unexpected translator executable"
    );
    ensure!(source_id(&dm)? == SOURCE, "Unexpected translator sources");
    crate::ryu_header::apply(tree)?;
    crate::ryu_program::apply(tree)?;
    crate::ryu_job::apply(tree)?;
    crate::ryu_spirv::apply(tree)?;
    crate::ryu_opcode::apply(tree)?;
    crate::ryu_optimizer::apply(tree)?;
    crate::ryu_folding::apply(tree)?;
    crate::ryu_branches::apply(tree)?;
    crate::ryu_simplify::apply(tree)?;
    crate::ryu_registers::apply(tree)?;
    crate::ryu_ssa::apply(tree)?;
    crate::ryu_decoder::apply(tree)?;
    crate::ryu_spirv_types::apply(tree)?;
    crate::ryu_structured::apply(tree)?;
    crate::ryu_attributes::apply(tree)?;
    crate::ryu_ampere::apply(tree)?;
    crate::ryu_amp_decode::apply(tree)?;
    crate::ryu_lop3::apply(tree)?;
    crate::ryu_bindless::apply(tree)?;
    crate::ryu_cohort::apply(tree)?;
    crate::ryu_decode_cfg::apply(tree)?;
    crate::ryu_direct_cbe::apply(tree)?;
    crate::ryu_fence::apply(tree)?;
    crate::ryu_gmem::apply(tree)?;
    crate::ryu_hoist::apply(tree)?;
    crate::ryu_matchers::apply(tree)?;
    crate::ryu_spv_declarations::apply(tree)?;
    crate::ryu_spv_modes::apply(tree)?;
    crate::ryu_xmad::apply(tree)?;
    crate::ryu_ast_optimizer::apply(tree)?;
    crate::ryu_float_patterns::apply(tree)?;
    crate::ryu_sample_mask::apply(tree)?;
    crate::ryu_spills::apply(tree)?;
    crate::ryu_float_opts::apply(tree)?;
    crate::ryu_gmem_plan::apply(tree)?;
    crate::ryu_handles::apply(tree)?;
    crate::ryu_goto::apply(tree)?;
    crate::ryu_geometry_lower::apply(tree)?;
    crate::ryu_texture_lower::apply(tree)?;
    crate::ryu_ray_control::apply(tree)?;
    crate::ryu_spv_resources::apply(tree)?;
    crate::ryu_spv_ops::apply(tree)?;
    crate::ryu_tensor::apply(tree)?;
    crate::ryu_resource_plan::apply(tree)?;
    crate::ryu_helpers::apply(tree)?;
    crate::ryu_tensor_lower::apply(tree)?;
    crate::ryu_gmem_access::apply(tree)?;
    crate::ryu_handle_lower::apply(tree)?;
    crate::ryu_opt_copy::apply(tree)?;
    crate::ryu_ray_hit::apply(tree)?;
    crate::ryu_emit_amp_mem::apply(tree)?;
    crate::ryu_emit_amp_alu::apply(tree)?;
    crate::ryu_emit_memory::apply(tree)?;
    crate::ryu_emit_texture::apply(tree)?;
    crate::ryu_emit_float::apply(tree)?;
    crate::ryu_emit_integer::apply(tree)?;
    crate::ryu_emit_convert::apply(tree)?;
    crate::ryu_emit_compare::apply(tree)?;
    crate::ryu_emit_move::apply(tree)?;
    crate::ryu_emit_batch::apply(tree)?;
    crate::ryu_maxwell_fields::apply(tree)?;
    crate::ryu_decode_table::apply(tree)?;
    crate::ryu_shader_context::apply(tree)?;
    crate::ryu_resource_bindings::apply(tree)?;
    crate::ryu_basic_blocks::apply(tree)?;
    crate::ryu_scopes::apply(tree)?;
    crate::ryu_backend::apply(tree)?;
    crate::ryu_common::apply(tree)?;
    crate::ryu_bindless_lower::apply(tree)?;
    crate::ryu_emitter_context::apply(tree)?;
    crate::ryu_gmem_lower::apply(tree)?;
    crate::ryu_opt_passes::apply(tree)?;
    crate::ryu_ray_driver::apply(tree)?;
    crate::ryu_resource_manager::apply(tree)?;
    crate::ryu_transform_passes::apply(tree)?;
    crate::ryu_driver_pass::apply(tree)?;
    crate::ryu_spv_half::apply(tree)?;
    crate::ryu_spv_image::apply(tree)?;
    crate::ryu_spv_sample::apply(tree)?;
    crate::ryu_spv_store::apply(tree)?;
    crate::ryu_spv_ray::apply(tree)?;
    crate::ryu_spv_blocks::apply(tree)?;
    crate::ryu_spv_operands::apply(tree)?;
    crate::ryu_spv_hash::apply(tree)?;
    crate::ryu_amp_ttu::apply(tree)?;
    crate::ryu_decode_graph::apply(tree)?;
    crate::ryu_conversion_more::apply(tree)?;
    crate::ryu_compare_more::apply(tree)?;
    crate::ryu_emit_special::apply(tree)?;
    crate::ryu_amp_alu_more::apply(tree)?;
    crate::ryu_amp_tensor_more::apply(tree)?;
    crate::ryu_amp_mem_more::apply(tree)?;
    crate::ryu_amp_control::apply(tree)?;
    crate::ryu_flow_lower::apply(tree)?;
    crate::ryu_memory_more::apply(tree)?;
    crate::ryu_texture_more::apply(tree)?;
    crate::ryu_alu_analysis::apply(tree)?;
    crate::ryu_frontend::apply(tree)?;
    crate::ryu_decoder_prune::apply(tree)?;
    // These consume the adapted structured program. Keep the shared
    // instruction and storage trait tables after the passes pinning their enums.
    crate::ryu_ir_lowering::apply(tree)?;
    crate::ryu_ir_formats::apply(tree)?;
    crate::ryu_ir_phi::apply(tree)?;
    crate::ryu_ir_ops::apply(tree)?;
    crate::ryu_ir_traits::apply(tree)?;
    // The typed wrappers must see the final adapted call sites. Keep these
    // after every shader pass and before stamping the source inventory.
    crate::ryu_spv_grammar::apply(tree)?;
    crate::ryu_spv_extended::apply(tree)?;
    crate::ryu_spv_enums::apply(tree)?;
    let additions = format!(
        r#"  <!-- FEONX Rust input digest {} -->
  <ItemGroup>
    <LinkerArg Include="-Wl,-reproducible,-S" />
    <DirectPInvoke Include="feo_ryu" />
    <NativeLibrary Include="libfeo_ryu.a" />
  </ItemGroup>
</Project>"#,
        env!("FEO_RYU_INPUTS")
    );
    fs::write(proj, project.replace("</Project>", &additions))?;
    let source = source_id(&dm)?;
    let temp = tempfile::tempdir()?;
    let stage = temp.path().canonicalize()?;
    build(tree, &stage, cpu, &source)?;
    let output = stage.join("out/dmsh_xlate");
    run(Command::new("/usr/bin/codesign")
        .args(["--verify", "--strict"])
        .arg(&output))?;
    ensure!(
        read(Command::new(&output).arg("--source-sha"))? == source,
        "Translator source stamp mismatch"
    );
    let binary = hash(&fs::read(&output)?);
    fs::copy(&output, exe)?;
    let updated = pins
        .replace(
            &format!("dmsh_xlate\t{}\n", &BINARY[..16]),
            &format!("dmsh_xlate\t{}\n", &binary[..16]),
        )
        .replace(
            &format!("xlate_source\t{SOURCE}\n"),
            &format!("xlate_source\t{source}\n"),
        );
    fs::write(lock, updated)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    #[ignore = "requires the verified engine checkout"]
    fn source_pin() -> Result<()> {
        assert_eq!(source_id(Path::new("../engine/dm"))?, SOURCE);
        Ok(())
    }
}
