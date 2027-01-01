// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Offline pipeline configuration. The script's initial worker probe also
//! returns the host specialization table and parses a direct CLI invocation.
use anyhow::{Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{io, path::PathBuf};

// A compiler group can use more than 2 GiB. Allow three logical CPUs and
// 6 GiB per worker to leave room for the rest of a build on a small Mac.
pub(crate) fn base_jobs(cpus: u64, memory: u64) -> u64 {
    (cpus / 3).min(memory / (6 << 30)).max(1)
}

// The chain header remains the sole source of specialization indices.
#[derive(Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
struct Abi {
    border_fc: u32,
    blend_zero_fc: u32,
    blend_round_fc: u32,
    blend_fc_dynamic: u32,
    pool_mark_fc: u32,
    sparse_off_fc: u32,
    sb_fits_fc: u32,
    gmem_wide_fc: u32,
    mwa_fc: u32,
}

impl Abi {
    // Match pre_fn and fn_load. Keep dynamic blend and ROP words so that
    // the same base is usable before the draw's specialization is ready.
    fn constants(&self) -> Value {
        json!([
            ["dm_border_off", self.border_fc, true],
            ["dm_bz_fc", self.blend_zero_fc, self.blend_fc_dynamic],
            ["dm_rop_fc", self.blend_round_fc, self.blend_fc_dynamic],
            ["dm_pool_mark_off", self.pool_mark_fc, false],
            ["dm_sparse_off", self.sparse_off_fc, true],
            ["dm_sb_fits", self.sb_fits_fc, u32::MAX],
            ["dm_gmem_wide", self.gmem_wide_fc, false],
            ["dm_mwa3_fc", self.mwa_fc, false]
        ])
    }
}

#[derive(Deserialize)]
struct Defaults {
    batch: u64,
    pipelines: u64,
    objects: u64,
    bytes: u64,
    jobs: u64,
    base_jobs: u64,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Init {
        abi: Abi,
        cpus: u64,
        memory: u64,
        argv: Option<Vec<String>>,
    },
    Parse {
        argv: Vec<String>,
        defaults: Defaults,
    },
}

const MAX_FAILED: u64 = 8;
const COMPUTE_BATCH: u64 = 16;

fn init(abi: Abi, cpus: u64, memory: u64, argv: Option<Vec<String>>) -> Value {
    // Archive offsets are 32-bit. Leave room both before __metallib and
    // after it, where a Metal 3 archive reader can silently miss a record.
    let defaults = Defaults {
        batch: 1000,
        pipelines: 64_000,
        objects: 3 << 30,
        bytes: 7 << 29,
        jobs: (cpus / 2).max(1),
        base_jobs: base_jobs(cpus, memory),
    };
    // iOS needs target-side rounding for float16 outputs. A Mac build
    // leaves the choice to the device probe. Keep the ballot rewrite off.
    json!({
        "constants": abi.constants(),
        "rop_f16": {"ios": "1"},
        "limits": [defaults.batch, MAX_FAILED, COMPUTE_BATCH, defaults.jobs, defaults.base_jobs],
        "parts": [defaults.objects, defaults.bytes, 1u64 << 32, defaults.pipelines],
        "cli": argv.map(|args| cli(&args, defaults)),
    })
}

#[derive(Clone, Copy)]
enum Kind {
    Required,
    Text(Option<&'static str>),
    Choice(&'static [&'static str], Option<&'static str>),
    Integer(u64),
    Append,
    Flag,
}

use Kind::*;

// The order is also argparse's namespace and usage order. Keep help text
// borrowed on the normal path. Only the usage response expands archive sizes.
type Spec = (&'static str, Kind, &'static str);

fn options(d: &Defaults) -> [Spec; 18] {
    [
        (
            "msl",
            Required,
            "the shader libraries, b-<chain version> (with their reflection <key>_b.json)",
        ),
        (
            "game",
            Text(None),
            "the game profile: its pair lists and depth_mode key",
        ),
        (
            "pairs",
            Append,
            "shader_pairs.tsv, then pso_pairs.tsv (missing files are skipped; default: the profile's)",
        ),
        (
            "out",
            Required,
            "the folder the app bundles (archives and stamp)",
        ),
        ("work", Required, "the script, keys and logs"),
        (
            "gpu",
            Text(Some("g18p")),
            "GPU architectures, comma-separated (default g18p)",
        ),
        (
            "depth",
            Choice(&["gl", "zero"], None),
            "the game's NVN depth mode (default: the profile's depth_mode, else gl: near = -w)",
        ),
        ("platform", Choice(&["ios", "macos"], Some("ios")), ""),
        (
            "os-min",
            Text(None),
            "minimum OS of the archives (default: iOS, the SDK's major version; macOS, this Mac's)",
        ),
        (
            "script-only",
            Flag,
            "write the script and the stamp, run no metal-tt",
        ),
        (
            "batch-size",
            Integer(d.batch),
            "compile sequential groups of at most N bases and merge with metal-pack, when there \
             are more (default %(default)s; 0: one compiler invocation)",
        ),
        (
            "part-pipelines",
            Integer(0),
            "at most N pipelines in one archive file, the groups past it in more files",
        ),
        (
            "shader-map",
            Append,
            "shader_map.tsv: its compute shaders get pipelines (default: the profile's)",
        ),
        (
            "manifest",
            Append,
            "pso_manifest.tsv: its C rows first (default: the profile's)",
        ),
        ("no-compute", Flag, "no compute pipelines, the bases alone"),
        (
            "jobs",
            Integer(d.jobs),
            "metal-tt runs at a time for the compute pipelines (default %(default)s, half the logical CPUs)",
        ),
        (
            "base-jobs",
            Integer(d.base_jobs),
            "metal-tt runs at a time for the groups of bases (default %(default)s: a third of the \
             logical CPUs, at most one per 6 GiB of memory)",
        ),
        (
            "prewarm-host",
            Text(None),
            "a Mac host built from this checkout for this profile (make -C dm/host GAME=<id>): \
             its prebuild tool makes the prewarm lists' R and M rows' pipelines from these \
             libraries, and metal-tt compiles them for each --gpu (<arch>-prewarm-<NN>.mtl4a \
             with its index); without it there are none",
        ),
    ]
}

impl Kind {
    fn default_value(self) -> Value {
        match self {
            Flag => Value::Bool(false),
            Integer(n) => Value::from(n),
            Text(s) | Choice(_, s) => json!(s),
            Required | Append => Value::Null,
        }
    }

    fn metadata(self) -> Value {
        match self {
            Flag => json!({"action":"store_true"}),
            Append => json!({"action":"append"}),
            Required => json!({"required":true}),
            Integer(n) => json!({"type":"int","default":n}),
            Choice(values, default) => json!({"choices":values,"default":default}),
            Text(default) => json!({"default":default}),
        }
    }
}

// A long abbreviation must name exactly one option. Exact names take
// precedence even if a future switch extends an existing name.
fn option(key: &str, specs: &[Spec]) -> Option<usize> {
    if let Some(i) = specs.iter().position(|(name, _, _)| *name == key) {
        return Some(i);
    }
    let mut matches = specs
        .iter()
        .enumerate()
        .filter(|(_, (name, _, _))| name.starts_with(key));
    let (index, _) = matches.next()?;
    matches.next().is_none().then_some(index)
}

// Let the interpreter format help and diagnostics and handle uncommon
// numeric forms, including Unicode digits and arbitrary-sized integers.
fn parse(argv: &[String], specs: &[Spec]) -> Option<Vec<(String, Value)>> {
    let mut fields: Vec<_> = specs
        .iter()
        .map(|(name, kind, _)| (name.replace('-', "_"), kind.default_value()))
        .collect();
    let mut args = argv.iter().map(String::as_str);
    while let Some(word) = args.next() {
        let token = word.strip_prefix("--")?;
        let (key, attached) = match token.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (token, None),
        };
        let index = option(key, specs)?;
        let field = &mut fields[index].1;
        let kind = specs[index].1;
        if matches!(kind, Flag) {
            if attached.is_some() {
                return None;
            }
            *field = Value::Bool(true);
            continue;
        }
        let text = match attached {
            Some(text) => text,
            None => {
                let text = args.next()?;
                if text.starts_with('-') && text != "-" && !matches!(kind, Integer(_)) {
                    return None;
                }
                text
            }
        };
        match kind {
            Integer(_) => *field = text.parse::<i64>().ok()?.into(),
            Choice(allowed, _) if !allowed.contains(&text) => return None,
            Append => {
                if field.is_null() {
                    *field = Value::Array(Vec::new());
                }
                field.as_array_mut()?.push(text.into());
            }
            _ => *field = text.into(),
        }
    }
    for ((name, kind, _), (_, value)) in specs.iter().zip(&fields) {
        if matches!(kind, Required) && value.is_null() {
            return None;
        }
        if matches!(*name, "batch-size" | "part-pipelines") && value.as_i64()? < 0 {
            return None;
        }
    }
    Some(fields)
}

fn cli(argv: &[String], defaults: Defaults) -> Value {
    let specs = options(&defaults);
    if let Some(fields) = parse(argv, &specs) {
        return json!({"fields":fields});
    }
    let options: Vec<_> = specs
        .into_iter()
        .map(|(name, kind, help)| {
            let mut metadata = kind.metadata();
            if name == "part-pipelines" {
                let gib = (1u64 << 30) as f64;
                metadata["help"] = format!(
                    "{help} (default {}; and {} GiB code/data, {} GiB total)",
                    defaults.pipelines,
                    defaults.objects as f64 / gib,
                    defaults.bytes as f64 / gib
                )
                .into();
            } else if !help.is_empty() {
                metadata["help"] = help.into();
            }
            (format!("--{name}"), metadata)
        })
        .collect();
    json!({
        "description": "Build the pipeline archive of a game's shader pairs offline (metal-tt)",
        "options": options,
    })
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(
        args.is_empty(),
        "pso-config reads one JSON request on stdin"
    );
    let answer = match serde_json::from_reader(io::stdin().lock())? {
        Request::Init {
            abi,
            cpus,
            memory,
            argv,
        } => init(abi, cpus, memory, argv),
        Request::Parse { argv, defaults } => cli(&argv, defaults),
    };
    serde_json::to_writer(io::stdout().lock(), &answer)?;
    Ok(())
}
