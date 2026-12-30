//! Bind the staged Metal host to Rust. Validate every pinned input for a unit
//! before making any edits. Unknown headers or drifted anchors fail closed.
use crate::pinned;
use anyhow::{Context, Result, bail, ensure};
use std::{fs, path::Path};

pub fn apply(tree: &Path, unit: &str) -> Result<()> {
    let gfx = tree.join("dm/gfx");
    let nvn = gfx.join("nvn");
    match unit {
        "renderer" => renderer(&nvn),
        "formats" => formats(&nvn),
        "metal" => metal(&gfx),
        "pacing" => pacing(&nvn),
        "primitive" => primitive(&nvn),
        _ => bail!("Unknown graphics unit {unit}"),
    }
    .with_context(|| format!("Preparing {unit} for the Metal host"))
}

fn anchor(s: &str, token: &str) -> Result<usize> {
    s.find(token)
        .with_context(|| format!("Missing source anchor {token:?}"))
}

// Replace [from, until) in a pinned source file, leaving the last anchor.
fn splice(s: &mut String, from: &str, until: &str, body: &str) -> Result<()> {
    let start = anchor(s, from)?;
    let end = start + anchor(&s[start..], until)?;
    s.replace_range(start..end, body);
    Ok(())
}

fn replace_once(s: &mut String, before: &str, after: &str) -> Result<()> {
    let start = anchor(s, before)?;
    let end = start + before.len();
    ensure!(
        !s[end..].contains(before),
        "Ambiguous source anchor {before:?}"
    );
    s.replace_range(start..end, after);
    Ok(())
}

const FORMATS: &str = "extern int rb_packed_shift(int);
extern int rgb3_comp_bytes(int);
extern uint32_t rgb3_alpha_bits(int);
extern void rb_swap_rows(uint8_t *, size_t, size_t, size_t, size_t, size_t, int);
extern void rgb3_expand_rows(uint8_t *, size_t, size_t, size_t, size_t, size_t, int, uint32_t);
extern void rgb3_pack_rows(uint8_t *, size_t, size_t, const uint8_t *, size_t, size_t,
                            size_t, size_t, size_t, int);
";

fn formats(nvn: &Path) -> Result<()> {
    let path = nvn.join("nvn_mtl.m");
    let mut src = pinned(
        &path,
        "60d632e57b6019be4407275f59c4763a348edd7e1b157b28f2cbd5df3591a619",
    )?;
    splice(
        &mut src,
        "static int rb_packed_shift(int f) {",
        "// A zero-copy buffer over [addr, addr + len)",
        FORMATS,
    )?;
    Ok(fs::write(path, src)?)
}

const METAL_REQUEST: &str = r#"} deswz_params_t;

typedef struct {
    size_t src_off, src_available, dst_off, dst_available, pitch, image;
    uint32_t level, first, count;
    int32_t sparse;
} feo_gpu_request;
_Static_assert(sizeof(feo_gpu_request)==64 && sizeof(deswz_params_t)==80, "Metal ABI");
extern int feo_metal_plan(const nvn_texdesc *, const feo_gpu_request *, deswz_params_t *);
"#;

fn metal(gfx: &Path) -> Result<()> {
    let path = gfx.join("tex/nvn_deswizzle_gpu.m");
    let mut src = pinned(
        &path,
        "20c46528eac446e577bae50158afa397d1db14e1c72426e2b7991af7fac76b7a",
    )?;
    replace_once(&mut src, "} deswz_params_t;", METAL_REQUEST)?;
    for (function, after, fields, guard) in [
        (
            "int nvn_deswz_gpu_encode(",
            "    [enc setComputePipelineState:",
            "src_off, src.length, dst_off, dst.length, dst_pitch, 0, level, layer, 1, 0",
            "",
        ),
        (
            "int nvn_deswz_gpu_encode_layers_m4(",
            "    memcpy(",
            "src_off, src.length-src_buf_off, dst_off, dst.length, dst_pitch, dst_img_stride, level, first_layer, layer_count, sparse",
            "    if (src_buf_off > src.length || !params.contents) return -1;\n",
        ),
    ] {
        let at = anchor(&src, function)?;
        let start = at + anchor(&src[at..], "    uint32_t row_bytes,")?;
        let end = start + anchor(&src[start..], after)?;
        src.replace_range(
            start..end,
            &format!(
                "{guard}
    const feo_gpu_request req = {{{fields}}};
    deswz_params_t p;
    if (feo_metal_plan(d, &req, &p)) return -1;
    NSUInteger row_bytes=p.row_bytes, rows=p.rows, slices=p.slices;
"
            ),
        );
    }
    replace_once(
        &mut src,
        "params_off + sizeof(deswz_params_t) > params.length",
        "params_off > params.length || sizeof(deswz_params_t) > params.length-params_off",
    )?;
    replace_once(
        &mut src,
        "params_off + 64 > params.length",
        "params_off > params.length || 64 > params.length-params_off || !params.contents",
    )?;
    Ok(fs::write(path, src)?)
}

fn primitive(nvn: &Path) -> Result<()> {
    let p = nvn.join("nvn_primitive.h");
    let g = nvn.join("nvn_geometry.h");
    let mut src = pinned(
        &p,
        "866a50c15724bfd7de372cc0a650b86174c053899891f5cc0b8617a47a81838c",
    )?;
    let mut geo = pinned(
        &g,
        "ddd0abcd79e5cb0b28375313659a8f5184b72ad7bd8f2f833b25790a479dab26",
    )?;
    src.truncate(anchor(
        &src,
        "static inline size_t nvn_quad_strip_triangles",
    )?);
    src.push_str("extern size_t nvn_quad_strip_triangles(size_t);
extern void nvn_quad_strip_emit(uint32_t *, uint32_t, uint32_t, uint32_t, uint32_t);
extern uint32_t nvn_expand_primitive(uint32_t *, const uint8_t *, uint32_t, unsigned, unsigned, int, uint32_t);
");
    splice(
        &mut geo,
        "static int nvn_geo_topology",
        "// One ordered compaction",
        "extern int nvn_geo_topology(int);
extern int nvn_geo_width(int);
extern size_t nvn_geo_assemble(int, const uint32_t *, size_t, int, uint32_t, uint32_t *, size_t);
",
    )?;
    splice(&mut geo,"static size_t nvn_geo_capture_runs","typedef struct { uint64_t dst, pad;",
        "extern size_t nvn_geo_capture_runs(const uint32_t *, size_t);
extern int nvn_geo_compact_map(const uint32_t *, size_t, uint32_t, const uint32_t *, size_t, uint32_t *);
")?;
    fs::write(p, src)?;
    Ok(fs::write(g, geo)?)
}

// All signatures in the pinned headers occupy one line. Keeping the original
// declarations ensures callers and the linked Rust functions use the same ABI.
fn declarations(src: &str, count: usize) -> Result<Vec<&str>> {
    let decls: Vec<_> = src
        .lines()
        .filter_map(|line| line.strip_prefix("static inline "))
        .filter_map(|sig| sig.split_once(" {").map(|(decl, _)| decl))
        .filter(|decl| decl.contains(" nvn_") && decl.ends_with(')'))
        .collect();
    ensure!(
        decls.len() == count,
        "Expected {count} inline functions, found {}",
        decls.len()
    );
    Ok(decls)
}

fn pacing(nvn: &Path) -> Result<()> {
    let mut edits = Vec::new();
    for (name, digest, count, abi) in [
        (
            "nvn_pace.h",
            "7c0927f0a84f5938a20ba39908d575f42708f8a13bba0d8042872d2183aa2b33",
            2,
            "sizeof(nvn_pacer) == 8",
        ),
        (
            "nvn_link_latch.h",
            "f61b7765f11f7e3c7fa12a5f83328e21c7844048d93437dbe28922eb4f339e39",
            6,
            "sizeof(nvn_link_latch_health) == 12",
        ),
        (
            "nvn_link_drain.h",
            "f701fe5c5c760ce50ecc62e23adb400a29b06965a77d097cdffb560f4745ec1f",
            3,
            "sizeof(nvn_link_drain) == 72 && __builtin_offsetof(nvn_link_drain, drains) == 56",
        ),
    ] {
        let path = nvn.join(name);
        let src = pinned(&path, digest)?;
        let mut text = String::new();
        let mut rest = src.as_str();
        for decl in declarations(&src, count)? {
            let mark = format!("static inline {decl} {{");
            let start = anchor(rest, &mark)?;
            text.push_str(&rest[..start]);
            text.push_str(&format!("extern {decl};"));
            let body = &rest[start + mark.len()..];
            let mut depth = 1;
            let end = body
                .bytes()
                .position(|b| {
                    match b {
                        b'{' => depth += 1,
                        b'}' => depth -= 1,
                        _ => {}
                    }
                    depth == 0
                })
                .context("Unclosed pacing helper")?;
            rest = &body[end + 1..];
        }
        text.push_str(rest);
        text.push_str(&format!(
            "\n_Static_assert({abi}, \"Unexpected Metal timing layout\");\n"
        ));
        edits.push((path, text));
    }
    for (path, text) in edits {
        fs::write(path, text)?
    }
    Ok(())
}

const HISTORY_ABI: &str = r#"
_Static_assert(sizeof(pthread_mutex_t) == 64 && NVN_PRESENT_HISTORY_CAP == 1024 &&
               sizeof(nvn_link_time) == 40 && sizeof(nvn_present_time) == 16 &&
               __builtin_offsetof(nvn_present_history, last_timed) == 64 &&
               sizeof(nvn_present_history) == 73800, "unexpected frame history ABI");
"#;

fn renderer(nvn: &Path) -> Result<()> {
    let path = nvn.join("nvn_rows.h");
    let mut rows = pinned(
        &path,
        "4d7ecae402322f33a06a8e0e297b16d523ea7a0103d7600620824ff186e44ff8",
    )?;
    rows.insert_str(
        anchor(&rows, "static inline")?,
        "
typedef struct { size_t from, real, len, relative; } feo_alias;
extern int feo_rows_plan(uintptr_t, size_t, size_t, size_t, size_t, feo_alias *);
",
    );
    splice(&mut rows,"    size_t pg =","    vm_address_t base","
    feo_alias alias;
    if (!feo_rows_plan((uintptr_t)src.contents, src.length, off, need, (size_t)getpagesize(), &alias)) return nil;
    size_t len = alias.len, real = alias.real, rel = alias.relative;
")?;
    replace_once(&mut rows, "(from + lo)", "alias.from")?;
    let mut edits = vec![(path, rows)];
    for (name, digest, count, abi) in [
        (
            "nvn_present_history.h",
            "77167dee5359f2588251848b69cc05f9f366856ac40364dd7ca938653797f201",
            7,
            HISTORY_ABI,
        ),
        (
            "nvn_aniso.h",
            "338510b1635db09ab9d7378fdaf34ed457f68c95382684b39566bf9318bbe033",
            3,
            "",
        ),
    ] {
        let path = nvn.join(name);
        let src = pinned(&path, digest)?;
        let mut text = src[..anchor(&src, "static inline")?].to_owned();
        text.push_str(abi);
        for decl in declarations(&src, count)? {
            text.push_str(&format!("extern {decl};\n"))
        }
        edits.push((path, text));
    }
    for (path, text) in edits {
        fs::write(path, text)?
    }
    Ok(())
}
