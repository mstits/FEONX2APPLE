// SPDX-License-Identifier: MIT
//! Offline Maxwell and Ampere shader translation, adapted from nxnative
//! dmsh_xlate/Program.cs (Copyright (c) 2026 nxnative contributors).
//!
//! Each job is independent. A retry starts from the original machine code,
//! with only verified descriptor answers and the requested precision carried
//! across passes. A geometry reader also requires its own decoded program.

use crate::{
    ir::Context,
    job::{IMAGE, Query, TEXTURE},
};
use anyhow::{Result, bail};
use serde_json::{Value, json};
use std::{
    env, fs,
    io::{self, Write},
    path::Path,
    process::ExitCode,
};

mod input;
mod metadata;
mod output;
mod query;
#[cfg(test)]
mod tests;

pub(crate) use input::{constants, conversion_error, integer};
pub(crate) use query::{Queries, format_name};

#[derive(Clone, Debug, Default)]
pub(crate) struct Shard {
    pub(crate) name: String,
    pub(crate) functions: Vec<String>,
    pub(crate) code: Vec<u32>,
}

impl Context {
    pub(crate) fn query_sampler_type(&mut self, handle: i32, bank: i32) -> Result<i32> {
        self.queries
            .sampler_type(&self.job, &mut self.notes, handle, bank)
    }

    pub(crate) fn query_texture_metadata_slot(&mut self, handle: i32, bank: i32) -> Result<i32> {
        self.queries
            .metadata_slot(&self.job, &mut self.notes, handle, bank)
    }

    pub(crate) fn query_texture_format(&mut self, handle: i32, bank: i32) -> Result<i32> {
        Queries::texture_format(&self.job, &mut self.notes, handle, bank)
    }

    pub(crate) fn record_texel_fetch_1d(&mut self, handle: i32) {
        self.queries.record_fetch(&self.job, handle);
    }

    fn resolve_queries(&self) -> Result<Option<query::Answers>> {
        let bindings = [
            (IMAGE, &self.resources.images),
            (TEXTURE, &self.resources.textures),
        ];
        let observations = bindings.into_iter().flat_map(|(kind, list)| {
            list.iter().filter(|s| s.set == 0).map(move |s| Query {
                kind,
                value: s.handle,
                bank: s.slot,
                ty: s.ty,
                length: s.array,
                accurate: i32::from(s.accurate),
            })
        });
        self.queries.resolve(&self.job, observations)
    }

    fn reflection(&self, key: &str) -> Value {
        let mut result = json!({
            "key":key, "stage":self.job["stage"], "notes":self.notes,
            "geometry_stride":self.geometry_stride, "uses_frag_coord":self.uses_frag_coord,
            "frag_out_map":self.frag_out_map,
        });
        self.resources.reflect(&mut result);
        if let Some(rt) = &self.rt {
            result["rt"] = rt.metadata(&self.job);
        }
        if !self.queries.fetch_1d.is_empty() {
            result["fetch1d"] = json!(self.queries.fetch_1d);
        }
        if !self.first_stores.is_empty() {
            result["first_store"] = self
                .first_stores
                .iter()
                .map(|&(reg, word, value)| json!({"reg":reg,"word":word,"value":value as u32}))
                .collect();
        }
        if !self.shards.is_empty() {
            result["rt_shards"] = self.shards.iter().map(|s| {
                json!({"name":s.name,"file":format!("{key}.{}.spv",s.name),"funcs":s.functions})
            }).collect();
        }
        result
    }
}

fn uses_double(ctx: &Context, words: &[u32]) -> Result<bool> {
    if ctx.shards.is_empty() {
        return output::has_double(words);
    }
    for shard in &ctx.shards {
        if output::has_double(&shard.code)? {
            return Ok(true);
        }
    }
    Ok(false)
}

struct Translation {
    ctx: Context,
    words: Vec<u32>,
    reader: Option<Vec<u32>>,
}

fn compile(job: &mut Value, code: &[u8]) -> Result<Translation> {
    input::validate(job)?;

    let (mut ctx, mut words) = crate::translate(job, code, Queries::default(), false)?;
    let answers = ctx.resolve_queries()?;
    if let Some(answers) = &answers {
        drop((ctx, words));
        (ctx, words) = crate::translate(job, code, Queries::new(answers.clone()), false)?;
    }
    let fresh_queries = || Queries::new(answers.clone().unwrap_or_default());
    if uses_double(&ctx, &words)? {
        drop((ctx, words));
        job["softfloat64"] = Value::Bool(true);
        (ctx, words) = crate::translate(job, code, fresh_queries(), false)?;
        ctx.notes
            .push("FP64 lowered to FP32 (DoubleToFloat)".to_owned());
    }

    let reader = if !job["geometry_topology"].is_null() {
        Some(crate::translate(job, code, fresh_queries(), true)?.1)
    } else {
        None
    };
    Ok(Translation { ctx, words, reader })
}

fn translate_job(job: &mut Value, dir: &Path) -> Result<()> {
    let key = input::string(&job["key"])?.to_owned();
    input::file_stem(&key)?;
    let code = input::read_code(job)?;
    let Translation {
        mut ctx,
        words,
        reader,
    } = compile(job, &code)?;

    // Finish translating and validating every module before publishing any
    // files. The resource sidecar is last, as in dmsh_build's cache contract.
    let main = if ctx.shards.is_empty() {
        let stage = job["stage"].as_str().unwrap_or_default();
        Some(output::binary(&code, stage, &words, &mut ctx.notes)?)
    } else {
        for shard in &ctx.shards {
            input::file_stem(&shard.name)?;
        }
        None
    };
    let sidecar = metadata::encode(&ctx.reflection(&key));
    if let Some(reader) = reader {
        fs::write(
            dir.join(format!("{key}.reader.spv")),
            output::bytes(&reader),
        )?;
    }
    if let Some(main) = main {
        fs::write(dir.join(format!("{key}.spv")), main)?;
    }
    for shard in ctx.shards {
        fs::write(
            dir.join(format!("{key}.{}.spv", shard.name)),
            output::bytes(&shard.code),
        )?;
    }
    fs::write(dir.join(format!("{key}.res.json")), sidecar)?;
    Ok(())
}

fn execute(
    path: &Path,
    dir: &Path,
    stack: bool,
    mut messages: impl Write,
) -> Result<(usize, usize)> {
    let data = fs::read(path)?;
    let jobs: Vec<Value> =
        serde_json::from_slice(data.strip_prefix(b"\xef\xbb\xbf").unwrap_or(&data))?;
    drop(data);
    fs::create_dir_all(dir)?;
    let total = jobs.len();
    let mut failed = 0;
    for mut job in jobs {
        if let Err(error) = translate_job(&mut job, dir) {
            failed += 1;
            let key = job["key"].as_str().unwrap_or("?");
            let message = error.root_cause().to_string();
            writeln!(
                messages,
                "[RED] {key}: {}",
                message.lines().next().unwrap_or_default()
            )?;
            if stack {
                writeln!(messages, "{error:?}")?;
            }
        }
    }
    Ok((total - failed, failed))
}

pub(crate) fn batch(path: &Path, dir: &Path) -> Result<ExitCode> {
    let (ok, failed) = execute(path, dir, env::var_os("DMSH_STACK").is_some(), io::stderr())?;
    println!("translated: {ok} ok, {failed} failed");
    Ok(if failed == 0 {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

/// Run the standalone translator with a JSON batch and an output directory.
pub fn run() -> Result<ExitCode> {
    let mut args = env::args_os().skip(1);
    match (args.next(), args.next(), args.next()) {
        (Some(flag), None, None) if flag == "--source-sha" => {
            println!(
                "{}",
                option_env!("FEONX_XLATE_SOURCE_SHA").unwrap_or("unknown")
            );
            Ok(ExitCode::SUCCESS)
        }
        (Some(path), Some(dir), None) => batch(Path::new(&path), Path::new(&dir)),
        _ => bail!("usage: dmsh_xlate <job.json> <output dir> | --source-sha"),
    }
}
