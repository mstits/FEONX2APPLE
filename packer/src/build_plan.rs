//! Assemble the provisional build survey from compact facts. Stream the
//! manifest directly, retaining one representative per unknown file type.
use crate::regular::regular;
use anyhow::{Context, Result, bail, ensure};
use serde::Deserialize;
use std::{
    collections::{BTreeSet, HashMap},
    io::{self, BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
};

const MIB: f64 = 1_048_576.0;
const GIB: f64 = 1_073_741_824.0;

#[derive(Deserialize)]
pub(crate) struct Rules {
    known: Vec<String>,
    ignore: Vec<String>,
    pub(crate) most: usize,
}

#[derive(Default)]
struct Group {
    files: usize,
    bytes: u128,
    largest: (u64, String, String),
    first: usize,
}

#[derive(Default)]
pub(crate) struct Headers {
    groups: Vec<Group>,
    by_type: HashMap<([u8; 8], String), usize>,
}

fn commas(n: usize) -> String {
    let mut text = n.to_string();
    for i in (1..text.len()).rev().skip(2).step_by(3) {
        text.insert(i, ',');
    }
    text
}

fn amount(n: u128) -> String {
    let (unit, scale) = if n >= 1 << 30 {
        ("GB", GIB)
    } else if n >= 1 << 20 {
        ("MB", MIB)
    } else {
        ("KB", 1024.0)
    };
    format!("{:.1} {unit}", n as f64 / scale)
}

fn cell(c: char) -> char {
    if c < ' ' || matches!(c, '|' | '\x7f' | '`') {
        '.'
    } else {
        c
    }
}

impl Headers {
    pub(crate) fn add(&mut self, rules: &Rules, path: &str, size: u64, hex: &str) -> Result<()> {
        if hex.is_empty() {
            return Ok(());
        }
        ensure!(
            hex.len() <= 64
                && hex.len().is_multiple_of(2)
                && hex.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid file header"
        );
        if rules.known.iter().any(|m| hex.starts_with(m)) {
            return Ok(());
        }
        // splitext ignores leading dots, including a run of several.
        let file = path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .trim_start_matches('.');
        let ext = file
            .rfind('.')
            .map(|i| file[i..].to_lowercase())
            .unwrap_or_default();
        if rules.ignore.contains(&ext) {
            return Ok(());
        }
        // Zero padding cannot collide with ASCII hexadecimal digits.
        let mut tag = [0u8; 8];
        let head = &hex.as_bytes()[..hex.len().min(8)];
        tag[..head.len()].copy_from_slice(head);
        let key = (tag, ext);
        let id = *self.by_type.entry(key).or_insert_with(|| {
            let first = self.groups.len();
            self.groups.push(Group {
                first,
                ..Group::default()
            });
            first
        });
        let g = &mut self.groups[id];
        g.files += 1;
        g.bytes += u128::from(size);
        let prefix = &hex[..hex.len().min(32)];
        if (size, path, prefix) > (g.largest.0, &g.largest.1, &g.largest.2) {
            g.largest = (size, path.to_owned(), prefix.to_owned());
        }
        Ok(())
    }

    fn read(work: &Path, rules: &Rules) -> Result<Vec<String>> {
        let mut source = BufReader::with_capacity(
            256 << 10,
            regular(&work.join("extract/romfs_manifest.tsv"))?,
        );
        let mut row = Vec::new();
        let mut headers = Self::default();
        loop {
            row.clear();
            if source.read_until(b'\n', &mut row)? == 0 {
                break;
            }
            if row.starts_with(b"#") {
                continue;
            }
            let line = String::from_utf8_lossy(&row);
            let mut fields = line.trim_end_matches(['\r', '\n']).split('\t');
            let path = fields.next().context("Missing manifest path")?;
            let size = fields.next().context("Missing file size")?.parse()?;
            // Both sibling and selected-program rows participate.
            let hex = fields.next().context("Missing file header")?;
            if hex.bytes().any(|b| b.is_ascii_uppercase()) {
                headers.add(rules, path, size, &hex.to_ascii_lowercase())?;
            } else {
                headers.add(rules, path, size, hex)?;
            }
        }
        headers.finish(rules.most)
    }

    pub(crate) fn finish(mut self, most: usize) -> Result<Vec<String>> {
        if self.groups.is_empty() {
            return Ok(vec![]);
        }
        let mut rows = vec![
            "| files | size | largest file | first 16 bytes | as text |".into(),
            "|---|---|---|---|---|".into(),
        ];
        // Only the first few groups are displayed. Preserve the original
        // insertion order for ties without sorting the entire manifest.
        let cmp = |a: &Group, b: &Group| {
            b.bytes
                .cmp(&a.bytes)
                .then_with(|| a.largest.1.cmp(&b.largest.1))
                .then(a.first.cmp(&b.first))
        };
        if most < self.groups.len() {
            self.groups.select_nth_unstable_by(most, cmp);
        }
        let n = most.min(self.groups.len());
        let (front, rest) = self.groups.split_at_mut(n);
        front.sort_unstable_by(cmp);
        for g in front {
            let (_, path, hex) = &g.largest;
            let path: String = path.chars().map(cell).collect();
            let mut bytes = String::new();
            let mut text = String::new();
            for i in (0..hex.len()).step_by(2) {
                if i > 0 && i % 8 == 0 {
                    bytes.push(' ')
                }
                bytes.push_str(&hex[i..i + 2]);
                let c = u8::from_str_radix(&hex[i..i + 2], 16)?;
                text.push(if c.is_ascii() { cell(c as char) } else { '.' });
            }
            rows.push(format!(
                "| {} | {} | `{path}` | `{bytes}` | `{text}` |",
                commas(g.files),
                amount(g.bytes)
            ));
        }
        if !rest.is_empty() {
            rows.push(format!(
                "| {} | {} | in {} smaller groups | | |",
                commas(rest.iter().map(|g| g.files).sum()),
                amount(rest.iter().map(|g| g.bytes).sum()),
                commas(rest.len())
            ));
        }
        Ok(rows)
    }
}

type Package = (String, u64);
type Count = (String, u64, u64);

#[derive(Deserialize)]
struct Module {
    name: String,
    kind: String,
    bid: String,
    sizes: Vec<u64>,
    bss: u64,
}

#[derive(Deserialize)]
struct Shaders {
    graphics: (String, String),
    vk_capture: (bool, String),
    gl_capture: (bool, String),
    gl_fixed: (bool, String),
    glslc_capture: (bool, String),
    glslc_serve: (bool, String),
    ue_decode: (bool, String),
}

#[derive(Deserialize)]
pub(crate) struct Survey {
    app: u64,
    title: String,
    display: String,
    base: Option<Package>,
    base_selected: bool,
    updates: Vec<(String, Package, bool)>,
    dlc: Vec<Package>,
    modules: Vec<Module>,
    program: Option<u64>,
    sysres: Option<u64>,
    sdk: Vec<String>,
    components: Vec<String>,
    unity: Vec<String>,
    read: Vec<String>,
    markers: Vec<(String, Vec<String>)>,
    glslc: u64,
    nvn: bool,
    files: u64,
    size: u64,
    top: Vec<Count>,
    magics: Vec<Count>,
    extensions: Vec<(String, u64)>,
    nro: u64,
    nrr: u64,
    pak: u64,
    rules: Rules,
    shaders: Shaders,
    added: Vec<String>,
    profile: Vec<(String, (String, String))>,
}

fn version(s: &str) -> (usize, &str) {
    let digits = s.trim_start_matches('0');
    (digits.len(), digits)
}

fn fallback(text: String, fallback: &str) -> String {
    if text.is_empty() {
        fallback.to_owned()
    } else {
        text
    }
}

impl Survey {
    fn summary(&mut self, work: &Path) -> Result<Vec<String>> {
        let used = |yes| if yes { " (used for this survey)" } else { "" };
        let mut rows = vec![
            format!("# Survey: {} ({:016X})", self.title, self.app),
            String::new(),
            format!("- display version: {}", self.display),
        ];
        if let Some((name, size)) = &self.base {
            rows.push(format!(
                "- base: `{name}` ({:.2} GB){}",
                *size as f64 / GIB,
                used(self.base_selected)
            ));
        } else {
            rows.push("- base: none (the update is the whole game)".into());
        }
        self.updates
            .sort_by(|a, b| version(&a.0).cmp(&version(&b.0)));
        for (v, (name, size), selected) in &self.updates {
            rows.push(format!(
                "- update: `{name}` (v{v}, {:.2} GB){}",
                *size as f64 / GIB,
                used(*selected)
            ));
        }
        for (name, size) in &self.dlc {
            let note = if *size < 1 << 20 {
                ", licence only, no content"
            } else {
                ""
            };
            rows.push(format!(
                "- DLC: `{name}` ({:.0} KB{note})",
                *size as f64 / 1024.0
            ));
        }
        rows.extend(
            [
                "",
                "## Code modules",
                "",
                "| module | what | build ID | text / ro / data (MB) | bss (MB) |",
                "|---|---|---|---|---|",
            ]
            .map(String::from),
        );
        for m in &self.modules {
            let sizes = m
                .sizes
                .iter()
                .map(|s| format!("{:.1}", *s as f64 / MIB))
                .collect::<Vec<_>>()
                .join(" / ");
            rows.push(format!(
                "| {} | {} | `{}` | {sizes} | {:.1} |",
                m.name,
                m.kind,
                m.bid,
                m.bss as f64 / MIB
            ));
        }
        if let Some(id) = self.program {
            rows.push(format!("\n- main.npdm program ID: `{id:016X}`"));
        }
        if let Some(size) = self.sysres {
            rows.push(format!("- system resource: {:.0} MB", size as f64 / MIB));
        }
        self.sdk.sort_unstable();
        self.components.sort_unstable();
        self.unity.sort_unstable();
        rows.push(format!(
            "- SDK: {} (Mario: 16_2_0 / 16_2_12)",
            fallback(self.sdk.join(", "), "?")
        ));
        rows.push(format!(
            "- SDK components: {}",
            fallback(self.components.join(", "), "—")
        ));
        if !self.unity.is_empty() {
            rows.push(format!("- Unity: {}", self.unity.join(", ")))
        }
        let markers = self
            .markers
            .iter()
            .map(|(k, v)| format!("{k} ({})", v.join(", ")))
            .collect::<Vec<_>>()
            .join("; ");
        rows.push(format!(
            "- engine and API markers: {}",
            fallback(markers, "—")
        ));
        rows.push(format!(
            "\n## RomFS: {} files, {:.2} GB",
            self.files,
            self.size as f64 / GIB
        ));
        for (label, table) in [("top level", &self.top), ("header magic", &self.magics)] {
            rows.push(format!("\n| {label} | files | GB |"));
            rows.push("|---|---|---|".into());
            rows.extend(
                table
                    .iter()
                    .map(|(k, n, b)| format!("| {k} | {n} | {:.2} |", *b as f64 / GIB)),
            );
        }
        let unknown = Headers::read(work, &self.rules)?;
        if !unknown.is_empty() {
            rows.push("\nFiles with any other header, by first four bytes and extension, the largest groups first (shader_split.py reads some of these formats too, Unreal paks and Telltale archives among them):\n".into());
            rows.extend(unknown);
        }
        let ext = self
            .extensions
            .iter()
            .map(|(e, n)| format!("`{e}` {n}"))
            .collect::<Vec<_>>()
            .join(", ");
        rows.push(format!("\nextensions: {ext}"));
        Ok(rows)
    }

    fn notes(&self, ro: bool) -> Result<Vec<String>> {
        let mut notes = Vec::new();
        let s = &self.shaders;
        let vk = s.graphics.0 == "vulkan";
        let gl = s.graphics.0 == "gl";
        if !vk && !gl && !self.nvn {
            notes.push("main imports neither nvnBootstrapLoader nor Vulkan functions nor OpenGL through EGL: the host implements only NVN, Vulkan and OpenGL".into())
        }
        if vk {
            let capture = if s.vk_capture.0 {
                ", and its shaders are captured by booting it on the Mac (no SPIR-V file in the RomFS)"
            } else {
                ""
            };
            notes.push(format!(
                "{}; the NVN shader steps are skipped{capture}",
                s.graphics.1
            ));
        }
        if s.gl_fixed.0 {
            notes.push(format!("{}; {}", s.graphics.1, s.gl_fixed.1))
        } else if gl {
            let capture = if s.gl_capture.0 {
                ". The build checks extracted .vs / .fs files for standalone shaders before deciding whether to capture on the Mac"
            } else {
                ""
            };
            notes.push(format!(
                "{}; gl_shaders.py translates GLSL from the RomFS and main{capture}",
                s.graphics.1
            ));
        }
        for (enabled, reason) in [&s.glslc_capture, &s.glslc_serve] {
            if *enabled {
                notes.push(reason.clone());
            }
        }
        if s.ue_decode.0 {
            notes.push(format!("{} Unreal pak(s): version 11 paks keep the shaders compressed in shader code archives (Octopath Traveler 0), decoded by booting the game on the Mac; legacy paks (version 4, DRAGON QUEST XI S) and version 11 paks without shader code archives (OCTOPATH TRAVELER II) keep them inline in the cooked packages, which the shader split reads file by file", self.pak));
        }
        let extra = self
            .modules
            .iter()
            .filter(|m| !matches!(m.name.as_str(), "main" | "sdk" | "rtld"))
            .map(|m| format!("{} ({})", m.name, m.kind))
            .collect::<Vec<_>>();
        if !extra.is_empty() {
            let (_, (keep, _)) = self
                .profile
                .iter()
                .find(|(k, _)| k == "modules")
                .context("Missing provisional modules")?;
            let mut msg = format!(
                "modules besides main / sdk: {}; the provisional profile loads {keep} (load order main, subsdk*, sdk)",
                extra.join(", ")
            );
            if !self.added.is_empty() {
                msg.push_str(&format!(
                    "; the build adds {}: the NROs import from {}",
                    self.added.join(", "),
                    if self.added.len() == 1 { "it" } else { "them" }
                ))
            }
            notes.push(msg);
        }
        let has = |key: &str| self.magics.iter().any(|(name, n, _)| name == key && *n > 0);
        let marker = |key: &str| self.markers.iter().any(|(name, _)| name == key);
        let unity = has("UnityFS") || marker("Unity IL2CPP");
        if unity {
            let mut lines = vec![];
            let mut new = vec![];
            for v in &self.unity {
                let line = v.rsplit_once('.').map_or(v.as_str(), |(a, _)| a);
                if !self.read.iter().any(|known| known == line) {
                    new.push(v.as_str())
                }
                if !lines.contains(&line) {
                    lines.push(line);
                }
            }
            let seen = if !lines.is_empty() && new.is_empty() {
                format!("it has read Unity {} before", lines.join(", "))
            } else {
                let why = if new.is_empty() {
                    "main names no Unity version".into()
                } else {
                    format!("it has not read Unity {} yet", new.join(", "))
                };
                format!(
                    "{why} (read so far: {}): check first that the bundles or unityfs.py (KNOWN_TREES) have a type tree for its Shader objects",
                    self.read.join(", ")
                )
            };
            notes.push(format!("Unity: the shaders are Shader objects in UnityFS bundles, data.unity3d and the player's own serialized files (.assets), which shader_split.py reads through unityfs.py; {seen}"));
        }
        if self.glslc > 0 {
            notes.push(format!("main has {} GLSLC compiler output magics (0x19866891): shader_split.py takes those that are whole outputs (13 Sentinels and the KTGL games compile their shaders into main; Unity's player has 11 of its own)", self.glslc));
        }
        // Match the first applicable archive reader in the pinned survey.
        const READERS: &[(&str, &str)] = &[
            (
                "Trinity pack",
                "Trinity packs (Game Freak, arc/data.trpfs with its index data.trpfd): the shaders are BNSH inside Oodle Mermaid streams; shader_split.py decodes them with the game's own OodleLZ_Decompress in the Mac host, which dm/host/hle_oodle.c finds by the library's name string",
            ),
            (
                "PlatinumGames PKZ",
                "PlatinumGames PKZ archives (pkzl; Bayonetta 3): DAT archives inside, compressed per entry (OodleKraken, ZStandard or None); the shaders are shader objects (VSO / PSO / CSO …) in DATs, which shader_split.py reads (pkz_entries, pg_shader), Oodle Kraken through the game's own streaming decoder in the Mac host (dm/host/hle_oodle.c)",
            ),
            (
                "RE Engine PAK",
                "RE Engine PAK archives (KPKA; Capcom: Monster Hunter Rise, Ghost Trick, PRAGMATA): file names only as hashes, entries zstd / deflate, PRAGMATA's large ones in a block table; the shaders are SDF definitions inside them, which kpka.py reads",
            ),
            (
                "id Tech IDCL",
                "id Tech .resources archives (IDCL version 12/13): the split checks the directory for render programs and decodes their compressed entries with the game's Oodle decoder",
            ),
            (
                "MT Framework ARC",
                "MT Framework ARC archives (Capcom, The Great Ace Attorney Chronicles): the shaders are in a shader package (SPK) inside one of them, which shader_split.py reads (mtarc_members, mtspk_shaders)",
            ),
            (
                "Bezel Engine archive",
                "NintendoWare Bezel Engine archives (.bea, magic SCNE; Big Brain Academy: Brain vs. Brain): every entry is a zstd frame, and the shaders are BNSH in their .bfsha entries, which shader_split.py reads (bea_members)",
            ),
            (
                "CRI CPK",
                "CRI CPK archives (Bayonetta 2; Vanillaware's and Atlus's games keep their shaders elsewhere): files compressed one by one with CRILAYLA; shader_split.py decodes every entry (dm/gfx/tools/cpk.py, cpk_jobs) and scans it as a loose file (Bayonetta 2: BNSH files in PlatinumGames DAT archives)",
            ),
            (
                "XNB",
                "MonoGame (XNB content): the shaders are MonoGame effects (MGFX version 8, NVN control sections and code areas, or MonoGame 3.0's version 5, whole GLSLC outputs) in the XNB files EffectReader reads, in .mgfxo files and SpriteBatch's in main, which shader_split.py reads (mgfx_effect; Celeste, Bastion), a compressed XNB (MonoGame's LZX or LZ4, Stardew Valley) after decompressing it (xnb_decompress)",
            ),
        ];
        if let Some((_, text)) = READERS.iter().find(|(key, _)| {
            has(key)
                && (*key != "CRI CPK" || self.glslc == 0)
                && (*key != "XNB" || marker("MonoGame"))
        }) {
            notes.push((*text).into());
        } else if !(has("BNSH")
            || has("BAHS")
            || unity
            || s.ue_decode.0
            || vk
            || gl
            || self.glslc > 0)
        {
            notes.push("no BNSH / BAHS at the top level: the shaders are inside compressed or other containers or in main; shader_split.py checks its other archive readers and main, and they need locating only if the split finds none".into());
        }
        let major = self
            .sdk
            .iter()
            .map(|v| v.split('_').next().unwrap_or_default())
            .collect::<BTreeSet<_>>();
        if major.is_empty() {
            notes.push("no SDK version string found".into());
        } else if major.len() != 1 || !major.contains("16") {
            notes.push(format!("SDK {}, not Mario's 16: NVN object sizes, API version and service layouts differ by SDK (the host was converted from D2R's SDK 12 to SDK 16 sizes); check them one by one per docs/reference/nvn-objects.md", major.into_iter().collect::<Vec<_>>().join("/")));
        }
        if ro {
            let inside = if self.nrr > 0 && self.nro == 0 {
                " (look inside archives for the registered modules)"
            } else {
                ""
            };
            notes.push(format!("imports nn::ro (loads NRO modules at run time): the RomFS has {} .nro files and {} .nrr files; registered NROs are collected and rewritten beside the other modules{inside} and packaged in the Mac app", self.nro,self.nrr));
        }
        if !self.dlc.is_empty() {
            notes.push("DLC present: it is extracted into the Mac app and the host reports the indices as owned and mounts them; check that the host hooks every aoc / fs add-on content call main imports".into());
        }
        Ok(notes)
    }

    pub(crate) fn write(mut self, work: &Path) -> Result<Vec<String>> {
        let mut rows = self.summary(work)?;
        rows.push("\n## Rewrite-site census (insn_census.py)\n\n```".into());
        let logs = work.join("logs");
        for m in &self.modules {
            if m.name == "rtld" {
                continue;
            }
            ensure!(!m.name.contains('/'), "Invalid module name");
            append_log(&mut rows, &logs.join(format!("census_{}.log", m.name)))?;
        }
        rows.push("```\n\n## Imports vs host hooks (nso_syms.py)\n\n```".into());
        append_log(&mut rows, &logs.join("nso_syms.log"))?;
        let notes = self.notes(
            rows.iter()
                .any(|line| line.split_whitespace().next() == Some("nn::ro")),
        )?;
        rows.push("```\n\n## What it means for a port\n".into());
        if notes.is_empty() {
            rows.push("- —".into());
        }
        rows.extend(notes.iter().map(|n| format!("- {n}")));
        rows.push("\n## Provisional profile keys (dm/games/profile_guess.py)\n\nWhat the game files decide; a game with virtual address memory that sets a heap gets a heap check on the Mac (scripts/build_ipa_from_nsp.py heap_check).\n\n```".into());
        for (k, (v, why)) in self.profile {
            rows.push(if why.is_empty() {
                format!("{k}\t{v}")
            } else {
                format!("{k}\t{v}\t# {why}")
            });
        }
        rows.push("```\n\nNext steps: docs/agents (02 survey, 03 bring-up, symptoms.md for each failure).".into());
        let mut temp = tempfile::NamedTempFile::new_in(work)?;
        {
            let mut out = BufWriter::new(&mut temp);
            for row in rows {
                writeln!(out, "{row}")?;
            }
            out.flush()?;
        }
        temp.persist(work.join("survey.md"))?;
        Ok(notes)
    }
}

fn append_log(rows: &mut Vec<String>, path: &Path) -> Result<()> {
    let mut bytes = Vec::new();
    regular(path)?.read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let trimmed = text.trim_end();
    if !trimmed.is_empty() {
        rows.extend(
            trimmed
                .replace("\r\n", "\n")
                .split([
                    '\n', '\r', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}',
                    '\u{2029}',
                ])
                .map(str::to_owned),
        );
    }
    Ok(())
}

pub fn run(args: &[PathBuf]) -> Result<()> {
    let mut input = io::stdin().lock();
    let result = match args {
        [mode, work] if mode == Path::new("survey") => {
            let survey: Survey = serde_json::from_reader(input)?;
            survey.write(work)?
        }
        [mode] if mode == Path::new("headers") => {
            let mut line = String::new();
            input.read_line(&mut line)?;
            let rules: Rules = serde_json::from_str(&line)?;
            let mut headers = Headers::default();
            loop {
                line.clear();
                if input.read_line(&mut line)? == 0 {
                    break;
                }
                let (path, size, hex): (String, u64, String) = serde_json::from_str(&line)?;
                headers.add(&rules, &path, size, &hex)?;
            }
            headers.finish(rules.most)?
        }
        _ => bail!("Expected build-plan survey WORK or build-plan headers"),
    };
    serde_json::to_writer(io::stdout().lock(), &result)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, os::unix::fs::symlink};

    #[test]
    fn reject_redirected_or_invalid_manifest_rows() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let dir = tmp.path().join("extract");
        fs::create_dir(&dir)?;
        let manifest = dir.join("romfs_manifest.tsv");
        let target = dir.join("other");
        fs::write(&target, b"/x\t5\t6162636465\n")?;
        symlink(&target, &manifest)?;
        let rules = Rules {
            known: vec![],
            ignore: vec![],
            most: 5,
        };
        assert!(Headers::read(tmp.path(), &rules).is_err());
        fs::remove_file(&manifest)?;
        for text in ["/only-path", "/x\t0", "/x\t-1\t00", "/x\t5\t0", "/x\t5\tzz"] {
            fs::write(&manifest, text)?;
            assert!(Headers::read(tmp.path(), &rules).is_err());
        }
        fs::write(&manifest, "/x\t1\tFF\n/y\t1\tff\n/z\t2\tff00\n")?;
        let rows = Headers::read(tmp.path(), &rules)?;
        assert_eq!(rows.len(), 4);
        assert_eq!(rows[2], "| 2 | 0.0 KB | `/y` | `ff` | `.` |");
        Ok(())
    }
}
