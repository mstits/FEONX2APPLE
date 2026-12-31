//! Leave SPIRV-Cross and ownership of its input vector in the C++ bridge.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const BRIDGE: &str = r#"extern "C" int feo_vk_prepare(const uint32_t *, size_t, void *, uint32_t *(*)(void *, size_t));

// No C++ exception may unwind through the Rust frame.
uint32_t *resize_words(void *ctx, size_t count) noexcept {
    auto &words = *static_cast<std::vector<uint32_t> *>(ctx);
    try {
        words.resize(count);
        return words.data();
    } catch (...) {
        return nullptr;
    }
}

"#;

const PREPARE: &str = r#"    std::vector<uint32_t> words;
    int status = feo_vk_prepare(raw, nwords, &words, resize_words);
    if (status != 1) {
        set_error(out, status < 0 ? "out of memory" : "malformed SPIR-V module");
        return 0;
    }

    try {
"#;

pub(crate) fn apply(tree: &Path) -> Result<()> {
    let path = tree.join("dm/gfx/vk/vk_spirv.cpp");
    let mut text = pinned(
        &path,
        "2241e3c0d717bdf2e289d9857db91036f525176e9b746484aba0e0a8ca5836d5",
    )?;
    for (start, end, replacement) in [
        ("#include <tuple>", "#include <utility>", ""),
        (
            "constexpr uint32_t SPIRV_MAGIC",
            "constexpr uint32_t LIMIT_BUFFER",
            "",
        ),
        ("bool validate_spirv(", "bool is_ident_char(", BRIDGE),
        (
            "    if (!validate_spirv(",
            "        spirv_cross::CompilerMSL probe(",
            PREPARE,
        ),
    ] {
        let from = text.find(start).context("Missing Vulkan SPIR-V start")?;
        let to = from
            + text[from..]
                .find(end)
                .context("Missing Vulkan SPIR-V end")?;
        text.replace_range(from..to, replacement);
    }
    fs::write(path, text)?;
    Ok(())
}
