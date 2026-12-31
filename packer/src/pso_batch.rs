// SPDX-License-Identifier: MIT
//! Metal compilation failure isolation. Each group that needs retries uses
//! one session. Pipeline descriptions, files and compiler calls stay with
//! the owner of the temporary workspace. Only indices and outcomes cross.
use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    collections::HashSet,
    io::{self, BufRead, Read, Write},
    path::PathBuf,
};

#[derive(Deserialize)]
pub(super) struct Batch {
    pub(super) functions: Vec<Vec<usize>>,
    pub(super) known: HashSet<usize>,
    pub(super) clean: HashSet<usize>,
    pub(super) first: Option<String>,
    pub(super) limits: [i64; 2],
    pub(super) recover: bool,
    pub(super) save: bool,
    pub(super) merge: bool,
}

// Both the external prewarm callbacks and the in-process pipeline compiler
// use exactly the same ordering, failure limits and recovery decisions.
pub(super) trait Driver {
    fn trial(&mut self, indices: &[usize]) -> Result<Option<String>>;
    fn recover(&mut self, index: usize, why: &str) -> Result<bool>;
    fn clean(&mut self, changes: &[usize]) -> Result<()>;
    fn bad(&mut self, index: usize, why: &str, changes: &[usize]) -> Result<()>;
    fn start(&mut self, count: usize) -> Result<()>;
    fn save(&mut self) -> Result<()>;
    fn merge(&mut self) -> Result<()>;
}

struct Pipe<'a> {
    input: &'a mut dyn BufRead,
    output: &'a mut dyn Write,
}

struct Session<'a> {
    batch: Batch,
    driver: &'a mut dyn Driver,
    omitted: HashSet<usize>,
    bisected: i64,
    first_bad: Option<String>,
    compiled: bool,
}

// A reply is one JSON line. Bound broken or incomplete streams without
// limiting the number of independent trials within a session.
fn read<T: DeserializeOwned>(input: &mut dyn BufRead) -> Result<T> {
    let mut line = Vec::new();
    input.take(64 << 20).read_until(b'\n', &mut line)?;
    ensure!(
        line.last() == Some(&b'\n'),
        "Missing or excessive Metal batch reply"
    );
    Ok(serde_json::from_slice(&line)?)
}

impl Pipe<'_> {
    fn send(&mut self, event: impl Serialize) -> Result<()> {
        serde_json::to_writer(&mut self.output, &event)?;
        self.output.write_all(b"\n")?;
        self.output.flush()?;
        Ok(())
    }
}

impl Driver for Pipe<'_> {
    fn trial(&mut self, indices: &[usize]) -> Result<Option<String>> {
        self.send(("run", indices))?;
        read(self.input)
    }

    fn recover(&mut self, i: usize, why: &str) -> Result<bool> {
        self.send(("recover", i, why))?;
        read(self.input)
    }
    fn clean(&mut self, changes: &[usize]) -> Result<()> {
        self.send(("clean", changes))
    }
    fn bad(&mut self, i: usize, why: &str, changes: &[usize]) -> Result<()> {
        self.send(("bad", i, why, changes))
    }
    fn start(&mut self, n: usize) -> Result<()> {
        self.send(("start", n))
    }
    fn save(&mut self) -> Result<()> {
        self.send(("save",))
    }
    fn merge(&mut self) -> Result<()> {
        self.send(("merge",))
    }
}

impl Session<'_> {
    fn suspect(&self, i: usize) -> bool {
        self.batch.functions[i]
            .iter()
            .any(|f| self.batch.known.contains(f))
    }

    fn mark_clean(&mut self, indices: &[usize]) -> Result<()> {
        let mut changes = Vec::new();
        for &i in indices {
            for &f in &self.batch.functions[i] {
                let cleared = self.batch.known.remove(&f);
                if self.batch.clean.insert(f) || cleared {
                    changes.push(f);
                }
            }
        }
        if !changes.is_empty() {
            self.driver.clean(&changes)?;
        }
        Ok(())
    }

    fn save(&mut self) -> Result<()> {
        self.compiled = true;
        if self.batch.save {
            self.driver.save()?;
        }
        Ok(())
    }

    fn keep(&mut self, indices: &[usize]) -> Result<()> {
        self.save()?;
        self.mark_clean(indices)
    }

    fn recover(&mut self, i: usize, why: &str) -> Result<bool> {
        if self.batch.recover && self.driver.recover(i, why)? {
            // A sparse fallback succeeded. It says nothing about the
            // original specialization, so don't mark its functions clean.
            self.save()?;
            return Ok(true);
        }
        Ok(false)
    }

    fn single(&mut self, i: usize, why: &str, known: bool, lead: &str) -> Result<()> {
        if self.recover(i, why)? {
            return Ok(());
        }
        self.omitted.insert(i);
        if self.first_bad.is_none() {
            self.first_bad = Some(why.to_owned());
        }
        let mut changes = Vec::new();
        for &f in &self.batch.functions[i] {
            if !self.batch.clean.contains(&f) && self.batch.known.insert(f) {
                changes.push(f);
            }
        }
        self.driver.bad(i, why, &changes)?;
        // A repeated shader failure doesn't consume the bisection budget.
        // Both kinds of failure still count against the whole-group cap.
        let [new, total] = self.batch.limits;
        if !known {
            self.bisected += 1;
        }
        let limit = if !known && self.bisected > new {
            new
        } else if self.omitted.len() as i64 > total {
            total
        } else {
            return Ok(());
        };
        let detail = if lead.is_empty() { why } else { lead };
        bail!("{detail}\n[RED] pso_offline: more than {limit} pipelines of one group fail")
    }

    fn pretest(&mut self, indices: &[usize], lead: &str) -> Result<Vec<usize>> {
        let mut kept = Vec::with_capacity(indices.len());
        for &i in indices {
            if self.suspect(i) {
                if let Some(why) = self.driver.trial(&[i])? {
                    self.single(i, &why, true, lead)?;
                    continue;
                }
                self.mark_clean(&[i])?;
            }
            kept.push(i);
        }
        Ok(kept)
    }

    // The caller observed a failure in this range. A clean left half
    // localizes the failure to the right, but a singleton still has to
    // fail alone before we can omit it. Recursion depth is logarithmic.
    fn search(&mut self, indices: &[usize], tested: Option<&str>, first: &str) -> Result<()> {
        if let [i] = indices {
            return match tested {
                Some(why) => self.single(*i, why, false, first),
                None => {
                    let why = self.driver.trial(indices)?.with_context(|| format!(
                        "{first}\n[RED] pso_offline: the failure does not repeat on one pipeline alone"
                    ))?;
                    self.single(*i, &why, false, first)
                }
            };
        }
        let (left, right) = indices.split_at(indices.len() / 2);
        let Some(why) = self.driver.trial(left)? else {
            self.keep(left)?;
            return self.search(right, None, first);
        };
        self.search(left, Some(&why), first)?;
        if let [i] = right {
            let known = self.suspect(*i);
            return match self.driver.trial(right)? {
                Some(why) => self.single(*i, &why, known, first),
                None => self.keep(right),
            };
        }
        let rest = self.pretest(right, first)?;
        if rest.is_empty() {
            return Ok(());
        }
        match self.driver.trial(&rest)? {
            Some(why) => self.search(&rest, Some(&why), first),
            None => self.keep(&rest),
        }
    }

    fn finish(&mut self) -> Result<()> {
        if self.batch.merge {
            self.driver.merge()
        } else {
            let keep: Vec<_> = (0..self.batch.functions.len())
                .filter(|i| !self.omitted.contains(i))
                .collect();
            if let Some(why) = self.driver.trial(&keep)? {
                bail!(why);
            }
            Ok(())
        }
    }

    fn isolate(&mut self) -> Result<()> {
        let all: Vec<_> = (0..self.batch.functions.len()).collect();
        let remaining = self.pretest(&all, "")?;
        if remaining.is_empty() {
            if self.compiled {
                return self.finish();
            }
            bail!(
                self.first_bad
                    .as_deref()
                    .unwrap_or("[RED] pso_offline: metal-tt failed: no pipeline to compile")
                    .to_owned()
            );
        }
        // When no functions were suspect, the caller already tried this
        // group before launching us. Do not repeat that attempt.
        let error = match self.batch.first.take() {
            Some(why) => Some(why),
            None => self.driver.trial(&remaining)?,
        };
        let Some(first) = error else {
            self.mark_clean(&remaining)?;
            if self.compiled {
                if self.batch.save {
                    self.save()?;
                    if self.batch.merge {
                        self.driver.merge()?;
                    }
                } else if !self.batch.merge {
                    self.finish()?;
                }
            }
            return Ok(());
        };
        if let [i] = remaining.as_slice() {
            if !self.recover(*i, &first)? {
                bail!(first);
            }
            if self.batch.merge {
                self.driver.merge()?;
            }
            return Ok(());
        }
        self.driver.start(remaining.len())?;
        self.search(&remaining, Some(&first), &first)?;
        if !self.compiled {
            bail!(first);
        }
        self.finish()
    }
}

pub(super) fn isolate(batch: Batch, driver: &mut dyn Driver) -> Result<()> {
    Session {
        batch,
        driver,
        omitted: HashSet::new(),
        first_bad: None,
        bisected: 0,
        compiled: false,
    }
    .isolate()
}

fn session(input: &mut dyn BufRead, output: &mut dyn Write) -> Result<()> {
    let batch: Batch = read(input)?;
    let mut worker = Pipe { input, output };
    match isolate(batch, &mut worker) {
        Ok(()) => worker.send(("done",)),
        Err(e) => worker.send(("failed", e.to_string())),
    }
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.is_empty(), "Usage: feo-pack pso-batch");
    session(&mut io::stdin().lock(), &mut io::stdout().lock())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_incomplete_response_never_publishes_an_archive() -> Result<()> {
        let mut pipe = br#"{"functions":[[0],[1]],"known":[],"clean":[],"first":"failure","limits":[8,8],"recover":true,"save":true,"merge":true}
null
"unfinished
"#.as_slice();
        let mut output = Vec::new();
        session(&mut pipe, &mut output)?;
        let lines = String::from_utf8(output)?;
        assert!(lines.contains("[\"save\"]"));
        assert!(lines.lines().last().unwrap().starts_with("[\"failed\","));
        assert!(!lines.contains("[\"merge\"]"));
        Ok(())
    }

    #[test]
    fn truncated_initial_request_is_rejected() {
        let mut input = b"{}".as_slice();
        let mut output = Vec::new();
        assert!(session(&mut input, &mut output).is_err());
        assert!(output.is_empty());
    }
}
