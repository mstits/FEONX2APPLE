// SPDX-License-Identifier: MIT
//! Direct prewarm validation, host export and compilation for both new and
//! reused pair archives. Keep a single exporter alive across host callbacks,
//! including rollback and removal of stale prewarm files.
use crate::{pso_compiler::Pipe, pso_export};
use anyhow::{Result, bail, ensure};
use serde::Deserialize;
use std::{
    io,
    path::{Path, PathBuf},
    time::Instant,
};

const PREFIX: &str = "pso_offline: prewarm:";

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Request {
    Update(Update),
}

#[derive(Deserialize)]
struct Update {
    host: Option<String>,
    has_rows: bool,
    count: usize,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
enum Reply {
    Dispatch {
        request: Box<pso_export::Request>,
    },
    Exported {
        reused: bool,
    },
    Compiled {
        sizes: Vec<u64>,
        omitted: Vec<[String; 4]>,
    },
    Failed {
        reason: String,
    },
    Cleared,
}

// The same Python export and cleanup callbacks also serve standalone
// callers. During an update their requests stay on this worker's pipe.
fn reply(pipe: &mut Pipe<'_>) -> Result<Reply> {
    loop {
        // The exporter can receive an entire manifest here. It is a document,
        // unlike the bounded status replies used for individual compilations.
        match pipe.read_document()? {
            Reply::Dispatch { request } => match pso_export::process(*request) {
                Ok(value) => pipe.send((true, value))?,
                Err(e) => pipe.send((false, e.to_string()))?,
            },
            answer => return Ok(answer),
        }
    }
}

fn clear(pipe: &mut Pipe<'_>, message: &str, status: &str, after: &str) -> Result<()> {
    pipe.send(("clear", message))?;
    ensure!(
        matches!(reply(pipe)?, Reply::Cleared),
        "Invalid prewarm cleanup result"
    );
    pipe.send(("done", after, status))
}

fn failed(pipe: &mut Pipe<'_>, reason: &str) -> Result<()> {
    let message = format!(
        "[RED] {PREFIX} {reason}\n[RED] {PREFIX} the app has no prewarm files; the device builds the prewarm lists' pipelines at its first start"
    );
    clear(pipe, "", "none (failed)", &message)
}

fn update(pipe: &mut Pipe<'_>, request: Update) -> Result<()> {
    let Some(host) = request.host.filter(|s| !s.is_empty()) else {
        return clear(pipe, "", "none (no --prewarm-host)", "");
    };
    if !request.has_rows {
        return clear(pipe, "", "none (the prewarm lists have no R or M rows)", "");
    }
    if !Path::new(&host).is_file() {
        return clear(
            pipe,
            &format!(
                "[RED] {PREFIX} no host at {host}: the device builds the prewarm lists' pipelines"
            ),
            &format!("none (no host at {host})"),
            "",
        );
    }
    let started = Instant::now();
    let count = request.count;
    pipe.send((
        "export",
        format!("{PREFIX} {count} R and M rows, exporting descriptors ..."),
    ))?;
    let reused = match reply(pipe)? {
        Reply::Exported { reused } => reused,
        Reply::Failed { reason } => return failed(pipe, &reason),
        _ => bail!("Invalid prewarm export result"),
    };
    pipe.send((
        "compile",
        if reused {
            "pso_offline: prewarm: exported descriptors reused (inputs unchanged)"
        } else {
            ""
        },
    ))?;
    let (sizes, omitted) = match reply(pipe)? {
        Reply::Compiled { sizes, omitted } => (sizes, omitted),
        Reply::Failed { reason } => return failed(pipe, &reason),
        _ => bail!("Invalid prewarm compilation result"),
    };
    let size = sizes.iter().copied().map(u128::from).sum::<u128>() as f64 / 1048576.;
    let status = format!(
        "{} files ({size:.0} MB) from {count} rows, {} pipelines left out (metal-tt could not compile them: left to the device)",
        sizes.len(),
        omitted.len()
    );
    let mut log = String::new();
    for [arch, name, kind, why] in omitted {
        use std::fmt::Write;
        writeln!(
            log,
            "[RED] {PREFIX} {arch}: metal-tt cannot compile a pipeline of {name} ({kind}: {why}): left out, the device builds it"
        )?;
    }
    log.push_str(&format!(
        "{PREFIX} {status}, {:.0} s",
        started.elapsed().as_secs_f64()
    ));
    pipe.send(("done", log, status))
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Usage: feo-pack pso-prebuild");
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut pipe = Pipe::new(&mut input, &mut output);
    let Request::Update(request) = pipe.read()?;
    update(&mut pipe, request)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_files_must_be_cleared_before_returning_a_status() -> Result<()> {
        for response in [
            b"".as_slice(),
            b"{\"op\":\"cleared\"}",
            b"{\"op\":\"exported\",\"reused\":true}\n",
        ] {
            let mut input = response;
            let mut output = Vec::new();
            let mut pipe = Pipe::new(&mut input, &mut output);
            assert!(
                update(
                    &mut pipe,
                    Update {
                        host: None,
                        has_rows: false,
                        count: 0
                    }
                )
                .is_err()
            );
            assert_eq!(String::from_utf8(output)?, "[\"clear\",\"\"]\n");
        }
        Ok(())
    }

    #[test]
    fn one_failed_export_can_still_service_cleanup() -> Result<()> {
        let mut input = br#"{"op":"dispatch","request":{"op":"tables","map":""}}
{"op":"cleared"}
"#
        .as_slice();
        let mut output = Vec::new();
        failed(&mut Pipe::new(&mut input, &mut output), "fixture")?;
        let result = String::from_utf8(output)?;
        assert!(result.starts_with("[\"clear\",\"\"]\n[true,[]]\n"));
        assert!(result.contains("none (failed)"));
        Ok(())
    }
}
