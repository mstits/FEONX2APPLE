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
    crate::shader_finish::adapt(script)
}

fn adapt_reflect(script: &mut String) -> Result<()> {
    crate::shader_reflect::adapt(script)?;
    crate::ryu_resources::adapt(script)
}

const PASSES: &[Pass] = &[
    (
        "dmsh_reflect.py",
        "1404d258c8596b28e8f0982924eaf3de41b61361a39638a1af50e9e5a5934a72",
        adapt_reflect,
    ),
    (
        "shader_split.py",
        "441aec2a38b7fbdd236cae4e8a38c92cd4b9881b4d9b70c2f1192789eba2def5",
        crate::ryu_decode::adapt_split,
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
    let passes = concat!(
        include_str!("../../Cargo.lock"),
        include_str!("../../shader/Cargo.toml"),
        include_str!("../../shader/src/lib.rs"),
        include_str!("../../shader/src/alpha.rs"),
        include_str!("../../shader/src/atomic.rs"),
        include_str!("../../shader/src/fetch.rs"),
        include_str!("../../shader/src/finish.rs"),
        include_str!("../../shader/src/geometry.rs"),
        include_str!("../../shader/src/logic.rs"),
        include_str!("../../shader/src/reflect.rs"),
        include_str!("../../shader/src/vin.rs"),
        include_str!("../../shader/src/wide.rs"),
        include_str!("../../shader/src/batch.rs"),
        include_str!("../../shader/src/ryu_header.rs"),
        include_str!("../../shader/src/cache.rs"),
        include_str!("../../shader/src/groups.rs"),
        include_str!("../../shader/src/job_plan.rs"),
        include_str!("../../shader/src/ryu_decode.rs"),
        include_str!("../../shader/src/ryu_resources.rs"),
        include_str!("../../shader/src/ryu_geometry.rs"),
        include_str!("../../shader/src/feedback.rs"),
    );
    hash(format!("{passes}{}", crate::translator::revision()).as_bytes())
}

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let tools = tree.join("dm/gfx/tools");
    let path = tools.join("dmsh_abi.py");
    let mut abi = pinned(
        &path,
        "7fef7aa1ea3a2295abb3cb35ebcaa70ea72bdd7c254c2d393d95626b50b352aa",
    )?;
    abi.push_str(BRIDGE);
    crate::shader_groups::adapt_abi(&mut abi)?;
    crate::job_plan::adapt_abi(&mut abi)?;
    // code_form() ignores comments. Use a real assignment in the ABI
    // module shared by the per-shader fingerprint and the chain version.
    abi.push_str(&format!("_FEO_SHADER_REVISION = '{}'\n", revision()));
    fs::write(path, abi)?;
    for &(file, digest, adapt) in PASSES {
        let path = tools.join(file);
        let mut source = pinned(&path, digest)?;
        adapt(&mut source).with_context(|| format!("Adapting {file}"))?;
        if file != "shader_split.py" {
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
              'feo_module_output', 'feo_sp_adjust', 'feo_frame_plan', 'feo_driver_build', 'feo_driver_build_free',
              'feo_driver_romfs', 'feo_driver_romfs_free', 'feo_progress_open', 'feo_progress_apply',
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
