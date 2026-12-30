//! Bind the staged Metal host to Rust. Validate every pinned input for a unit
//! before making any edits. Unknown headers or drifted anchors fail closed.
use crate::pinned;
use anyhow::{Context, Result, bail, ensure};
use std::{fs, path::Path};

pub fn apply(tree: &Path, unit: &str) -> Result<()> {
    let gfx = tree.join("dm/gfx");
    let nvn = gfx.join("nvn");
    match unit {
        "metal_state" => metal_state(&nvn),
        "renderer" => renderer(&nvn),
        "formats" => formats(&nvn),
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

// In these pinned headers all inline implementations follow the type
// definitions. Keep the original prototypes (including fixed-size arrays)
// and give the Metal translation unit external linkage to their Rust bodies.
fn metal_state(nvn: &Path) -> Result<()> {
    let headers = [
        (
            "nvn_pso_ds.h",
            "5672df1220df3d2824b1dc1d3a3e87e4f3fe5aeccd71e23dd7de1c1a3ec596ee",
            5,
        ),
        (
            "nvn_depth_clear.h",
            "1e1827cf627b88b424067a187b675577804b5314d7dc202d80823ba6deef257b",
            1,
        ),
        (
            "nvn_border.h",
            "f07b905cd136dd27ed49b4e8da7744172bb08ac99a3401e7212f460dc592a1a5",
            1,
        ),
        (
            "nvn_gpu_keep.h",
            "cd77daf5f2daa1465db90180ce8e66beeb062cfb8b518db9e0616e12089c44ac",
            10,
        ),
        (
            "nvn_gmem_map.h",
            "d6408354f9a6f235d886bde48b0c881e2101a3769e4bd0d841882d4bd35f0ffa",
            4,
        ),
    ];
    let signature = regex::Regex::new(r"(?m)^static inline ([^;{}]+?\))\s*\{")?;
    let mut prepared = Vec::new();
    for (name, digest, count) in headers {
        let path = nvn.join(name);
        let source = pinned(&path, digest)?;
        let first = anchor(&source, "static inline ")?;
        let mut output = source[..first].to_string();
        // The offline prewarm parser is also compiled as a standalone C
        // shared library, without the Mac host archive.
        if name == "nvn_pso_ds.h" {
            output.push_str("#ifdef __OBJC__\n");
        }
        let mut exports = 0;
        for captures in signature.captures_iter(&source) {
            let declaration = &captures[1];
            if declaration.contains("nvn_gmem_radix_alloc(")
                || declaration.contains("nvn_gmem_radix_fill_l3(")
            {
                continue;
            }
            output.push_str(&format!("extern {declaration};\n"));
            exports += 1;
        }
        ensure!(exports == count, "Unexpected signature count in {name}");
        match name {
            "nvn_pso_ds.h" => {
                output.push_str("#else\n");
                output.push_str(&source[first..]);
                output.push_str("\n#endif\n");
            }
            "nvn_gpu_keep.h" => output.push_str(
                r#"_Static_assert(sizeof(nvn_gpu_keep) == 176 && __builtin_offsetof(nvn_gpu_keep, t_block) == 136, "GPU keeper ABI");
"#),
            "nvn_gmem_map.h" => output.push_str(
                r#"_Static_assert(sizeof(nvn_gmem_range_t) == 32 && sizeof(nvn_gmem_plan_t) == 72, "GPU memory ABI");
"#),
            _ => {}
        }
        prepared.push((path, output));
    }
    for (path, output) in prepared {
        fs::write(path, output)?;
    }
    Ok(())
}
