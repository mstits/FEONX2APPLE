//! Preserve the Python worker's tuple, byte-name and generator contracts.
//! entry_args stays a Python regex so callers can still get a real Match.
//! The Vulkan translation path uses the native MSL pass instead.
use anyhow::{Context, Result, ensure};

const ABI: &str = r#"
    import array
    view_module = lib.feo_vk_viewport
    view_module.argtypes = (ctypes.c_char_p, ctypes.c_void_p, ctypes.c_size_t, ctypes.c_uint32,
                            ctypes.c_uint32, ctypes.c_char_p, ctypes.c_size_t)
    view_module.restype = ctypes.c_void_p

    def vk_viewport(action, words, model=0, function=0, name=b''):
        data = array.array('I', words)
        address, count = data.buffer_info()
        raw = view_module(action.encode(), address, count, model, function, name, len(name))
        if not raw: raise RuntimeError('Rust Vulkan analysis failed')
        try: success, result = json.loads(ctypes.string_at(raw))
        finally: lib.feo_shader_free(raw)
        if not success: raise ValueError(result)
        return result

    transform.vk_viewport = vk_viewport
"#;

const VIEWPORT: &str = r#"def _vk_view(action, words, **fields):
    try: return _feo_shader.vk_viewport(action, words, **fields)
    except ValueError as exc:
        msg = str(exc)
        if msg == 'malformed SPIR-V instruction length': red(msg)
        if msg == 'tuple index out of range': raise IndexError(msg) from None
        if msg == 'Unterminated entry name': raise StopIteration from None
        if msg.startswith('Missing pointer '): raise KeyError(int(msg.split()[-1])) from None
        raise


def spv_ops(words):
    ops, complete = _vk_view('ops', words)
    for op, start, end in ops: yield op, tuple(words[start:end])
    if not complete: red('malformed SPIR-V instruction length')


def entry_interface(entry):
    return entry[_vk_view('interface', entry):]


def geometry_viewport(words): return _vk_view('geometry', words)
def instance_locations(words): return _vk_view('instances', words)
def has_duplicate_input_locations(words): return _vk_view('duplicate', words)


def viewport_variant(src, key, location):
    return _feo_shader('vk_viewport', 'variant', src=src, key=key, location=str(location))


"#;

const ENTRIES: &str = r#"def shader_entries(words):
    return [(model, func, bytes(name)) for model, func, name in _vk_view('entries', words)]


def only_entry(words, entry):
    model, func, name = entry
    out = words[:5]
    for start, end in _vk_view('only', words, model=model, function=func, name=name):
        out.extend(words[start:end])
    return out


def tess_control_mode(words, entry):
    (points,), domain, partition, winding = _vk_view('tess', words, function=entry)
    return points, domain, partition, winding


"#;

pub(crate) fn adapt(script: &mut String, abi: &mut String) -> Result<()> {
    // shader_vk has already relocated strip_fn_names to the binary bridge.
    ensure!(
        script.contains("    ops = list(spv_ops(words))") && script.contains("def _vk_words("),
        "Unexpected Vulkan viewport worker"
    );
    for (first, next, body) in [
        ("def spv_ops(", "def shader_words(", VIEWPORT),
        ("def shader_entries(", "def tess_layout(", ENTRIES),
    ] {
        ensure!(
            script.matches(first).count() == 1 && script.matches(next).count() == 1,
            "Unexpected boundary for {first}"
        );
        let start = script
            .find(first)
            .context("Missing Vulkan viewport start")?;
        let end = script[start..]
            .find(next)
            .context("Missing Vulkan viewport end")?;
        script.replace_range(start..start + end, body);
    }
    let marker = "    return transform\n";
    ensure!(abi.matches(marker).count() == 1, "Unexpected shader bridge");
    abi.insert_str(abi.find(marker).context("Missing shader bridge")?, ABI);
    Ok(())
}
