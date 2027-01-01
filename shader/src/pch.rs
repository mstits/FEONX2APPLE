//! Metal precompiled headers. A convention is eligible only if one shader
//! compiles to exactly the same AIR both ways. The worker owns Popen, open
//! source handles, fork-safe locks and the cache inherited by its children.
//! Adapted from nxnative's dmsh_pch.py (MIT).
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::path::Path;

/// Return only options added by spawn_run. Never pass file handles, child
/// input, environment variables or descriptor lists through the JSON bridge.
fn streams(fields: &Value) -> Result<Value> {
    let flag = |key: &str| {
        fields[key]
            .as_bool()
            .with_context(|| format!("Missing stream flag {key}"))
    };
    let pipe = fields["pipe"].as_i64().context("Missing pipe constant")?;
    let mut options = json!({});
    if flag("input")? {
        ensure!(
            !flag("stdin")?,
            "stdin and input arguments may not both be used."
        );
        options["stdin"] = pipe.into();
    }
    if flag("capture")? {
        ensure!(
            !flag("stdout")? && !flag("stderr")?,
            "stdout and stderr arguments may not both be used with capture_output."
        );
        options["stdout"] = pipe.into();
        options["stderr"] = pipe.into();
    }
    // On macOS this permits posix_spawn. The adapter serializes only Popen
    // so creation of pipes cannot race another worker's spawn.
    if !flag("pass_fds")? && !flag("close_fds")? {
        options["close_fds"] = false.into();
    }
    Ok(options)
}

/// Preserve all arguments, including repeated flags. Only the header builder
/// drops -c. Its two test compiles use exactly the requested convention.
/// Non-string arguments are opaque indices into the caller's argv.
fn probe(dir: &Path, metal: &[Value]) -> Value {
    let prefix = dir.join("prefix.h");
    let pch = dir.join("prefix.pch");
    let source = dir.join("probe.metal");
    let plain = dir.join("plain.air");
    let with_header = dir.join("header.air");
    let mut build: Vec<_> = metal.iter().filter(|a| *a != "-c").cloned().collect();
    build.extend([
        "-x".into(),
        "metal-header".into(),
        json!(prefix),
        "-o".into(),
        json!(pch),
    ]);
    let test = |use_header: bool, out: &Path| {
        let mut args = metal.to_vec();
        if use_header {
            args.extend(["-include-pch".into(), json!(pch)]);
        }
        args.extend([json!(source), "-o".into(), json!(out)]);
        json!([args, out])
    };
    json!({
        "files": [prefix, source],
        "pch": pch,
        "steps": [[build, null], test(false, &plain), test(true, &with_header)]
    })
}

fn rejection(header: bool, stderr: &str) -> String {
    let reason = if header {
        "it does not build"
    } else {
        "a test shader does not compile"
    };
    // Python str.strip also accepts the four ASCII information separators.
    let message: String = stderr
        .trim_matches(|c: char| c.is_whitespace() || ('\u{1c}'..='\u{1f}').contains(&c))
        .chars()
        .take(200)
        .collect();
    format!("{reason}: {message}")
}

fn verify(path: &str, air: &[Value]) -> Result<Value> {
    let [plain, header] = air else {
        bail!("Expected two Metal probe results");
    };
    // Compare complete, lossless snapshots. A command may have already
    // consumed or replaced its input by the time the next one returns.
    ensure!(
        plain.is_string() && header.is_string(),
        "Missing Metal probe bytes"
    );
    if plain == header {
        Ok(json!([path, null]))
    } else {
        Ok(json!([null, "a test shader compiled with it differs"]))
    }
}

fn compile(header: bool) -> Value {
    // The source name can enter a static initializer's symbol. Always read
    // stdin, including on the plain retry, and surface only that retry's
    // diagnostics on a failed accelerated compile.
    let mut attempts = Vec::with_capacity(2);
    if header {
        attempts.push(json!(["-include-pch", {"capture_output": true, "text": false}]));
    }
    attempts.push(json!([null, {"check": true}]));
    json!({"stdin": ["-x", "metal", "-", "-o"], "attempts": attempts})
}

// The shared packaging module records xcrun in all compiler identities.
// Direct tools are safe only with the SDK selected by that same xcrun.
fn ios_tools(paths: &[Value], convention: &[Value]) -> Result<Value> {
    let [compiler, sdk, linker] = paths else {
        bail!("Expected Metal compiler, SDK and linker paths");
    };
    if paths.iter().any(|p| p.as_str().is_none_or(str::is_empty)) {
        // An incomplete resolution is never cached. A subsequent call may
        // find the SDK even if DEVELOPER_DIR did not change.
        return Ok(Value::Null);
    }
    let mut command = vec![compiler.clone(), "-isysroot".into(), sdk.clone()];
    command.extend_from_slice(convention.get(4..).context("Incomplete Metal convention")?);
    Ok(json!([command, [linker]]))
}

// Inspect raw source bytes before resolving tools. Only vertex_value needs
// Metal 4.0. Preserve the caller's OSError when the source cannot be read.
fn ios_flags(source: &str, marker: &str, dialect: &str, depth: &[Value]) -> Result<Value> {
    let bytes = match std::fs::read(source) {
        Ok(data) => data,
        Err(e) => return Ok(json!([e.raw_os_error().context(e)?, null])),
    };
    let mut flags = Vec::with_capacity(depth.len() + 1);
    if marker.is_empty() || bytes.windows(marker.len()).any(|b| b == marker.as_bytes()) {
        flags.push(Value::from(dialect));
    }
    flags.extend_from_slice(depth);
    Ok(json!([null, flags]))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    let text = |name: &str| {
        fields[name]
            .as_str()
            .with_context(|| format!("Missing Metal {name}"))
    };
    let header = || {
        fields["header"]
            .as_bool()
            .context("Missing Metal header flag")
    };
    match action {
        "ios_tools" => ios_tools(
            fields["paths"]
                .as_array()
                .context("Missing Metal tool paths")?,
            fields["metal"]
                .as_array()
                .context("Missing Metal convention")?,
        ),
        "ios_flags" => ios_flags(
            text("source")?,
            text("marker")?,
            text("dialect")?,
            fields["depth"]
                .as_array()
                .context("Missing Metal depth flags")?,
        ),
        "streams" => streams(fields),
        "probe" => Ok(probe(
            Path::new(text("directory")?),
            fields["metal"]
                .as_array()
                .context("Missing Metal arguments")?,
        )),
        "reject" => Ok(rejection(header()?, text("stderr")?).into()),
        "verify" => verify(
            text("pch")?,
            fields["air"]
                .as_array()
                .context("Missing Metal probe results")?,
        ),
        "compile" => Ok(compile(header()?)),
        "notice" => Ok(format!(
            "note: no precompiled Metal header for {}, so each compile takes longer: {}",
            text("command")?,
            text("reason")?
        )
        .into()),
        "error" => Ok(format!(
            "{}: does not compile (the messages above say <stdin>)",
            text("source")?
        )
        .into()),
        _ => bail!("Unknown Metal header action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_convention() {
        let plan = probe(
            Path::new("dir"),
            &["metal".into(), "-c".into(), "-c".into(), "-cc1".into()],
        );
        assert_eq!(
            plan["steps"][0][0],
            json!([
                "metal",
                "-cc1",
                "-x",
                "metal-header",
                "dir/prefix.h",
                "-o",
                "dir/prefix.pch"
            ])
        );
        assert_eq!(
            plan["steps"][2][0],
            json!([
                "metal",
                "-c",
                "-c",
                "-cc1",
                "-include-pch",
                "dir/prefix.pch",
                "dir/probe.metal",
                "-o",
                "dir/header.air"
            ])
        );
        assert!(verify("p", &[]).is_err());
        assert!(verify("p", &[Value::Null, Value::Null]).is_err());
    }

    #[test]
    fn explicit_sdk_or_fallback() -> Result<()> {
        let mut paths = [Value::from("metal"), "sdk".into(), "linker".into()];
        let cmd = json!(["xcrun", "-sdk", "iphoneos", "metal", "-c"]);
        let convention = cmd.as_array().unwrap();
        assert_eq!(
            ios_tools(&paths, convention)?,
            json!([["metal", "-isysroot", "sdk", "-c"], ["linker"]])
        );
        paths[1] = "".into();
        assert!(ios_tools(&paths, convention)?.is_null());
        Ok(())
    }

    #[test]
    fn compile_fallback() {
        let plain = compile(false);
        let accelerated = compile(true);
        assert_eq!(plain["attempts"][0], accelerated["attempts"][1]);
        assert_eq!(plain["stdin"], json!(["-x", "metal", "-", "-o"]));
        assert_eq!(accelerated["attempts"][0][1]["text"], false);
        let warning = format!("\u{1e} {}!", "Ω".repeat(200));
        assert_eq!(
            rejection(true, &warning),
            format!("it does not build: {}", "Ω".repeat(200))
        );
    }
}
