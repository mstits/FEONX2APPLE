//! Offline shader build plans. Transactions, image callbacks and opaque
//! library bytes stay in the worker. The bridge carries names and metadata.
use crate::{cache, compiler};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::path::Path;

fn text(v: &Value) -> Result<&str> {
    v.as_str().context("Expected a shader stage string")
}

fn list(v: &Value) -> Result<&[Value]> {
    v.as_array()
        .map(Vec::as_slice)
        .context("Expected shader stage rows")
}

// Cache identity uses the command recorded by the chain, not local SDK
// paths, precompiled headers or the parser's raised nesting limit.
fn metal(f: &Value) -> Result<Value> {
    let flags = list(&f["flags"])?
        .iter()
        .map(text)
        .collect::<Result<Vec<_>>>()?;
    let record = format!("{}; xcrun -sdk macosx metallib", flags.join(" "));
    let mut run = Vec::new();
    let mut link = Vec::new();
    let fingerprint = if f["paths"].is_null() {
        "runtime source".to_owned()
    } else {
        let [compiler, sdk, linker] = list(&f["paths"])? else {
            bail!("Expected the Mac compiler, SDK and linker");
        };
        run.extend([text(compiler)?, "-isysroot", text(sdk)?]);
        run.extend_from_slice(flags.get(4..).unwrap_or_default());
        link.push(text(linker)?);
        let mac = text(&f["mac"])?;
        if let Some(ios) = f["ios"].as_str() {
            format!("{mac}\0iphoneos\0{ios}")
        } else {
            mac.to_owned()
        }
    };
    Ok(json!([
        record,
        run,
        link,
        ["-fbracket-depth=1024"],
        fingerprint
    ]))
}

fn fingerprint(f: &Value) -> Result<Value> {
    let mut parts = Vec::new();
    for name in [
        "lock", "options", "xlate", "cross", "xc", "mac", "ios", "metal",
    ] {
        let tag = if name == "cross" { "spirv-cross" } else { name };
        parts.extend([tag, text(&f[name])?]);
    }
    Ok(Value::String(parts.join("\0")))
}

fn stage_id(out: &str) -> String {
    let digest = Sha256::digest(out);
    let id = u64::from_be_bytes(digest[..8].try_into().unwrap());
    format!("stage/{id:016x}")
}

// Flatten once, retaining the order in which STORE.put_file sees each
// completed output. A rollback or cache reset must leave all files intact.
fn stage(f: &Value) -> Result<Value> {
    let prefix = text(&f["prefix"])?;
    let roots = list(&f["roots"])?;
    ensure!(roots.len() == 2, "Expected both shader stage roots");
    let groups = compiler::run("stage", f)?;
    let mut paths = Vec::new();
    for ((label, root), group) in ["mac", "ios"].into_iter().zip(roots).zip(list(&groups)?) {
        let dir = Path::new(text(root)?);
        for file in list(group)? {
            let file = text(file)?;
            paths.push((format!("{prefix}/{label}/{file}"), dir.join(file)));
        }
    }
    Ok(serde_json::to_value(paths)?)
}

// Cache lookups need only the names. A publish or restore needs the same
// transfers in reverse, with reflection routed through the JSON codec.
fn outputs(f: &Value) -> Result<Value> {
    let files = cache::run("outputs", f)?;
    if files.is_null() || f["transfer"] != true {
        return Ok(files);
    }
    let root = Path::new(text(&f["directory"])?);
    let prefix = text(&f["prefix"])?;
    let names = list(&files)?;
    let mut rows = Vec::with_capacity(names.len());
    for file in names {
        let file = text(file)?;
        rows.push((
            format!("{prefix}{file}"),
            root.join(file),
            file.ends_with(".json"),
        ));
    }
    Ok(serde_json::to_value(rows)?)
}

// A reset invalidates even a successful image write. Before the writer
// starts, preserve the previous image. A partial build never owns its stamp.
fn failure(f: &Value) -> Result<Value> {
    let mut cleanup = Vec::new();
    let reset = f["reset"] == true;
    let message = if reset {
        let image = text(&f["image"])?;
        if f["attempted"] == true {
            cleanup.push(Path::new(image).to_owned());
        }
        format!(
            "[RED] the shader compile cache was reset during this build, dropping staged outputs; {image} was not written. Run the build again (or set DMSH_CAS to a local drive if the build folder is on a network share)"
        )
    } else {
        let policy = compiler::run("failure", f)?;
        if policy[0] == false {
            return Ok(json!([false, policy[1], []]));
        }
        text(&policy[1])?.to_owned()
    };
    if let Some(stamp) = f["stamp"].as_str() {
        let dir = text(&f["dir"])?;
        let scratch = text(&f["scratch"])?;
        cleanup.push(Path::new(dir).join(stamp));
        if dir != scratch {
            cleanup.push(Path::new(scratch).join(stamp));
        }
    }
    Ok(json!([true, message, cleanup]))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        "metal" => metal(fields),
        "fingerprint" => fingerprint(fields),
        "id" => Ok(Value::String(stage_id(text(&fields["out"])?))),
        "stage" => stage(fields),
        "outputs" => outputs(fields),
        "failure" => failure(fields),
        _ => bail!("Unknown shader staging action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stage_is_first_eight_sha256_bytes() {
        assert_eq!(stage_id("abc"), "stage/ba7816bf8f01cfea");
    }

    #[test]
    fn reset_before_writer_preserves_image_and_partial_stamp() -> Result<()> {
        let mut f = json!({"reset":true, "image":"out.img","dir":"out","scratch":"out"});
        assert_eq!(failure(&f)?[2], json!([]));
        f["stamp"] = "inputs.tsv".into();
        f["attempted"] = true.into();
        assert_eq!(failure(&f)?[2], json!(["out.img", "out/inputs.tsv"]));
        Ok(())
    }

    #[test]
    fn restore_failure_invalidates_both_full_stamps() -> Result<()> {
        let f = json!({"image":"out.img","dir":"out","scratch":"work","stamp":"inputs.tsv",
            "error":"failed","second":"failed again","full":true});
        assert_eq!(
            failure(&f)?[2],
            json!(["out/inputs.tsv", "work/inputs.tsv"])
        );
        Ok(())
    }
}
