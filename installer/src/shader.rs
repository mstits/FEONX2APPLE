//! Install the Metal passes in the private Mac export. Both the worker cache
//! and the host chain must change when a Rust transformation changes.
use crate::{hash, pinned, run};
use anyhow::{Context, Result};
use std::{fs, path::Path, process::Command};

type Pass = (&'static str, &'static str, fn(&mut String) -> Result<()>);
fn adapt_build(script: &mut String) -> Result<()> {
    crate::shader_batch::adapt(script)?;
    crate::ryu_decode::adapt(script)?;
    crate::shader_header::adapt(script)?;
    crate::ryu_geometry::adapt(script)?;
    crate::feedback::adapt(script)?;
    crate::shader_groups::adapt(script)?;
    crate::job_plan::adapt(script)?;
    crate::cache::adapt(script)?;
    crate::shader_finish::adapt(script)?;
    crate::shader_build::adapt(script)?;
    crate::shader_wrap::adapt_build(script)?;
    crate::shader_compiler::adapt(script)?;
    crate::shader_cache_stage::adapt(script)?;
    crate::shader_compile_stages::adapt(script)?;
    crate::shader_mesh_output::adapt(script)
}

fn adapt_reflect(script: &mut String) -> Result<()> {
    crate::shader_reflect::adapt(script)?;
    crate::ryu_resources::adapt(script)?;
    crate::shader_pools::adapt(script)
}

fn adapt_rewrite(script: &mut String) -> Result<()> {
    crate::shader_rewrite::adapt(script)?;
    crate::shader_storage::adapt(script)?;
    crate::shader_discard::adapt(script)?;
    crate::shader_loops::adapt(script)?;
    crate::shader_guards::adapt(script)?;
    crate::shader_fragment::adapt(script)
}

const PASSES: &[Pass] = &[
    (
        "dmsh_facts.py",
        "43fb6fc8c654e0f4ce0c989cdbb771cd24fae700c96e461f81f7b5b009a1cae2",
        crate::shader_facts::adapt,
    ),
    (
        "dmsh_wrap.py",
        "ccb21b18b7b3ca4571a092e866f4e881e43e5327e15a7dbab92abf63da6c7a1a",
        crate::shader_wrap::adapt,
    ),
    (
        "c1_guard.py",
        "76a59f3cae935f50a9041a08cd5fa1ecf867f225acc1d44429d9c6951b68b0b4",
        crate::shader_extent::adapt_guard,
    ),
    (
        "cb_extent.py",
        "22c7a55a77af45d018fd63be05f914d684ab692453d06b993fcd99463a503566",
        crate::shader_extent::adapt,
    ),
    (
        "dmsh_entry.py",
        "b195d27d7845b0929a848c8013afcbc17204f8209afee52eacd9514360923606",
        crate::shader_entry::adapt,
    ),
    (
        "dmsh_meshstage.py",
        "a6b390a67b8c3feb79fcb7b0ebbd98a5dba98ea9e9e5c72ce00b89c8ffd8b7dd",
        crate::shader_meshstage::adapt,
    ),
    (
        "dmsh_metalwa.py",
        "c3323db96fa336db57ee4aaaf02ed799620895a7bb4f6772bcecd963623cbd95",
        crate::shader_metalwa::adapt,
    ),
    (
        "dmsh_pull.py",
        "6aa216825aa4e1e032fd0a992b5572a3be26c3f884bf859203240086ae7e3106",
        crate::shader_pull::adapt,
    ),
    (
        "dmsh_rewrite.py",
        "7114d0fca4e291535c81f2a9887e802766e4b6b66f978a168e3058f44431c8d3",
        adapt_rewrite,
    ),
    (
        "dmsh_side.py",
        "267f5a154e1af6cc27abcd74e5c160007fc739e8cd0b85baf4d6ce9cac1956bf",
        crate::shader_side::adapt,
    ),
    (
        "dmsh_reflect.py",
        "1404d258c8596b28e8f0982924eaf3de41b61361a39638a1af50e9e5a5934a72",
        adapt_reflect,
    ),
    (
        "idcl.py",
        "c7f933594d3c1f791b4eece0d18cc885212c64ea9b19e3eda9a3f6cd7d048eaa",
        crate::split_resources::idcl,
    ),
    (
        "idtech_res.py",
        "1a3cc124cd86bc63a9ec070f2862c16bf9f7016d2c6a14f08195752f8278c845",
        crate::split_resources::idtech_res,
    ),
    (
        "tiger.py",
        "05c07135532a877f35a97b3a4d72a4b0a7d384886dabc500b77429118b43c3ba",
        crate::split_resources::tiger,
    ),
    (
        "lspk.py",
        "099919bf046ba780efcd54f4c0f2f8c5ccd69a6ef850322ea174e6aebd73228d",
        crate::split_indexed::lspk,
    ),
    (
        "mvgl.py",
        "ca3500427348b3ece57a4efd35b8982f2e23623a461f4510b4a6a9e90ef2729f",
        crate::split_indexed::mvgl,
    ),
    (
        "ttdat.py",
        "55a162c95752791fbd096fcd6e4d4a5ccdf5a6a85f100ac1bda97a429d6cbcc9",
        crate::split_indexed::ttdat,
    ),
    (
        "unityfs.py",
        "986e022febcf2efac9b68cfca6640b7c15e5b1e783473501c7faf4a645ecdd6e",
        crate::split_unity::helpers,
    ),
    (
        "shader_split.py",
        "441aec2a38b7fbdd236cae4e8a38c92cd4b9881b4d9b70c2f1192789eba2def5",
        crate::shader_split::adapt,
    ),
    (
        "dmsh_alpha.py",
        "1b55d90ad86f26cfb2002115c0a871fac5820cc02815e503595aac98c30c33e8",
        crate::shader_alpha::adapt,
    ),
    (
        "dmsh_atomic.py",
        "0dd3d6e6507371912c2fae2d9ce5b8df535bcc4a56be84c5483bd84c1f8f3fe5",
        crate::shader_atomic::adapt,
    ),
    (
        "dmsh_fetch.py",
        "abc54f2e75100d60b95f26c19de5e6e39b48fcdeb7a3acf855634f6e0b927aff",
        crate::shader_fetch::adapt,
    ),
    (
        "dmsh_geometry.py",
        "186de3dafdb0e283d03e91be8556094c1371b3d6b43952b4a94aa454b1935ef0",
        crate::shader_geometry::adapt,
    ),
    (
        "dmsh_logic.py",
        "29dc14276c25b045c60a410b016fe1a972ad59e0a7e84c7a5f5ac1b0e3f0c3eb",
        crate::shader_logic::adapt,
    ),
    (
        "dmsh_vin.py",
        "c17d1e88e2764bfdad491b86135f1397d420757d6ef6d31460b2a8d617c2aa78",
        crate::shader_vin::adapt,
    ),
    (
        "dmsh_wide.py",
        "8ed441e7c5e0f93969c968438feafde7a29e70a883f0d8d6ba962d80a8c85903",
        crate::shader_wide::adapt,
    ),
    (
        "dmsh_chain.py",
        "cfc3e69ab2ca69c7803720d6ef37ee621ae211690320a4d9990d97ed355be7af",
        crate::shader_chain::adapt,
    ),
    (
        "dmsh_ampere.py",
        "1594fe3657e734f717bc8ce0e63c1d818ee079d8e2756df4c5ae02fc8a3bdfb9",
        crate::shader_ampere::adapt,
    ),
    (
        "dmsh_pvm.py",
        "99c70fd754c0514c9583c2d449ead1b7f2bc1e713849d941a062c96c68fe1c8b",
        crate::shader_pvm::adapt,
    ),
    (
        "dmsh_tess.py",
        "4c374d390963cc1e43108adb79b6fbdbf87083a8eb7077b2a292e056380bb4f4",
        crate::shader_tess::adapt,
    ),
    (
        "dmsh_mesh.py",
        "870f348f6cfedc8194e5f316bdbd444f5e21e451d99e09e088e8b2c5277b70e0",
        crate::shader_mesh::adapt,
    ),
    (
        "dmsh_mtlcache.py",
        "1c44715ecf7f813ce1c7649ce000ea18e53f3ad61dcb576d85b924f3a6e01a69",
        crate::shader_mtlcache::adapt,
    ),
    (
        "dmsh_pch.py",
        "a8e7fc2420bfdd6f999c7549703c5f0e5cfed63abaf9c4736a488b4abaf6a825",
        crate::shader_pch::adapt,
    ),
    (
        "dmsh_rt.py",
        "6a12e7a5262c131c04ffcc7cf393c34ef4a8bcfd08d8f5806f89ee66fcddff59",
        crate::shader_rt::adapt,
    ),
    (
        "dmsh_rt_build.py",
        "70b3ad2a5ce2e7f2d65e18eafaf825a1b67e3576437304093ddaaeea419312f3",
        crate::shader_rt_build::adapt,
    ),
    (
        "dmsh_rt_compile.py",
        "b1578a3683c92429ca32cbb627a280f84a4f353f335e0947805487e903b2816d",
        crate::shader_rt_compile::adapt,
    ),
    (
        "dmsh_build.py",
        "03a896b6aedf4c47a61850075da8d5fde09d0868df09b5f8988280fd81893fdf",
        adapt_build,
    ),
];
const BRIDGE: &str = r#"

def _feo_load_shader():
    import ctypes, json
    from pathlib import Path
    lib = ctypes.CDLL(str(Path(__file__).resolve().parents[2] / 'mac/libfeo_shader.dylib'))
    lib.feo_shader_transform.argtypes = (ctypes.c_char_p, ctypes.c_size_t)
    lib.feo_shader_transform.restype = ctypes.c_void_p
    lib.feo_shader_free.argtypes = (ctypes.c_void_p,)
    lib.feo_shader_free.restype = None

    def transform(stage, action, **fields):
        payload = json.dumps([stage, action, fields], ensure_ascii=False, allow_nan=False, separators=(',', ':')).encode()
        raw = lib.feo_shader_transform(payload, len(payload))
        if not raw:
            raise RuntimeError('Rust shader pass failed')
        try:
            success, value = json.loads(ctypes.string_at(raw))
        finally:
            lib.feo_shader_free(raw)
        if not success:
            raise ValueError(value)
        return value

    sph = (ctypes.c_char_p, ctypes.c_size_t)
    mask_type = ctypes.c_ubyte * 32
    lib.feo_shader_pixel.argtypes = sph + sph
    lib.feo_shader_pixel.restype = ctypes.c_uint64
    lib.feo_shader_reads.argtypes = (*sph, ctypes.POINTER(ctypes.c_ubyte))
    lib.feo_shader_reads.restype = ctypes.c_bool
    lib.feo_shader_local.argtypes = sph
    lib.feo_shader_local.restype = ctypes.c_uint32

    def pixel(code, ctl=b''):
        header, control = bytes(code[:0x50]), bytes(ctl[:0x719])
        return lib.feo_shader_pixel(header, len(header), control, len(control))

    def reads(code):
        header, masks = bytes(code[:0x38]), mask_type()
        if not lib.feo_shader_reads(header, len(header), masks):
            raise IndexError('index out of range')
        return {i: mask for i, mask in enumerate(masks) if mask}

    def local(code):
        header = bytes(code[:16])
        return lib.feo_shader_local(header, len(header))

    transform.pixel = pixel
    transform.reads = reads
    transform.local = local

    size = ctypes.c_size_t
    layout_type = size * 3
    lib.feo_shader_vertex_ab.argtypes = (ctypes.c_void_p, size, ctypes.c_char_p, size, ctypes.POINTER(size))
    lib.feo_shader_vertex_ab.restype = ctypes.c_int
    lib.feo_shader_compute_exit.argtypes = (ctypes.c_char_p, size, size)
    lib.feo_shader_compute_exit.restype = ctypes.c_bool

    def link_vertex(code, ctl):
        scratch, control, layout = bytearray(code), bytes(ctl), layout_type()
        ptr = ctypes.byref(ctypes.c_char.from_buffer(scratch))
        status = lib.feo_shader_vertex_ab(ptr, len(scratch), control, len(control), layout)
        if status != 1: return status, None
        length, start, end = layout
        return status, (bytes(memoryview(scratch)[:length]), code[start:end])

    def compute_exit(code, c1):
        data = bytes(code)
        return lib.feo_shader_compute_exit(data, len(data), c1)

    transform.vertex_ab = link_vertex
    transform.compute_exit = compute_exit

    buf = (ctypes.c_char_p, ctypes.c_size_t)
    lib.feo_feedback.argtypes = buf + buf + (ctypes.c_bool,)
    lib.feo_feedback.restype = ctypes.c_void_p

    def feedback(data, tf=None, geometry=False):
        table = None if tf is None else json.dumps(tf).encode()
        raw = lib.feo_feedback(data, len(data), table, len(table) if table else 0, geometry)
        if not raw: raise RuntimeError('Rust feedback pass failed')
        try:
            result = ctypes.string_at(raw)
        finally:
            lib.feo_shader_free(raw)
        if result.startswith(b'!'): raise ValueError(result[1:].decode())
        return json.loads(result) if tf is None else result.decode()

    transform.feedback = feedback

    lib.feo_shader_gs_slice.argtypes = (ctypes.c_char_p, ctypes.c_size_t)
    lib.feo_shader_gs_slice.restype = ctypes.c_uint64
    lib.feo_shader_lane.argtypes = (ctypes.c_char_p, ctypes.c_size_t, ctypes.POINTER(ctypes.c_size_t))
    lib.feo_shader_lane.restype = ctypes.c_void_p
    lib.feo_shader_lane_free.argtypes = (ctypes.c_void_p, ctypes.c_size_t)
    lib.feo_shader_lane_free.restype = None

    def gs_slice(glsl):
        data = glsl.encode()
        value = lib.feo_shader_gs_slice(data, len(data))
        return {'loc': value >> 8, 'comp': chr(value & 255)} if value else None

    def single_lane(data):
        count = ctypes.c_size_t()
        addr = lib.feo_shader_lane(data, len(data), ctypes.byref(count))
        if not addr: return None
        try:
            return ctypes.string_at(addr, count.value * 4)
        finally:
            lib.feo_shader_lane_free(addr, count)

    transform.gs_slice = gs_slice
    transform.single_lane = single_lane

    cache_ptrs = ctypes.c_char_p * 9
    cache_sizes = ctypes.c_size_t * 9
    cache_hashes = ctypes.c_ubyte * 64
    cache_range = ctypes.c_size_t * 2
    lib.feo_shader_cache_key.argtypes = (cache_ptrs, cache_sizes, cache_hashes)
    lib.feo_shader_cache_key.restype = ctypes.c_bool
    lib.feo_shader_cache_chain.argtypes = (ctypes.c_char_p, ctypes.c_size_t, cache_range)
    lib.feo_shader_cache_chain.restype = ctypes.c_bool

    def cache_key(*fields):
        hashes = cache_hashes()
        if len(fields) != 9 or not lib.feo_shader_cache_key(
                cache_ptrs(*fields), cache_sizes(*map(len, fields)), hashes):
            raise ValueError('Invalid shader cache key inputs')
        result = bytes(hashes).hex()
        return result[:64], result[64:]

    def cache_chain(data, chain):
        span = cache_range()
        if not lib.feo_shader_cache_chain(data, len(data), span): return data
        return data[:span[0]] + chain.encode() + data[span[1]:]

    transform.cache_key = cache_key
    transform.cache_chain = cache_chain


    return transform


_feo_shader = _feo_load_shader()
del _feo_load_shader
"#;

fn revision() -> String {
    hash(
        concat!(
            env!("FEO_SHADER_INPUTS"),
            env!("FEO_RYU_INPUTS"),
            env!("FEO_LIVE_INPUTS")
        )
        .as_bytes(),
    )
}

fn shared_decoders(tree: &Path) -> Result<()> {
    let path = tree.join("dm/tools/decomp.py");
    let mut script = pinned(
        &path,
        "bb40e7fd4ba68f32da596d247ee4aec5886707794ba71052c241f909344db9c4",
    )?;
    crate::split_decomp::helper(&mut script, env!("FEO_SHADER_INPUTS"))?;
    fs::write(path, script)?;

    let path = tree.join("dm/tools/tool_inputs.py");
    let mut inputs = pinned(
        &path,
        "2b8d06dd82cc1ea18dd1d4684450673ec6efb995581b46f9a50374bdab93cfa9",
    )?;
    crate::shader_split::section(
        &mut inputs,
        "    # The import walker follows flat modules.",
        "        repo / 'dm/gfx/tools/lzham_api.cpp',",
        "    # EASF is a package. LZHAM compiles native sources on demand.\n    native_src = [\n",
    )?;
    fs::write(path, inputs)?;
    for (path, digest) in [
        (
            "dm/gfx/tools/yaz0.c",
            "8468a2a079a828e4e8df7ffdd48bf21f6481d182920123c84cd2ba58577b2f59",
        ),
        (
            "dm/tools/native_c.py",
            "f3acbcccb40c240a9221f11d4981b5b727f9b02db30968c88c12a30fd2b9ce62",
        ),
    ] {
        let file = tree.join(path);
        pinned(&file, digest)?;
        fs::remove_file(file)?;
    }
    Ok(())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    shared_decoders(tree)?;
    let tools = tree.join("dm/gfx/tools");
    crate::shader_dryrun::apply(&tools)?;
    crate::shader_live::apply(&tools)?;
    crate::shader_ios::apply(tree)?;
    let path = tools.join("dmsh_abi.py");
    let mut abi = pinned(
        &path,
        "7fef7aa1ea3a2295abb3cb35ebcaa70ea72bdd7c254c2d393d95626b50b352aa",
    )?;
    abi.push_str(BRIDGE);
    crate::shader_vk::apply(&tools, &mut abi)?;
    crate::shader_vk_gro::apply(&tools)?;
    crate::shader_groups::adapt_abi(&mut abi)?;
    crate::job_plan::adapt_abi(&mut abi)?;
    crate::shader_ampere::adapt_abi(&mut abi)?;
    crate::shader_mtlcache::adapt_abi(&mut abi)?;
    crate::shader_side::adapt_abi(&mut abi)?;
    crate::shader_abi::adapt_abi(&mut abi)?;
    // code_form() ignores comments. Use a real assignment in the ABI
    // module shared by the per-shader fingerprint and the chain version.
    abi.push_str(&format!("_FEO_SHADER_REVISION = '{}'\n", revision()));
    fs::write(path, abi)?;
    for &(file, digest, adapt) in PASSES {
        let path = tools.join(file);
        let mut source = pinned(&path, digest)?;
        adapt(&mut source).with_context(|| format!("Adapting {file}"))?;
        if !matches!(
            file,
            "shader_split.py"
                | "idcl.py"
                | "idtech_res.py"
                | "tiger.py"
                | "lspk.py"
                | "mvgl.py"
                | "ttdat.py"
                | "unityfs.py"
                | "c1_guard.py"
                | "cb_extent.py"
                | "dmsh_chain.py"
                | "dmsh_rt.py"
                | "dmsh_rt_build.py"
                | "dmsh_rt_compile.py"
        ) {
            source.insert_str(0, "from dmsh_abi import _feo_shader\n");
        }
        fs::write(path, source)?;
    }
    let python = tree
        .parent()
        .context("Missing installer base")?
        .join("python/bin/python3");
    // Fail before publishing a runtime with an unloadable Mach-O image.
    run(Command::new(&python)
        .env_clear()
        .args([
            "-I",
            "-S",
            "-B",
            "-c",
            r#"
import ctypes, sys
sys.path.insert(0, sys.argv[1])
from dmsh_abi import _feo_shader
if _feo_shader('atomic', '_split_args', source='a, f(1,2)') != ['a', 'f(1,2)']:
    raise ValueError('Invalid Metal pass result')
loader = ctypes.CDLL(sys.argv[2])
for entry in ('feo_module_open', 'feo_module_read', 'feo_module_close', 'feo_module_info', 'feo_module_pages',
              'feo_module_output', 'feo_sp_adjust', 'feo_frame_plan', 'feo_driver_build', 'feo_driver_build_free', 'feo_driver_formats',
              'feo_driver_romfs', 'feo_driver_romfs_free', 'feo_progress_open', 'feo_progress_apply',
              'feo_msl_trailer', 'feo_msl_trailer_free',
              'feo_progress_close', 'feo_capture_plan', 'feo_capture_free', 'feo_profile_lookup', 'feo_profile_free'):
    getattr(loader, entry)
"#,
        ])
        .arg(&tools)
        .arg(tree.join("dm/mac/libfeo_module.dylib")))?;
    run(Command::new(python)
        .env_clear()
        .args(["-I", "-S", "-B"])
        .arg(tools.join("dmsh_chain.py"))
        .arg("--header"))?;
    Ok(())
}

/// Setup is the only writer of the header compiled into the installed host.
/// A command-line override cannot update the host's embedded tag.
pub(crate) fn adapt_driver(driver: &mut String) -> Result<()> {
    let start = driver
        .find("def chain_header(py, repo, env, logs):")
        .context("Missing driver shader chain check")?;
    let end = start
        + driver[start..]
            .find("CHAIN_TABLES = (")
            .context("Missing shader table boundary")?;
    driver.replace_range(start..end,r#"def chain_header(py, repo, env, logs):
    r = subprocess.run([str(py), '-I', '-S', '-B', str(repo / 'dm/gfx/tools/dmsh_chain.py')], env=env, capture_output=True, text=True)
    if r.returncode:
        raise BuildError(f'Cannot check the installed shader version: {r.stderr.strip()[-500:]}')
    version = r.stdout.strip()
    if not re.fullmatch('[0-9a-f]{12}', version) or chain_of(repo) != version:
        raise BuildError('Shader options or sources disagree with the installed Mac host. Restore default translation options or rerun setup.')


"#);
    Ok(())
}
