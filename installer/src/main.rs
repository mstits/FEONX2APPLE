//! Install a verified game host without editing the pinned engine checkout.
#[cfg(not(all(target_arch = "aarch64", target_os = "macos")))]
compile_error!("FEONX2APPLE requires Apple silicon macOS");
mod build_inputs;
mod build_plan;
mod build_reuse;
mod build_scheduler;
mod build_space;
mod cache;
mod capture_plan;
mod changed_runs;
mod clear_storage;
mod compiler;
#[path = "../../src/jobs/components.rs"]
mod components;
mod container_inventory;
mod controls;
mod derive;
mod dirty;
mod driver_addons;
mod driver_app;
mod driver_build;
mod driver_capture;
mod driver_captureplan;
mod driver_chain;
mod driver_cli;
mod driver_compileplan;
mod driver_external;
mod driver_fingerprint;
mod driver_hostplan;
mod driver_layers;
mod driver_lib;
mod driver_main;
mod driver_mods;
mod driver_modules;
mod driver_nvn;
mod driver_process;
mod driver_profileplan;
mod driver_progress;
mod driver_regions;
mod driver_reports;
mod driver_romfs;
mod driver_selection;
mod driver_siblings;
mod driver_split;
mod driver_splitops;
mod driver_stages;
mod driver_survey;
mod driver_ue;
mod dump_adapter;
mod existing_build;
mod exl;
mod export;
mod feedback;
mod fingerprints;
mod frame_plan;
mod front;
mod gl_buffer;
mod gl_capture;
mod gl_draw;
mod gl_egl;
mod gl_encoder;
mod gl_fixed;
mod gl_framebuffer;
mod gl_lookup;
mod gl_names;
mod gl_program;
mod gl_query;
mod gl_raster;
mod gl_sampler;
mod gl_shader;
mod gl_state;
mod gl_texture;
mod gl_transfer;
mod gl_uniform;
mod gl_upload;
mod graphics;
mod guest_order;
mod guest_registers;
mod host;
mod image_reuse;
mod job_plan;
mod kbd_mac;
mod languages;
mod mac_driver;
mod mac_inputs;
mod mac_manifest;
mod media;
mod metal_driver;
mod metal_helpers;
mod metal_jobs;
mod metal_ops;
mod mixer;
mod module_info;
mod module_load;
mod module_plan;
mod module_unwind;
mod msl_trailer;
mod nacp_meta;
mod nup;
mod nup_label;
mod nvn_objects;
mod nvn_runtime;
mod nvn_state;
mod profile_guess;
mod profile_lookup;
mod profile_programs;
mod profile_writer;
mod pso;
mod pso_archive;
mod pso_batch;
mod pso_build;
mod pso_compiler;
mod pso_config;
mod pso_digest;
mod pso_export;
mod pso_identity;
mod pso_keys;
mod pso_libs;
mod pso_pairs;
mod pso_planner;
mod pso_prebuild;
mod pso_records;
mod pso_targets;
mod pso_tools;
mod pso_warm;
mod pso_worker;
mod rewrite;
mod rewrite_plan;
mod ryu_alu_analysis;
mod ryu_amp_alu_more;
mod ryu_amp_control;
mod ryu_amp_decode;
mod ryu_amp_mem_more;
mod ryu_amp_tensor_more;
mod ryu_amp_ttu;
mod ryu_ampere;
mod ryu_ast_optimizer;
mod ryu_attributes;
mod ryu_backend;
mod ryu_basic_blocks;
mod ryu_bindless;
mod ryu_bindless_lower;
mod ryu_branches;
mod ryu_cohort;
mod ryu_common;
mod ryu_compare_more;
mod ryu_conversion_more;
mod ryu_decode;
mod ryu_decode_cfg;
mod ryu_decode_graph;
mod ryu_decode_table;
mod ryu_decoder;
mod ryu_decoder_prune;
mod ryu_direct_cbe;
mod ryu_driver_pass;
mod ryu_emit_amp_alu;
mod ryu_emit_amp_mem;
mod ryu_emit_batch;
mod ryu_emit_compare;
mod ryu_emit_convert;
mod ryu_emit_float;
mod ryu_emit_integer;
mod ryu_emit_memory;
mod ryu_emit_move;
mod ryu_emit_special;
mod ryu_emit_texture;
mod ryu_emitter_context;
mod ryu_fence;
mod ryu_float_opts;
mod ryu_float_patterns;
mod ryu_flow_lower;
mod ryu_folding;
mod ryu_frontend;
mod ryu_geometry;
mod ryu_geometry_lower;
mod ryu_gmem;
mod ryu_gmem_access;
mod ryu_gmem_lower;
mod ryu_gmem_plan;
mod ryu_goto;
mod ryu_handle_lower;
mod ryu_handles;
mod ryu_header;
mod ryu_helpers;
mod ryu_hoist;
mod ryu_ir_formats;
mod ryu_ir_lowering;
mod ryu_ir_ops;
mod ryu_ir_phi;
mod ryu_ir_traits;
mod ryu_job;
mod ryu_lop3;
mod ryu_matchers;
mod ryu_maxwell_fields;
mod ryu_memory_more;
mod ryu_opcode;
mod ryu_opt_copy;
mod ryu_opt_passes;
mod ryu_optimizer;
mod ryu_program;
mod ryu_ray_control;
mod ryu_ray_driver;
mod ryu_ray_hit;
mod ryu_registers;
mod ryu_resource_bindings;
mod ryu_resource_manager;
mod ryu_resource_plan;
mod ryu_resources;
mod ryu_sample_mask;
mod ryu_scopes;
mod ryu_shader_context;
mod ryu_simplify;
mod ryu_spills;
mod ryu_spirv;
mod ryu_spirv_types;
mod ryu_spv_blocks;
mod ryu_spv_declarations;
mod ryu_spv_dispatch;
mod ryu_spv_enums;
mod ryu_spv_extended;
mod ryu_spv_grammar;
mod ryu_spv_half;
mod ryu_spv_hash;
mod ryu_spv_image;
mod ryu_spv_modes;
mod ryu_spv_operands;
mod ryu_spv_ops;
mod ryu_spv_ray;
mod ryu_spv_resources;
mod ryu_spv_sample;
mod ryu_spv_store;
mod ryu_ssa;
mod ryu_structured;
mod ryu_tensor;
mod ryu_tensor_lower;
mod ryu_texture_lower;
mod ryu_texture_more;
mod ryu_transform_passes;
mod ryu_xmad;
mod seen_shaders;
mod services;
mod shader;
mod shader_abi;
mod shader_alpha;
mod shader_ampere;
mod shader_atomic;
mod shader_batch;
mod shader_build;
mod shader_cache;
mod shader_cache_stage;
mod shader_chain;
mod shader_compile_stages;
mod shader_compiler;
mod shader_discard;
mod shader_dryrun;
mod shader_entry;
mod shader_extent;
mod shader_facts;
mod shader_fetch;
mod shader_finish;
mod shader_fragment;
mod shader_geometry;
mod shader_groups;
mod shader_guards;
mod shader_header;
mod shader_ios;
mod shader_keys;
mod shader_live;
mod shader_logic;
mod shader_loops;
mod shader_mesh;
mod shader_mesh_output;
mod shader_meshstage;
mod shader_metalwa;
mod shader_mtlcache;
mod shader_pch;
mod shader_pools;
mod shader_pull;
mod shader_pvm;
mod shader_reflect;
mod shader_rewrite;
mod shader_rows;
mod shader_rt;
mod shader_rt_build;
mod shader_rt_compile;
mod shader_side;
mod shader_split;
mod shader_storage;
mod shader_tess;
mod shader_vin;
mod shader_vk;
mod shader_vk_containers;
mod shader_vk_gro;
mod shader_vk_layout;
mod shader_vk_viewport;
mod shader_wide;
mod shader_wrap;
mod split_aplib;
mod split_archives;
mod split_effects;
mod split_loose;
mod split_lzx;
mod split_networks;
mod split_nvn;
mod split_programs;
mod split_rdhs;
mod split_scan;
mod split_snows;
mod split_snvn;
mod staging;
mod tool_probe;
mod translator;
mod versions;
mod vk;
mod vk_bind;
mod vk_caps;
mod vk_cmd;
mod vk_desc;
mod vk_draw;
mod vk_fan;
mod vk_format;
mod vk_image;
mod vk_lookup;
mod vk_memory;
mod vk_msl;
mod vk_pass;
mod vk_pipeline;
mod vk_record;
mod vk_replay;
mod vk_shader;
mod vk_submit;
mod vk_swap;
mod vk_sync;
mod vk_table;
mod vk_transfer;
mod vk_view;

include!("ported.rs");
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::{
    env,
    ffi::CString,
    fs, io,
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, symlink},
    path::{Path, PathBuf},
    process::Command,
};

fn hash(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            use std::fmt::Write;
            write!(s, "{b:02x}").unwrap();
            s
        })
}
fn pinned(path: &Path, digest: &str) -> Result<String> {
    ensure!(
        path.symlink_metadata()?.is_file(),
        "Expected regular file at {}",
        path.display()
    );
    let text = fs::read_to_string(path)?;
    ensure!(
        hash(text.as_bytes()) == digest,
        "Unexpected revision of {}",
        path.display()
    );
    Ok(text)
}
fn run(command: &mut Command) -> Result<()> {
    let status = command
        .status()
        .with_context(|| format!("Could not run {command:?}"))?;
    ensure!(status.success(), "{command:?} failed with {status}");
    Ok(())
}
fn read(command: &mut Command) -> Result<String> {
    let out = command.output()?;
    ensure!(
        out.status.success(),
        "{command:?} failed. {}",
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?.trim().to_owned())
}
fn revision() -> Result<String> {
    read(&mut Command::new("native/id.sh"))
}
fn marker(dir: &Path, name: &str) -> Result<String> {
    let path = dir.join(name);
    let meta = path.symlink_metadata()?;
    ensure!(
        meta.is_file() && meta.len() <= 4096,
        "Invalid {name} marker"
    );
    Ok(fs::read_to_string(path)?.trim().to_owned())
}
const ID: &str = include_str!("../../native/engine-id");
const PARTS: &[&str] = &[
    "exl",
    "pacing",
    "mapping",
    "primitive",
    "formats",
    "renderer",
    "metal_state",
    "metal_helpers",
    "controls",
    "gl_state",
    "nvn_state",
    "vk_msl",
    "metal_ops",
    "kbd_mac",
    "metal_driver",
    "nvn_objects",
    "nvn_runtime",
    "front",
    "vk",
];
fn adapt(tree: &Path, unit: &str) -> Result<()> {
    for rel in [
        "dm",
        "dm/host",
        "dm/gfx",
        "dm/gfx/nvn",
        "dm/gfx/tex",
        "dm/gfx/vk",
        "dm/gfx/gl",
        "dm/gfx/nvn/include",
    ] {
        let dir = tree.join(rel);
        if let Ok(meta) = dir.symlink_metadata() {
            ensure!(meta.is_dir(), "No symlinked adapter directories");
        }
    }
    match unit {
        "gl_state" => gl_state::apply(tree),
        "nvn_state" => nvn_state::apply(tree),
        "vk_msl" => vk_msl::apply(tree),
        "metal_ops" => metal_ops::apply(tree),
        "kbd_mac" => kbd_mac::apply(tree),
        "metal_driver" => metal_driver::apply(tree),
        "nvn_objects" => nvn_objects::apply(tree),
        "nvn_runtime" => nvn_runtime::apply(tree),
        "front" => front::apply(tree),
        "vk" => vk::apply(tree),
        "dirty" => dirty::apply(tree),
        "exl" => exl::apply(tree),
        "metal_helpers" => metal_helpers::apply(tree),
        "mixer" => mixer::apply(tree),
        "controls" | "mapping" => controls::apply(tree, unit),
        "audio" | "video" => media::apply(tree, unit),
        "formats" | "renderer" | "pacing" | "primitive" | "metal_state" => {
            graphics::apply(tree, unit)
        }
        _ => bail!("Unknown component {unit}"),
    }
}
fn reusable(base: &Path, key: &str, stamp: &str) -> Result<()> {
    let tree = base.join("runtime").canonicalize()?;
    ensure!(
        tree.parent() == Some(base)
            && tree
                .file_name()
                .is_some_and(|n| n.as_encoded_bytes().starts_with(b"host-")),
        "Unknown runtime location"
    );
    ensure!(
        marker(&tree, ".feo-setup")? == key
            && marker(&tree, ".engine-id")? == ID.trim()
            && marker(&tree, ".feo-revision")? == stamp,
        "Host needs updating"
    );
    let archive = marker(&tree, ".feo-library")?;
    ensure!(
        archive.len() == 30
            && archive.starts_with("feo-")
            && archive.ends_with(".a")
            && archive.as_bytes()[4..28].iter().all(u8::is_ascii_hexdigit),
        "Invalid archive name"
    );
    let host = tree.join("dm/host");
    ensure!(
        hash(&fs::read(host.join(&archive))?)[..24] == archive[4..28],
        "Changed archive"
    );
    for &(name, relative) in components::COMPONENTS {
        let path = tree.join(relative);
        ensure!(
            path.symlink_metadata()?.is_file() && marker(&tree, name)? == hash(&fs::read(path)?),
            "Invalid {relative}"
        );
    }
    Ok(())
}
fn install(base: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(base)?;
    let meta = base.symlink_metadata()?;
    // SAFETY: getuid has no arguments or memory effects.
    ensure!(
        meta.is_dir() && meta.uid() == unsafe { libc::getuid() } && meta.mode() & 0o022 == 0,
        "Expected an owned, private application folder"
    );
    let base = base.canonicalize()?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(base.join("build.lock"))?;
    lock.try_lock()
        .context("Another setup or build is active")?;
    for name in ["python", "Games"] {
        let dir = base.join(name);
        fs::DirBuilder::new()
            .mode(0o700)
            .recursive(true)
            .create(&dir)?;
        ensure!(dir.symlink_metadata()?.is_dir(), "Invalid {name} directory");
    }
    feo_tools::sync::sync(&env::current_dir()?, false)?;
    let bin = base.join("python/bin");
    let python = bin.join("python3");
    run(Command::new("python3.14")
        .args(["-m", "venv"])
        .arg(base.join("python")))?;
    run(Command::new(&python).args([
        "-I",
        "-m",
        "pip",
        "install",
        "--disable-pip-version-check",
        "--only-binary=:all:",
        "lz4==4.4.5",
        "capstone==5.0.9",
        "fonttools==4.69.1",
        "zbic==1.0.1.post1",
    ]))?;
    let cpu = if read(Command::new("/usr/sbin/sysctl").args(["-n", "machdep.cpu.brand_string"]))?
        == "Apple M4 Max"
    {
        "apple-m4"
    } else {
        "apple-m1"
    };
    let stamp = revision()?;
    let sdk = read(Command::new("xcrun").arg("--show-sdk-build-version"))?;
    let rust = read(Command::new("rustc").arg("-V"))?;
    let key = format!("{stamp} {cpu} {sdk} {rust}");
    if reusable(&base, &key, &stamp).is_ok() {
        println!("Reusing verified {cpu} host and Rust runner");
        return Ok(());
    }
    let temp = tempfile::Builder::new().prefix("host-").tempdir_in(&base)?;
    let tree = temp.path();
    export::export(tree)?;
    ensure!(
        marker(tree, ".engine-id")? == ID.trim(),
        "Unrecognized host revision"
    );
    host::prepare(tree, cpu)?;
    let host = tree.join("dm/host");
    let path = env::var_os("PATH").context("Missing PATH")?;
    let search = env::join_paths(std::iter::once(bin).chain(env::split_paths(&path)))?;
    run(Command::new("make")
        .env("PATH", &search)
        .current_dir(&host)
        .args(["-s", "-j12", "gen/dmhost"]))?;
    run(Command::new(host.join("gen/dmhost"))
        .current_dir(&host)
        .arg("--check-tables"))?;
    services::validate(&host.join("gen/dmhost"))?;
    let syms = read(Command::new("nm").arg("-gmU").arg(host.join("gen/dmhost")))?;
    check_symbols(&syms).context("Invalid linked game host")?;
    staging::finish(&host.join("gen"))?;
    run(Command::new(python)
        .current_dir(tree)
        .env("PATH", search)
        .args(["-I", "scripts/build_ipa_from_nsp.py", "--help"])
        .stdout(std::process::Stdio::null()))?;
    ensure!(
        revision()? == stamp,
        "Native sources changed during compilation"
    );
    for (name, value) in [
        (".feo-cpu", cpu),
        (".feo-revision", &stamp),
        (".feo-setup", &key),
    ] {
        fs::write(tree.join(name), format!("{value}\n"))?;
    }
    for &(name, relative) in components::COMPONENTS {
        fs::write(tree.join(name), hash(&fs::read(tree.join(relative))?))?;
    }
    // Never remove the live target during unwinding, even after the link swap.
    symlink(tree.file_name().unwrap(), tree.join("publish"))?;
    let dir = temp.keep();
    if let Err(err) = fs::rename(dir.join("publish"), base.join("runtime")) {
        let _ = fs::remove_dir_all(dir);
        return Err(err.into());
    }
    println!("Installed {cpu} host and Rust game runner");
    Ok(())
}
fn publish(src: &Path, dst: &Path) -> Result<()> {
    ensure!(
        src.symlink_metadata()?.is_dir()
            && src.file_name() == dst.file_name()
            && src.extension().is_some_and(|s| s == "app"),
        "Invalid app staging paths"
    );
    match dst.symlink_metadata() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(fs::rename(src, dst)?),
        Ok(m) if m.is_dir() => {}
        _ => bail!("Invalid app destination"),
    }
    let src = CString::new(src.as_os_str().as_encoded_bytes())?;
    let dst = CString::new(dst.as_os_str().as_encoded_bytes())?;
    // SAFETY: both C strings remain alive for the synchronous Darwin call.
    if unsafe { libc::renamex_np(src.as_ptr(), dst.as_ptr(), libc::RENAME_SWAP) } != 0 {
        return Err(io::Error::last_os_error().into());
    }
    Ok(())
}
fn main() -> Result<()> {
    let args: Vec<PathBuf> = env::args_os().skip(1).map(PathBuf::from).collect();
    match args.as_slice() {
        [action, base] if action == Path::new("install") => install(base),
        [action, src, dst] if action == Path::new("publish") => publish(src, dst),
        [action, unit, dir] if action == Path::new("adapt") => {
            let dir = dir.canonicalize()?;
            ensure!(
                dir.starts_with(env::temp_dir().canonicalize()?) || dir.starts_with("/private/tmp"),
                "Expected an isolated test directory"
            );
            adapt(&dir, unit.to_str().context("Invalid component")?)
        }
        _ => bail!("Expected install BASE, publish SOURCE DEST, or adapt UNIT TEMP"),
    }
}
