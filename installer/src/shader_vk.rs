//! Use the shader dylib's byte API. Layer cache keys include the transitive
//! Python imports, so keeping the dmsh_abi import visible also records the
//! Rust pass revision. Avoid JSON and Python integer conversion on input.
use anyhow::{Context, Result, ensure};
use std::{fs, path::Path};

const SOURCE: &str = "vk_shaders.py";
const PIN: &str = "90b0717f720f504535b9da27243832a00ac899db8f738e2c9ca645666ed55d47";

const GEOM: &str = "vk_geom.py";
const GEOM_PIN: &str = "5a94d3ef69c84c164ac2da470cb5c8768d1621ba0d96c44ef329c9b809bf2ebf";

const ABI: &str = r#"
    vk = lib.feo_vk_words
    vk.argtypes = (ctypes.c_char_p, ctypes.c_size_t, ctypes.c_ubyte,
                   ctypes.POINTER(ctypes.c_void_p), ctypes.POINTER(ctypes.c_size_t))
    vk.restype = ctypes.c_int
    vk_free = lib.feo_vk_words_free
    vk_free.argtypes = (ctypes.c_void_p, ctypes.c_size_t)
    vk_free.restype = None

    def vk_words(data, flags):
        import struct
        if not isinstance(data, bytes): data = bytes(data)
        if not flags: return vk(data, len(data), 0, None, None) == 1
        out, count = ctypes.c_void_p(), ctypes.c_size_t()
        code = vk(data, len(data), flags, ctypes.byref(out), ctypes.byref(count))
        if code < 0:
            raise ValueError({-2: 'SPIR-V instruction length 0',
                              -3: 'RenderDragon integer vertex input has a use other than OpLoad',
                              -4: 'SPIR-V identifier bound overflow'}.get(code, 'Truncated SPIR-V module'))
        if code:
            try: data = ctypes.string_at(out, count.value * 4)
            finally: vk_free(out, count)
        return list(struct.unpack(f'<{len(data)//4}I', data))

    transform.vk_words = vk_words

    mesh = lib.feo_vk_mesh
    mesh.argtypes = (ctypes.c_void_p, ctypes.c_size_t, ctypes.c_uint32,
                     ctypes.POINTER(ctypes.c_void_p), ctypes.POINTER(ctypes.c_size_t),
                     ctypes.POINTER(ctypes.c_uint32))
    mesh.restype = ctypes.c_void_p

    def vk_mesh(words, geom_set):
        import array, struct
        src = array.array('I', words)
        out, count, info = ctypes.c_void_p(), ctypes.c_size_t(), (ctypes.c_uint32 * 5)()
        ptr, size = src.buffer_info()
        error = mesh(ptr, size, geom_set, ctypes.byref(out), ctypes.byref(count), info)
        if error:
            try: return None, ctypes.string_at(error).decode()
            finally: lib.feo_shader_free(error)
        try: data = ctypes.string_at(out, count.value * 4)
        finally: vk_free(out, count)
        return list(struct.unpack(f'<{count.value}I', data)), info

    transform.vk_mesh = vk_mesh
"#;

const LOWER: &str = r#"def lower_geometry_to_mesh(words, *, geom_set=7):
    module, info = _feo_shader.vk_mesh(words, geom_set)
    if module is None: return None, info
    return module, GeomInfo(info[0], ('points', 'lines', 'triangles')[info[1]-1], *info[2:])
"#;

const MODULE: &str = r#"from dmsh_abi import _feo_shader


def whole_module(data, start, end):
    return 0 <= start <= end <= len(data) and _feo_shader.vk_words(data[start:end], 0)


"#;

const PREPARE: &str = r#"def _vk_words(data, flags):
    try: return _feo_shader.vk_words(data, flags)
    except ValueError as exc: red(str(exc))


def fix_strides(words): return _vk_words(struct.pack(f'<{len(words)}I', *words), 1)
def strip_fn_names(words): return _vk_words(struct.pack(f'<{len(words)}I', *words), 2)
def unsigned_bone_indices(words): return _vk_words(struct.pack(f'<{len(words)}I', *words), 4)


"#;

const WORDS: &str = r#"def shader_words(source):
    _, path, data = source
    if len(data) % 4: red(f'{path}: SPIR-V length {len(data)} is not a multiple of 4')
    return _vk_words(data, 7 if '.material.bin@' in path else 3)


"#;

pub(crate) fn apply(tools: &Path, abi: &mut String) -> Result<()> {
    let path = tools.join(SOURCE);
    let mut script = crate::pinned(&path, PIN)?;
    let geom = tools.join(GEOM);
    let source = crate::pinned(&geom, GEOM_PIN)?;
    // Preserve the public SPIR-V constants, topology maps and GeomInfo
    // used by callers. Only the lowering implementation moves to Rust.
    let prelude = source
        .split_once("def _inst(")
        .context("Geometry lowering")?
        .0;
    let (imports, metadata) = prelude
        .split_once("import struct")
        .context("Geometry imports")?;
    let module = format!("{imports}from dmsh_abi import _feo_shader{metadata}{LOWER}");
    for (first, next, body) in [
        ("def whole_module(", "def bgfx_modules(", MODULE),
        ("def fix_strides(", "def entry_args(", PREPARE),
        (
            "def strip_fn_names(words):\n",
            "def has_duplicate_input_locations(",
            "",
        ),
        ("def shader_words(", "def shader_entries(", WORDS),
    ] {
        let start = script
            .find(first)
            .with_context(|| format!("Missing {first}"))?;
        let end = script[start..]
            .find(next)
            .with_context(|| format!("Missing {next}"))?;
        script.replace_range(start..start + end, body);
    }
    crate::shader_vk_viewport::adapt(&mut script, abi)?;
    crate::shader_vk_layout::adapt(&mut script)?;
    crate::shader_vk_containers::adapt(&mut script, abi)?;
    let marker = "    return transform\n";
    ensure!(abi.matches(marker).count() == 1, "Unexpected shader bridge");
    abi.insert_str(abi.find(marker).unwrap(), ABI);
    fs::write(geom, module)?;
    fs::write(path, script)?;
    Ok(())
}

#[test]
#[ignore = "requires the pinned Vulkan tool"]
fn pinned_worker() -> Result<()> {
    let base = tempfile::tempdir()?;
    let path = base.path().join(SOURCE);
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine/dm/gfx/tools")
            .join(SOURCE),
        &path,
    )?;
    let geom = base.path().join(GEOM);
    fs::copy(
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../engine/dm/gfx/tools")
            .join(GEOM),
        &geom,
    )?;
    let mut abi = "    return transform\n".to_owned();
    apply(base.path(), &mut abi)?;
    let script = fs::read_to_string(&path)?;
    for function in [
        "whole_module",
        "fix_strides",
        "strip_fn_names",
        "unsigned_bone_indices",
        "shader_words",
    ] {
        assert_eq!(script.matches(&format!("def {function}(")).count(), 1);
    }
    let module = fs::read_to_string(&geom)?;
    assert!(module.contains("class GeomInfo:") && module.contains("_feo_shader.vk_mesh("));
    // The upstream header test checks Python against spirv.hpp. Check
    // the Rust analyzer and emitter against those same public values.
    let mut checked = 0;
    for line in include_str!("../../shader/src/vk_interface.rs").lines() {
        let Some((name, value)) = line.split_once(": u32 = ") else {
            continue;
        };
        let Some((_, name)) = name.rsplit_once("const ") else {
            continue;
        };
        let value = value.trim_end_matches(';').parse::<u32>()?;
        let expected = format!("{name} = {value}");
        assert!(module.lines().any(|l| l == expected), "{expected}");
        checked += 1;
    }
    assert!(checked >= 96);
    assert!(!module.contains("def _inst("));
    assert!(apply(base.path(), &mut abi).is_err());
    Ok(())
}
