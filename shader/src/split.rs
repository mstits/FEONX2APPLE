//! Pair tables and pixel input covers for the NVN shader split. Each shader
//! contributes metadata only. The splitter retains its existing spool files.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::cmp::Reverse;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::Write;

type Pairs<'a> = BTreeSet<(&'a str, &'a str)>;

struct Shader<'a> {
    key: &'a str,
    label: &'a str,
    stage: &'a str,
    reads: &'a Value,
}

fn shaders(rows: &Value) -> Result<Vec<Shader<'_>>> {
    rows.as_array()
        .context("Missing shader split rows")?
        .iter()
        .map(|row| {
            Ok(Shader {
                key: row[0].as_str().context("Invalid shader key")?,
                label: row[1].as_str().context("Invalid shader label")?,
                stage: row[2].as_str().context("Invalid shader stage")?,
                reads: &row[3],
            })
        })
        .collect()
}

// A spooled shader already lists the occupied locations. For resident
// shaders only the 32 interpolation bytes are needed. Any nonzero bit in
// the byte means the pixel shader reads at least one component.
fn locations(reads: &Value) -> Result<u32> {
    if let Some(indices) = reads.as_array() {
        let mut mask = 0;
        for n in indices {
            let bit = n
                .as_u64()
                .filter(|&n| n < 32)
                .context("Invalid pixel input location")?;
            mask |= 1 << bit;
        }
        return Ok(mask);
    }
    let text = reads.as_str().context("Missing pixel input map")?;
    ensure!(text.len() == 64, "index out of range");
    let (bytes, _) = text.as_bytes().as_chunks::<2>();
    Ok(bytes
        .iter()
        .enumerate()
        .fold(0, |mask, (n, byte)| mask | (u32::from(byte != b"00") << n)))
}

// Greedy set cover, breaking ties on the lexicographically smallest key.
// Identical input masks can be represented by their smallest key up front.
fn cover<'a>(pixels: impl Iterator<Item = (&'a str, &'a Value)>) -> Result<Vec<&'a str>> {
    let mut candidates = HashMap::<u32, &str>::new();
    let mut left = 0;
    for (key, reads) in pixels {
        let mask = locations(reads)?;
        left |= mask;
        candidates
            .entry(mask)
            .and_modify(|old| *old = (*old).min(key))
            .or_insert(key);
    }
    let mut out = Vec::new();
    while left != 0 {
        let (&mask, &key) = candidates
            .iter()
            .min_by_key(|&(&mask, &key)| (Reverse((left & mask).count_ones()), key))
            .context("Missing pixel input cover")?;
        out.push(key);
        left &= !mask;
    }
    Ok(out)
}

fn single_stage(shader: &Shader<'_>, single: &[&str], paired: &HashSet<&str>) -> bool {
    let label = shader.label;
    shader.stage == "vs"
        && !label.contains("#var")
        && (label.starts_with("main") || !label.contains("#NXSH@") || !paired.contains(shader.key))
        && single.iter().any(|s| label.contains(s))
}

#[derive(Default)]
struct Padding<'a> {
    pairs: Pairs<'a>,
    cover: Vec<&'a str>,
    vertices: usize,
}

impl<'a> Padding<'a> {
    // The single-stage and unpaired BNSH vertex sets are disjoint. Keep
    // the original ordering of pixels selected by the two greedy covers.
    fn add(&mut self, vertices: &[&'a str], pixels: Vec<&'a str>) {
        if pixels.is_empty() {
            return;
        }
        self.vertices += vertices.len();
        for p in pixels {
            if !self.cover.contains(&p) {
                self.cover.push(p);
            }
            self.pairs.extend(vertices.iter().map(|&v| (v, p)));
        }
    }
}

fn separable<'a>(
    shaders: &[Shader<'a>],
    single: &[&str],
    paired: impl Iterator<Item = (&'a str, &'a str)>,
) -> Result<Padding<'a>> {
    let (paired_vs, paired_ps): (HashSet<_>, HashSet<_>) = paired.unzip();
    let mut standalone = Vec::new();
    let mut variations = HashMap::<&str, u8>::new();
    for shader in shaders {
        if single_stage(shader, single, &paired_vs) {
            standalone.push(shader.key);
        }
        if shader.label.contains("#BNSH@") && shader.label.contains("#var") {
            *variations.entry(shader.label).or_default() |= match shader.stage {
                "vs" | "ms" => 1,
                "ps" => 2,
                _ => 0,
            };
        }
    }
    let mut out = Padding::default();
    if !standalone.is_empty() {
        let pixels = shaders
            .iter()
            .filter(|s| s.stage == "ps")
            .map(|s| (s.key, s.reads));
        out.add(&standalone, cover(pixels)?);
    }
    // A variation containing a pixel stage and a vertex or mesh stage is
    // already paired, even if the caller supplied no explicit pair.
    let mut vertices = Vec::new();
    let mut pixels = Vec::new();
    for shader in shaders {
        if !shader.label.contains("#BNSH@") || variations.get(shader.label) == Some(&3) {
            continue;
        }
        match shader.stage {
            "vs" if !paired_vs.contains(shader.key)
                && !single_stage(shader, single, &paired_vs) =>
            {
                vertices.push(shader.key)
            }
            "ps" if !paired_ps.contains(shader.key) => pixels.push((shader.key, shader.reads)),
            _ => {}
        }
    }
    if !vertices.is_empty() {
        out.add(&vertices, cover(pixels.into_iter())?);
    }
    Ok(out)
}

#[derive(Default)]
struct Tables<'a> {
    variation: Pairs<'a>,
    program: Pairs<'a>,
    legacy: Pairs<'a>,
    geometry: Pairs<'a>,
    mesh: BTreeSet<(&'a str, &'a str, &'a str)>,
}

impl<'a> Tables<'a> {
    // Stage IDs are fixed hex keys (or a dash). Borrow their TSV slices
    // instead of allocating one JSON string per field for every pair.
    fn extend(&mut self, rows: &'a str, owner: Option<&HashSet<&str>>) -> Result<()> {
        for line in rows.lines() {
            let mut parts = line.split('\t');
            let a = parts.next().context("Missing first stage")?;
            let b = parts.next().context("Missing second stage")?;
            let c = parts.next();
            if let Some(keys) = owner
                && !keys.contains(a)
                && !keys.contains(b)
                && !c.is_some_and(|k| keys.contains(k))
            {
                continue;
            }
            match (c, parts.next()) {
                (None, None) => {
                    self.variation.insert((a, b));
                }
                (Some("prog"), None) => {
                    self.program.insert((a, b));
                }
                (Some("cover"), None) => {
                    self.legacy.insert((a, b));
                }
                (Some("geo"), None) => {
                    self.geometry.insert((a, b));
                }
                (Some(pixel), Some("mesh")) if parts.next().is_none() => {
                    self.mesh.insert((a, b, pixel));
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn render(mut self, mut padding: Padding<'a>, kinds: String) -> Result<Value> {
        // Explicit BNSH evidence wins over BAHS program rows. The legacy
        // Unity cover excludes both. The standalone cover excludes only
        // real variation pairs, preserving the two consumers' split.
        self.program.retain(|p| !self.variation.contains(p));
        self.legacy
            .retain(|p| !self.variation.contains(p) && !self.program.contains(p));
        padding.pairs.retain(|p| !self.variation.contains(p));
        // A hex key plus its delimiter occupies 17 bytes. Budget two
        // keys per pair, three plus the M prefix for a mesh row.
        let mut variation =
            String::with_capacity((self.variation.len() + padding.pairs.len()) * 34 + 128);
        write_pairs(&mut variation, &self.variation)?;
        if !padding.pairs.is_empty() {
            variation.push_str("# cover: single-stage padding pairs (for vertex output padding only; skipped by pso_offline.py and pso_prebuild)\n");
            write_pairs(&mut variation, &padding.pairs)?;
        }
        let mut program =
            String::with_capacity((self.program.len() + self.legacy.len()) * 34 + 128);
        write_pairs(&mut program, &self.program)?;
        if !self.legacy.is_empty() {
            program.push_str("# cover: legacy Unity pass-input padding pairs (for vertex output padding only; skipped by pso_offline.py and pso_prebuild)\n");
            write_pairs(&mut program, &self.legacy)?;
        }
        let mut geometry = String::with_capacity(self.geometry.len() * 34);
        write_pairs(&mut geometry, &self.geometry)?;
        let mut mesh = String::with_capacity(self.mesh.len() * 53);
        for (task, stage, pixel) in self.mesh {
            writeln!(mesh, "M\t{task}\t{stage}\t{pixel}")?;
        }
        // Move the completed tables into the reply. Large variations
        // need only one allocation per body before bridge serialization.
        let mut result = json!({
            "pairs": self.variation.len(),
            "extra": padding.pairs.len(),
            "vertices": padding.vertices,
            "cover": padding.cover,
            "kinds": kinds,
        });
        result["variation"] = variation.into();
        result["program"] = program.into();
        result["geometry"] = geometry.into();
        result["mesh"] = mesh.into();
        Ok(result)
    }
}

fn write_pairs(out: &mut String, rows: &Pairs<'_>) -> Result<()> {
    for (a, b) in rows {
        writeln!(out, "{a}\t{b}")?;
    }
    Ok(())
}

fn kinds(shaders: &[Shader<'_>]) -> String {
    // Report formats in the pinned order, independent of worker completion
    // order. The exclusions for a Unity variation are intentionally narrower
    // than the complete list of known source labels.
    const KINDS: [(&str, &str); 21] = [
        ("#BNSH@", "BNSH / BAHS"),
        ("#HCPS@", "Monolith HCPS / SLCT"),
        ("#var", "Unity Shader"),
        ("#SNVN@", "Retro Studios SNVN"),
        ("#NVN2@", "Retro Studios NVN2"),
        ("#PMAP@", "phx PMAP"),
        ("#MSHD#", "MSHD"),
        ("#GLSLC@", "GLSLC"),
        ("#SDF#", "RE Engine SDF"),
        ("#MTSPK@", "MT Framework SPK"),
        ("#MGFX@", "MonoGame MGFX"),
        ("#PGSO", "PlatinumGames shader objects"),
        ("#SNOWDROP@", "Snowdrop shader objects"),
        ("#LIQUID@", "Liquid Engine shaders"),
        ("#SDC@", "Saber shader caches"),
        ("#BSHD#", "Larian BSHD"),
        ("#NEEDLE@", "Needle"),
        ("#VC@", "Visual Concepts ZIP shaders"),
        ("#UE", "Unreal Engine shader code archives"),
        ("#NXSH@", "Media.Vision NXSH"),
        ("#TTFX@", "Telltale effect packs"),
    ];
    const NOT_UNITY: [&str; 9] = [
        "#HCPS@", "#PMAP@", "#BNSH@", "#MSHD#", "#SDF#", "#GLSLC@", "#SNVN@", "#NVN2@", "#BSHD#",
    ];
    KINDS
        .iter()
        .filter_map(|&(marker, description)| {
            shaders
                .iter()
                .any(|s| match marker {
                    "#BNSH@" => s.label.contains(marker) || s.label.contains("#BAHS@"),
                    "#var" => {
                        s.label.contains(marker) && !NOT_UNITY.iter().any(|m| s.label.contains(m))
                    }
                    _ => s.label.contains(marker),
                })
                .then_some(description)
        })
        .collect::<Vec<_>>()
        .join(" / ")
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    if matches!(action, "unique" | "merge" | "variations") {
        return crate::split_sources::run(action, fields);
    }
    if action == "cover" {
        let rows = fields["pixels"]
            .as_array()
            .context("Missing pixel shaders")?;
        let pixels = rows
            .iter()
            .map(|r| Ok((r[0].as_str().context("Missing pixel key")?, &r[1])))
            .collect::<Result<Vec<_>>>()?;
        return Ok(json!(cover(pixels.into_iter())?));
    }
    let shaders = shaders(&fields["shaders"])?;
    let single = fields["single"]
        .as_array()
        .context("Missing single-stage markers")?
        .iter()
        .map(|x| x.as_str().context("Invalid marker"))
        .collect::<Result<Vec<_>>>()?;
    let mut tables = Tables::default();
    tables.extend(
        fields["pairs"].as_str().context("Missing shader pairs")?,
        None,
    )?;
    if action == "tables" {
        for (name, prefix) in [("mods", "/mods/"), ("played", "/glslc_play/")] {
            let rows = fields[name].as_str().context("Missing extra pairs")?;
            if !rows.is_empty() {
                let owned = shaders
                    .iter()
                    .filter(|s| s.label.starts_with(prefix))
                    .map(|s| s.key)
                    .collect();
                tables.extend(rows, Some(&owned))?;
            }
        }
    }
    let paired = tables.variation.iter().chain(&tables.program).copied();
    let padding = separable(&shaders, &single, paired)?;
    match action {
        "separable" => Ok(json!((padding.pairs, padding.cover))),
        "tables" => tables.render(padding, kinds(&shaders)),
        _ => bail!("Unknown shader split action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn greedy_cover_keeps_smallest_equal_mask_and_tie() {
        let slots = json!({"pixels":[["z",[31,0]],["f",[1,2]],["b",[31,0]],["a",[3]],["q",[]]]});
        assert_eq!(run("cover", &slots).unwrap(), json!(["b", "f", "a"]));
        let mut header = [0u8; 32];
        header[0] = 0x80;
        header[31] = 1;
        let bytes = header.map(|v| format!("{v:02x}")).concat();
        assert_eq!(locations(&json!(bytes)).unwrap(), 0x80000001);
        assert!(locations(&json!([32])).is_err());
    }

    #[test]
    fn implicit_mesh_variation_is_not_a_separable_pixel() {
        let rows = json!({
            "single":["#NXSH@"],
            "pairs":"paired\tday",
            "shaders":[
                ["paired","/p#NXSH@","vs",null],
                ["solo","/solo#BNSH@#var1","vs",null],
                ["mesh","/d#BNSH@#var0","ms",null],
                ["depth","/d#BNSH@#var0","ps",[3]],
                ["day","/day#BNSH@#var2","ps",[4]],
                ["night","/night#BNSH@#var3","ps",[5]]
            ]
        });
        assert_eq!(
            run("separable", &rows).unwrap(),
            json!([[["solo", "night"]], ["night"]])
        );
    }

    #[test]
    fn ownership_and_evidence_precede_supplemental_pairs() {
        let rows = json!({
            "single":[],
            "pairs":"a\tb\na\tb\tprog\na\tb\tcover\nx\ty\tcover\nx\ty\tprog",
            "mods":"a\tb\tgeo\nx\tm\tgeo\n-\tx\tm\tmesh",
            "played":"x\tm\tcover\nz\tp\tcover",
            "shaders":[["m","/mods/overlay","ps",[1]],["p","/glslc_play/extra","ps",[2]]]
        });
        let result = run("tables", &rows).unwrap();
        assert_eq!(result["variation"], "a\tb\n");
        assert_eq!(result["geometry"], "x\tm\n");
        assert_eq!(result["mesh"], "M\t-\tx\tm\n");
        let prog = result["program"].as_str().unwrap();
        assert!(prog.starts_with("x\ty\n# cover: "));
        assert!(prog.ends_with("\nz\tp\n"));
        assert_eq!(prog.lines().count(), 3);
    }
}
