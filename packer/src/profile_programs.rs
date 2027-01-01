//! Resolve a program family directly by ID. Each lookup reads at most two
//! profiles, including when an edition starts in its sibling's program.
use crate::regular::regular;
use anyhow::{Result, bail, ensure};
use regex::Regex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, Read},
    path::PathBuf,
    sync::LazyLock,
};

// Match game.py splitlines, including CR-only profile tables. Empty
// elements of a CRLF pair never contribute a title or build record.
pub(crate) fn lines(text: &str) -> impl Iterator<Item = &str> {
    text.split([
        '\r', '\n', '\x0b', '\x0c', '\x1c', '\x1d', '\x1e', '\u{85}', '\u{2028}', '\u{2029}',
    ])
}

type Rows = BTreeMap<String, String>;

#[derive(Default, Deserialize)]
#[serde(default)]
pub(crate) struct Request {
    app: u64,
    key: String,
    roots: Vec<PathBuf>,
    // Embedded callers can provide live profiles instead of directories.
    rows: BTreeMap<u64, Rows>,
    siblings: Vec<(u64, u64)>,
    follow: bool,
    packed_with: Option<u64>,
    base: Option<u64>,
}

fn trim(s: &str) -> &str {
    s.trim_matches(|c: char| c.is_whitespace() || ('\x1c'..='\x1f').contains(&c))
}

impl Request {
    fn profile(&self, app: u64) -> Result<Rows> {
        if let Some(supplied) = self.rows.get(&app) {
            return Ok(supplied.clone());
        }
        let id = format!("{app:016X}");
        let mut rows = Rows::new();
        for root in &self.roots {
            let path = root.join(&id).join("game.tsv");
            if !path.try_exists()? {
                continue;
            }
            let mut input = String::new();
            regular(&path.canonicalize()?)?.read_to_string(&mut input)?;
            for row in lines(&input) {
                if trim(row).is_empty() || trim(row).starts_with('#') {
                    continue;
                }
                let mut fields = row.split('\t');
                let key = trim(fields.next().unwrap_or_default());
                if matches!(key, "programs" | "program_of") || key == self.key {
                    rows.entry(key.to_owned())
                        .or_insert_with(|| fields.map(trim).collect::<Vec<_>>().join("\t"));
                }
            }
            // A shadowing profile wins even when it has no program rows.
            break;
        }
        Ok(rows)
    }

    pub(crate) fn query(&self, mode: &str) -> Result<Value> {
        let rows = self.profile(self.app)?;
        match mode {
            "key" => return Ok(json!(rows.get(&self.key).map_or("", String::as_str))),
            "parent" => return Ok(json!(program_of(&rows))),
            "members" => return Ok(json!(programs(&rows))),
            "nup" | "dump" => (),
            _ => bail!("Unknown program lookup {mode}"),
        }
        // NUPs preserve the scanner's order. Folder callers provide the
        // sorted program inventory. Never redirect an explicit selection.
        let selected = if self.follow {
            sibling(&rows, &self.siblings)
        } else {
            None
        };
        let index = selected.map(|(i, _)| i);
        let rows = match selected {
            Some((_, id)) if id != self.app => self.profile(id)?,
            _ => rows,
        };
        if mode == "nup" {
            let mut own = programs(&rows);
            own.extend(self.packed_with);
            Ok(json!([index, own]))
        } else {
            let under = self.base.is_some()
                && (self.packed_with == self.base || program_of(&rows) == self.base);
            Ok(json!([index, under]))
        }
    }
}

fn program_of(rows: &Rows) -> Option<u64> {
    let raw = rows.get("program_of")?;
    if raw.len() != 16 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u64::from_str_radix(raw, 16).ok()
}

pub(crate) fn sibling(rows: &Rows, siblings: &[(u64, u64)]) -> Option<(u64, u64)> {
    let wanted = program_of(rows)?;
    siblings.iter().copied().find(|&(_, id)| id == wanted)
}

fn programs(rows: &Rows) -> BTreeSet<u64> {
    static MEMBER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\d+=([0-9a-fA-F]{16})").unwrap());
    let Some(raw) = rows.get("programs").filter(|s| !s.is_empty()) else {
        return BTreeSet::new();
    };
    MEMBER
        .captures_iter(raw)
        .filter_map(|c| u64::from_str_radix(&c[1], 16).ok())
        .collect()
}

pub fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(args.len() == 1, "Expected one profile lookup mode");
    let request: Request = serde_json::from_reader(io::stdin().lock())?;
    serde_json::to_writer(
        io::stdout().lock(),
        &request.query(&args[0].to_string_lossy())?,
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn profile_precedence_and_selection() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let roots = [temp.path().join("first"), temp.path().join("second")];
        for root in &roots {
            fs::create_dir_all(root.join("000000000000000A"))?;
        }
        let first = roots[0].join("000000000000000A/game.tsv");
        fs::write(&first, "# no sibling\rname\tCustom\r")?;
        fs::write(
            roots[1].join("000000000000000A/game.tsv"),
            " program_of \t000000000000000b\rprogram_of\t000000000000000C\r",
        )?;
        let mut req = Request {
            app: 10,
            roots: roots.to_vec(),
            rows: BTreeMap::from([(
                11,
                Rows::from([(
                    "programs".into(),
                    "1=000000000000000A ๒=ffffffffffffffff".into(),
                )]),
            )]),
            siblings: vec![(3, 11), (4, 12)],
            follow: true,
            packed_with: Some(42),
            ..Default::default()
        };
        assert_eq!(req.query("nup")?, json!([null, [42]]));
        fs::remove_file(first)?;
        assert_eq!(req.query("nup")?, json!([3, [10, 42, u64::MAX]]));
        req.follow = false;
        req.base = Some(11);
        assert_eq!(req.query("dump")?, json!([null, true]));
        Ok(())
    }
}
