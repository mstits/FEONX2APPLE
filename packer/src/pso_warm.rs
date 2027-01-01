// SPDX-License-Identifier: MIT
//! Compile exported Metal pipelines in order. Keep one copy of the resolved
//! libraries through a whole retry session. Only the Python owner of the
//! scratch directory calls the library resolver and Apple tools.
use crate::{
    metal_jobs::canonical,
    pso_archive::validate_arch,
    pso_batch::{self, Batch, Driver},
    pso_compiler::{Pipe, compiler_line},
    pso_planner, pso_records,
};
use anyhow::{Result, bail, ensure};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{DeserializeOwned, MapAccess, Visitor},
};
use serde_json::{
    Value,
    value::{RawValue, to_raw_value},
};
use std::{
    collections::{HashMap, HashSet},
    fmt, fs, io,
    path::{Path, PathBuf},
};

const FUNCTIONS: &str = "function_descriptors";
const SPECIALIZED: &str = "specialized_function_descriptors";
const PIPELINES: &str = "pipeline_descriptors";

// The exporter also writes private fields. Preserve their insertion order,
// large integers, float spelling and nesting even when retrying a single row.
#[derive(Default, Clone)]
struct Object(Vec<(String, Box<RawValue>)>);

impl<'de> Deserialize<'de> for Object {
    fn deserialize<D: Deserializer<'de>>(de: D) -> Result<Self, D::Error> {
        struct Fields;
        impl<'de> Visitor<'de> for Fields {
            type Value = Object;
            fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
                f.write_str("a Metal descriptor")
            }
            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Object, A::Error> {
                let mut fields = Vec::new();
                while let Some(entry) = map.next_entry()? {
                    fields.push(entry);
                }
                Ok(Object(fields))
            }
        }
        de.deserialize_map(Fields)
    }
}

impl Serialize for Object {
    fn serialize<S: Serializer>(&self, ser: S) -> Result<S::Ok, S::Error> {
        ser.collect_map(self.0.iter().map(|(k, v)| (k, v)))
    }
}

impl Object {
    fn get<T: DeserializeOwned + Default>(&self, key: &str) -> Result<T> {
        if let Some((_, raw)) = self.0.iter().find(|(k, _)| k == key) {
            Ok(serde_json::from_str::<Option<T>>(raw.get())?.unwrap_or_default())
        } else {
            Ok(T::default())
        }
    }
    fn set(&mut self, key: &str, value: impl Serialize) -> Result<()> {
        let raw = to_raw_value(&value)?;
        if let Some((_, old)) = self.0.iter_mut().find(|(k, _)| k == key) {
            *old = raw;
        } else {
            self.0.push((key.to_owned(), raw));
        }
        Ok(())
    }
    fn publish(&self, path: &Path) -> Result<()> {
        pso_planner::publish(path, canonical(self)?.as_bytes())
    }
    fn extra(&mut self, more: Vec<Object>) -> Result<()> {
        let mut functions: Object = self.get(FUNCTIONS)?;
        let mut all: Vec<Object> = functions.get(SPECIALIZED)?;
        // Only existing labels suppress extras. Two fields of one pipeline
        // can request the same new specialization in a single retry.
        let seen: HashSet<String> = all
            .iter()
            .map(|entry| entry.get("label"))
            .collect::<Result<_>>()?;
        for entry in more {
            if !seen.contains(&entry.get::<String>("label")?) {
                all.push(entry);
            }
        }
        functions.set(SPECIALIZED, all)?;
        self.set(FUNCTIONS, functions)
    }
}

#[derive(Deserialize)]
struct Sparse {
    fields: Vec<String>,
    sparse_id: u32,
}

impl Sparse {
    fn fallback(&self, config: &Object, mut desc: Object) -> Result<Option<(Object, Vec<Object>)>> {
        let functions: Object = config.get(FUNCTIONS)?;
        let all: Vec<Object> = functions.get(SPECIALIZED)?;
        let mut labels = HashMap::new();
        for entry in all {
            labels.insert(entry.get::<String>("label")?, entry);
        }
        let mut extra = vec![];
        for field in &self.fields {
            let reference: Value = desc.get(field)?;
            let Some(label) = reference.as_str().and_then(|s| s.strip_prefix("fnd:")) else {
                continue;
            };
            let Some(function) = labels.get(label) else {
                continue;
            };
            let mut values: Vec<Object> = function.get("constant_values")?;
            let mut hit = false;
            for constant in &mut values {
                if constant.get::<String>("id_type")? == "FunctionConstantIndex"
                    && constant.get::<Value>("id")?["data"].as_f64()
                        == Some(f64::from(self.sparse_id))
                    && constant.get::<String>("value_type")? == "ConstantBool"
                    && constant.get::<Value>("value")?["data"] == true
                {
                    constant.set("value", serde_json::json!({"data":false}))?;
                    hit = true;
                }
            }
            if hit {
                let mut copy = function.clone();
                copy.set("label", format!("{label}.sp"))?;
                copy.set("constant_values", values)?;
                extra.push(copy);
                desc.set(field, format!("fnd:{label}.sp"))?;
            }
        }
        Ok((!extra.is_empty()).then_some((desc, extra)))
    }
}

#[derive(Deserialize)]
struct Row {
    kind: String,
    desc: Box<RawValue>,
}

#[derive(Deserialize)]
struct Plan {
    arch: String,
    work: PathBuf,
    dst: PathBuf,
    sdk: String,
    max_failed: i64,
    sparse: Sparse,
    kinds: Vec<String>,
    size: usize,
    entries: Option<Vec<Row>>,
    config: Object,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Request {
    Sparse {
        config: Object,
        desc: Object,
        sparse: Sparse,
    },
    Extra {
        config: Object,
        extra: Vec<Object>,
        pd: Box<RawValue>,
    },
    Compile(Box<Plan>),
}

struct Group<'a, 'b> {
    pipe: &'a mut Pipe<'b>,
    plan: &'a mut Plan,
    directory: PathBuf,
    path: PathBuf,
    part: PathBuf,
    pieces: Vec<PathBuf>,
    rows: &'a [Row],
    positions: &'a [usize],
    batch: bool,
    prefix: &'a str,
    omitted: &'a mut Vec<(usize, String, String)>,
}

impl Group<'_, '_> {
    fn compile(&mut self, n: usize) -> Result<Option<String>> {
        self.pipe
            .trial(("trial", &self.path, &self.part, &self.directory, n))
    }
    fn isolate(&mut self) -> Result<()> {
        let n = self.rows.len();
        let max = self.plan.max_failed.max((n / 20) as i64);
        pso_batch::isolate(
            Batch {
                functions: vec![vec![]; n],
                known: HashSet::new(),
                clean: HashSet::new(),
                first: None,
                limits: [max, max.max((n / 4) as i64)],
                recover: true,
                save: true,
                merge: true,
            },
            self,
        )
    }
}

impl Driver for Group<'_, '_> {
    fn trial(&mut self, indices: &[usize]) -> Result<Option<String>> {
        let mut kinds: Vec<(&str, Vec<&RawValue>)> = vec![];
        for &index in indices {
            let row = &self.rows[index];
            if let Some((_, rows)) = kinds.iter_mut().find(|(kind, _)| *kind == row.kind) {
                rows.push(&row.desc);
            } else {
                kinds.push((&row.kind, vec![&row.desc]));
            }
        }
        let mut pd = Object::default();
        for (kind, rows) in kinds {
            pd.set(kind, rows)?;
        }
        self.plan.config.set(PIPELINES, pd)?;
        self.plan.config.publish(&self.path)?;
        self.compile(indices.len())
    }

    fn recover(&mut self, i: usize, why: &str) -> Result<bool> {
        let row = &self.rows[i];
        let Some((desc, extra)) = self
            .plan
            .sparse
            .fallback(&self.plan.config, serde_json::from_str(row.desc.get())?)?
        else {
            return Ok(false);
        };
        let mut pd = Object::default();
        pd.set(&row.kind, [desc])?;
        let mut retry = self.plan.config.clone();
        retry.extra(extra)?;
        retry.set(PIPELINES, pd)?;
        retry.publish(&self.path)?;
        if self.compile(1)?.is_some() {
            return Ok(false);
        }
        if self.batch {
            self.pipe
                .call::<()>(("sparse", self.positions[i], &row.kind))?;
        }
        self.pipe.call::<()>((
            "say",
            format!(
                "{}: compiled a pipeline ({}) with dm_sparse_off=false after compiler failure ({})",
                self.prefix,
                row.kind,
                compiler_line(why)
            ),
        ))?;
        Ok(true)
    }
    fn clean(&mut self, _: &[usize]) -> Result<()> {
        Ok(())
    }
    fn bad(&mut self, i: usize, why: &str, _: &[usize]) -> Result<()> {
        self.omitted.push((
            self.positions[i],
            self.rows[i].kind.clone(),
            if self.batch {
                compiler_line(why)
            } else {
                why.to_owned()
            },
        ));
        Ok(())
    }
    fn start(&mut self, n: usize) -> Result<()> {
        self.pipe.call((
            "say",
            format!(
                "{}: metal-tt failed on {n} pipelines, isolating ...",
                self.prefix
            ),
        ))
    }
    fn save(&mut self) -> Result<()> {
        let dir = self.directory.join("iso");
        if self.pieces.is_empty() {
            fs::create_dir(&dir)?;
        }
        let path = dir.join(format!("{:05}.mtl4a", self.pieces.len()));
        fs::rename(&self.part, &path)?;
        self.pieces.push(path);
        Ok(())
    }
    fn merge(&mut self) -> Result<()> {
        self.pipe
            .pieces(("merge", &self.pieces, &self.part, &self.directory))
    }
}

fn unlink(path: &Path) -> Result<()> {
    if let Err(e) = fs::remove_file(path)
        && e.kind() != io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(())
}

fn tail(text: &str) -> &str {
    let at = text.char_indices().rev().nth(1999).map_or(0, |(i, _)| i);
    &text[at..]
}

impl Plan {
    fn script_rows(&self) -> Result<Vec<Row>> {
        let groups: Object = self.config.get(PIPELINES)?;
        let mut rows = vec![];
        for kind in &self.kinds {
            let descs: Vec<Box<RawValue>> = groups.get(kind)?;
            rows.extend(descs.into_iter().map(|desc| Row {
                kind: kind.clone(),
                desc,
            }));
        }
        Ok(rows)
    }
    fn merge(&self, pipe: &mut Pipe<'_>, pieces: &[PathBuf]) -> Result<PathBuf> {
        let arch = &self.arch;
        let mut name = self.dst.as_os_str().to_owned();
        name.push(".partial");
        let part = PathBuf::from(name);
        unlink(&part)?;
        if let [only] = pieces {
            fs::rename(only, &part)?;
            return Ok(part);
        }
        let log = self.work.join(format!("metal-pack.{arch}.log"));
        let mut cmd: Vec<PathBuf> = ["xcrun", "-sdk", &self.sdk, "metal-pack", "-nthreads", "1"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
        cmd.extend_from_slice(pieces);
        cmd.extend([PathBuf::from("-o"), part.clone()]);
        let code: i32 = pipe.call(("pack", cmd, &log))?;
        if code != 0
            || !part
                .symlink_metadata()
                .is_ok_and(|m| m.is_file() && m.len() > 0)
        {
            unlink(&part)?;
            let text = fs::read_to_string(log)?
                .replace("\r\n", "\n")
                .replace('\r', "\n");
            bail!(
                "metal-pack failed for {arch} (exit {code}): {}",
                tail(&text)
            )
        }
        Ok(part)
    }

    fn run(mut self, pipe: &mut Pipe<'_>) -> Result<()> {
        validate_arch(&self.arch)?;
        let batch = self.entries.is_some();
        let rows = match self.entries.take() {
            Some(entries) => entries,
            None => self.script_rows()?,
        };
        ensure!(batch || !rows.is_empty(), "a script without pipelines");
        pipe.call::<()>(("prepare",))?;
        if batch {
            let path = self.work.join("batch.mtl4-json");
            self.config.publish(&path)?;
            self.config = pipe.call(("resolve", path))?;
        }
        let size = if batch || self.size == 0 {
            rows.len()
        } else {
            self.size
        };
        ensure!(
            size > 0,
            "[RED] pso_offline: metal-tt failed: no pipeline to compile"
        );
        let positions: Vec<usize> =
            pso_records::positions(rows.iter().map(|r| r.kind.as_str())).collect();
        let prefix = if batch {
            format!("pso_offline: prewarm: {}", self.arch)
        } else {
            format!("pso_offline: {}", self.arch)
        };
        let mut omitted = vec![];
        let mut pieces = vec![];
        for (i, (items, positions)) in rows.chunks(size).zip(positions.chunks(size)).enumerate() {
            let directory = if batch {
                self.work.clone()
            } else {
                let path = self.work.join(format!("{i:05}"));
                fs::create_dir(&path)?;
                path
            };
            let path = directory.join(if batch {
                "run.mtl4-json"
            } else {
                "pipelines.mtl4-json"
            });
            let part = directory.join(format!("{}.mtl4a", self.arch));
            let mut group = Group {
                pipe,
                plan: &mut self,
                directory,
                path,
                part,
                pieces: vec![],
                rows: items,
                positions,
                batch,
                prefix: &prefix,
                omitted: &mut omitted,
            };
            if let Err(e) = group.isolate() {
                bail!("{}", tail(&e.to_string()));
            }
            if !group.pieces.is_empty() {
                fs::remove_dir_all(group.directory.join("iso"))?;
            }
            pieces.push(group.part);
        }
        let staged = if batch {
            pieces.remove(0)
        } else {
            self.merge(pipe, &pieces)?
        };
        if batch {
            pipe.publish(&staged, &self.dst)?;
        }
        pipe.send(("done", staged, omitted))
    }
}

fn session(pipe: &mut Pipe<'_>) -> Result<()> {
    match pipe.read()? {
        Request::Sparse {
            config,
            desc,
            sparse,
        } => pipe.send(("done", sparse.fallback(&config, desc)?)),
        Request::Extra {
            mut config,
            extra,
            pd,
        } => {
            config.extra(extra)?;
            config.set(PIPELINES, pd)?;
            pipe.send(("done", config))
        }
        Request::Compile(plan) => plan.run(pipe),
    }
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Usage: feo-pack pso-warm");
    let mut input = io::stdin().lock();
    let mut output = io::stdout().lock();
    let mut pipe = Pipe::new(&mut input, &mut output);
    match session(&mut pipe) {
        Ok(()) => Ok(()),
        Err(error) => pipe.send(("failed", error.to_string())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn incomplete_preparation_never_starts_a_trial() -> Result<()> {
        let mut input = br#"{"compile":{"arch":"applegpu_trial","work":"scratch","dst":"result","sdk":"macosx","max_failed":8,"sparse":{"fields":[],"sparse_id":19},"kinds":["mesh"],"size":0,"entries":null,"config":{"pipeline_descriptors":{"mesh":[{}]}}}}
nul"#.as_slice();
        let mut output = vec![];
        let result = session(&mut Pipe::new(&mut input, &mut output));
        assert!(result.is_err());
        assert_eq!(String::from_utf8(output)?, "[\"prepare\"]\n");
        Ok(())
    }

    #[test]
    fn preserve_private_values_and_escape_only_new_labels() -> Result<()> {
        let mut desc: Object =
            serde_json::from_str(r#"{"v":"fnd:old","α":{"b":1e-09,"a":18446744073709551616}}"#)?;
        desc.set("v", "fnd:🚀.sp")?;
        assert_eq!(
            canonical(&desc)?,
            r#"{"v":"fnd:\ud83d\ude80.sp","\u03b1":{"b":1e-09,"a":18446744073709551616}}"#
        );
        Ok(())
    }
}
