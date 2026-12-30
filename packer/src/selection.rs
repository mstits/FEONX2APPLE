//! Resolve programs across one or more NUPs. Output references are positions
//! in the combined package inventory, never per-container indices.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    cell::OnceCell,
    collections::{BTreeMap, BTreeSet},
};

pub(super) type Ids = (Option<u64>, Option<u64>);

const BASE: u8 = 0;
const UPDATE: u8 = 1;
const ADDON: u8 = 2;
const INDEX_MASK: u64 = 0xfff;

pub(super) struct Package {
    pub kind: u8,
    pub version: u32,
    pub title_id: u64,
    pub standalone: bool,
    pub changes: bool,
    pub real: bool,
    pub romfs: bool,
    pub program: Option<u64>,
    pub ids: OnceCell<Ids>,
}

// This check precedes decoding the first NPDM. An empty metadata-only base
// counts here, but cannot supply a program or a layer of its own.
pub(super) fn check_base(path: &str, packages: &[Package]) -> Result<()> {
    let mut complete = packages
        .iter()
        .filter(|p| p.kind == UPDATE && !p.changes)
        .peekable();
    ensure!(
        packages.iter().any(|p| p.kind == BASE)
            || (complete.peek().is_some() && complete.all(|p| p.standalone)),
        "{path}: no base game: add the NUP with the base game, or use updates marked standalone_update with complete exefs/ and romfs/"
    );
    Ok(())
}

struct Program {
    pid: u64,
    bases: Vec<usize>,
    updates: Vec<(u32, usize)>,
}

impl Program {
    fn index(&self) -> u64 {
        self.pid & INDEX_MASK
    }

    fn owner(&self, ids: &mut impl FnMut(usize) -> Result<Ids>) -> Result<u64> {
        for i in self
            .bases
            .iter()
            .copied()
            .chain(self.updates.iter().map(|&(_, i)| i))
        {
            if let Some(owner) = ids(i)?.0 {
                return Ok(owner);
            }
        }
        Ok(self.pid & !INDEX_MASK)
    }

    // Preserve the producer's update order in the result. The layer chain
    // alone runs in version order. A code-only full update does not replace
    // the last RomFS, whereas a removal-only diff must still be applied.
    fn layers(
        &self,
        path: &str,
        packages: &[Package],
        multiple: bool,
        links: &mut Vec<(usize, bool, Option<usize>)>,
    ) -> Result<()> {
        let count = self.bases.len();
        ensure!(
            count <= 1,
            "{path}: {count} base packages of program {:016X}",
            self.pid
        );
        let mut sorted = BTreeMap::new();
        for &(version, i) in &self.updates {
            if sorted.insert(version, i).is_some() {
                let suffix = if multiple {
                    format!(" of program {:016X}", self.pid)
                } else {
                    String::new()
                };
                bail!("{path}: two updates of version {version}{suffix}");
            }
            ensure!(version != 0, "{path}: an update of version 0");
        }
        let mut under = self.bases.first().copied();
        for i in sorted.into_values() {
            let p = &packages[i];
            links.push((i, p.changes, under));
            if p.changes || p.romfs {
                under = Some(i);
            }
        }
        Ok(())
    }
}

fn groups(path: &str, packages: &[Package]) -> Result<Vec<Program>> {
    let mut programs = Vec::new();
    let mut positions = BTreeMap::new();
    let mut loose = Vec::new();
    // Bases precede updates even when the caller supplies a split update first.
    for kind in [BASE, UPDATE] {
        for (i, p) in packages.iter().enumerate() {
            if p.kind != kind || (kind == BASE && !p.real) {
                continue;
            }
            let Some(pid) = p.program else {
                if kind == BASE {
                    loose.push(i);
                }
                continue;
            };
            let pos = *positions.entry(pid).or_insert_with(|| {
                programs.push(Program {
                    pid,
                    bases: vec![],
                    updates: vec![],
                });
                programs.len() - 1
            });
            if kind == BASE {
                programs[pos].bases.push(i);
            } else {
                programs[pos].updates.push((p.version, i));
            }
        }
    }
    ensure!(
        !programs.is_empty(),
        "{path}: no exefs/main.npdm in the base or updates"
    );
    if !loose.is_empty() {
        ensure!(
            programs.len() == 1 && loose.len() == 1,
            "{path}: a base package without exefs/main.npdm among several programs: which one it belongs to is unknown"
        );
        programs[0].bases.insert(0, loose[0]);
    }
    Ok(programs)
}

fn belongs_to(title: u64, base: u64) -> bool {
    matches!(title.checked_sub(base), Some(1..=2000))
}

fn default_addon_base(application: u64, addons: &[(u64, usize)]) -> Result<u64> {
    // A Switch 2 edition may carry the original Switch title's upgrade.
    // Infer that family only if all add-ons are in the matching range.
    if application >> 56 == 4 && !addons.is_empty() {
        let original = ((application & !(0xff << 56)) | (1 << 56)) + 0x1000;
        if addons.iter().all(|&(id, _)| belongs_to(id, original)) {
            return Ok(original);
        }
    }
    application
        .checked_add(0x1000)
        .context("Add-on content base ID overflow")
}

pub(super) fn scan(
    path: &str,
    packages: &[Package],
    program: Option<u64>,
    mut read_ids: impl FnMut(usize) -> Result<Ids>,
) -> Result<Value> {
    // Owner and DLC searches have different precedence. Cache successful reads,
    // and never require metadata from a version neither search reaches.
    let mut ids = |i: usize| -> Result<Ids> {
        let slot = &packages[i].ids;
        if let Some(&ids) = slot.get() {
            return Ok(ids);
        }
        let ids = read_ids(i)?;
        Ok(*slot.get_or_init(|| ids))
    };
    check_base(path, packages)?;
    let programs = groups(path, packages)?;
    let owners: BTreeMap<_, _> = programs
        .iter()
        .map(|g| Ok((g.pid, g.owner(&mut ids)?)))
        .collect::<Result<_>>()?;
    let application = owners[&programs[0].pid];
    ensure!(
        owners.values().all(|&a| a == application),
        "{path}: packages of different applications: {}",
        owners
            .iter()
            .map(|(pid, a)| format!("program {pid:016X} of {a:016X}"))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let by_index: BTreeMap<_, _> = programs.iter().map(|g| (g.index(), g)).collect();
    ensure!(
        by_index.len() == programs.len(),
        "{path}: two programs of index {}",
        owners
            .keys()
            .map(|pid| format!("{pid:016X}"))
            .collect::<Vec<_>>()
            .join(", ")
    );

    let mut updates = vec![];
    for g in &programs {
        g.layers(path, packages, programs.len() > 1, &mut updates)?;
    }
    let multi_program =
        programs.len() > 1 && programs.iter().all(|g| g.pid & !INDEX_MASK == application);
    let selected = program.unwrap_or_else(|| {
        if multi_program {
            *by_index.first_key_value().unwrap().0
        } else {
            *by_index.last_key_value().unwrap().0
        }
    });
    let Some(primary) = by_index.get(&selected) else {
        let list = by_index
            .iter()
            .map(|(idx, g)| format!("{idx} ({:016X})", g.pid))
            .collect::<Vec<_>>()
            .join(", ");
        bail!("{path}: no program {selected}; it holds {list}");
    };

    // The selected program's newest update wins, then its base. Sibling
    // metadata is a fallback in inventory order (updates before each base).
    let mut newest = primary.updates.clone();
    newest.sort_unstable_by_key(|&(version, _)| std::cmp::Reverse(version));
    let candidates = newest
        .into_iter()
        .map(|(_, i)| i)
        .chain(primary.bases.iter().copied())
        .chain(
            programs
                .iter()
                .filter(|g| g.index() != selected)
                .flat_map(|g| {
                    g.updates
                        .iter()
                        .map(|&(_, i)| i)
                        .chain(g.bases.iter().copied())
                }),
        );
    let mut aoc = None;
    for i in candidates {
        aoc = ids(i)?.1;
        if aoc.is_some() {
            break;
        }
    }
    let dlc: Vec<_> = packages
        .iter()
        .enumerate()
        .filter(|(_, p)| p.kind == ADDON)
        .map(|(i, p)| (p.title_id, i))
        .collect();
    let aoc_base = match aoc {
        Some(a) => a,
        None => default_addon_base(application, &dlc)?,
    };
    let mut seen = BTreeSet::new();
    for &(title, i) in &dlc {
        ensure!(
            belongs_to(title, aoc_base),
            "{path}: {title:016X} is not a DLC of {application:016X} (its add-on content IDs start at {aoc_base:016X})"
        );
        ensure!(packages[i].romfs, "{path}: DLC {title:016X} has no romfs/");
        ensure!(
            seen.insert(title),
            "{path}: DLC {title:016X} more than once"
        );
    }
    let layout: Vec<_> = programs
        .iter()
        .map(|g| (g.index(), g.pid, g.bases.first(), &g.updates))
        .collect();
    Ok(json!({
        "application": application, "aoc_base": aoc_base, "multi_program": multi_program,
        "selected": selected, "programs": layout, "updates": updates, "dlc": dlc
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    const APP: u64 = 0x0100_0000_0001_0000;
    const NEXT: u64 = APP + (3 << 56);

    fn scan(path: &str, packages: &[Package], program: Option<u64>) -> Result<Value> {
        super::scan(path, packages, program, |_| Ok((None, None)))
    }

    #[test]
    fn skip_unused_metadata_and_cache_lookups() -> Result<()> {
        let mut reads = Vec::new();
        let packages = [base(APP), update(1), update(2), base(APP + 1)];
        super::scan("game", &packages, None, |i| {
            reads.push(i);
            match i {
                0 | 3 => Ok((Some(APP), Some(42))),
                2 => Ok((None, Some(42))),
                _ => anyhow::bail!("unneeded metadata was read"),
            }
        })?;
        assert_eq!(reads, [0, 3, 2]);
        let packages = [base(APP)];
        let mut count = 0;
        super::scan("game", &packages, None, |_| {
            count += 1;
            Ok((None, None))
        })?;
        assert_eq!(count, 1);
        Ok(())
    }

    fn base(id: u64) -> Package {
        Package {
            kind: BASE,
            version: 0,
            title_id: id,
            standalone: false,
            changes: false,
            real: true,
            romfs: true,
            program: Some(id),
            ids: OnceCell::new(),
        }
    }

    fn update(version: u32) -> Package {
        Package {
            kind: UPDATE,
            version,
            ..base(APP)
        }
    }

    fn addon(title_id: u64) -> Package {
        Package {
            kind: ADDON,
            program: None,
            ..base(title_id)
        }
    }

    fn rejects(packages: &[Package], reason: &str) {
        let error = scan("game", packages, None).unwrap_err().to_string();
        assert!(
            error.starts_with("game: ") && error.contains(reason),
            "{error}"
        );
    }

    #[test]
    fn version_order_is_independent_of_inventory_order() {
        let mut packages: Vec<_> = (1..=256)
            .rev()
            .map(|v| Package {
                changes: v % 5 < 2,
                romfs: v % 3 == 0,
                ..update(v)
            })
            .collect();
        packages.push(Package {
            program: None,
            ..base(APP)
        });
        let out = scan("game", &packages, None).unwrap();
        let mut under = 256;
        for v in 1..=256 {
            let i = 256 - v;
            assert_eq!(out["programs"][0][3][i], json!([v, i]));
            assert_eq!(out["updates"][v - 1], json!([i, v % 5 < 2, under]));
            if v % 5 < 2 || v % 3 == 0 {
                under = i;
            }
        }
    }

    #[test]
    fn standalone_and_metadata_only_bases() {
        let diff = || Package {
            changes: true,
            ..update(2)
        };
        rejects(&[diff()], "no base game");
        rejects(
            &[
                Package {
                    standalone: true,
                    ..update(3)
                },
                update(1),
            ],
            "no base game",
        );
        let out = scan(
            "game",
            &[
                diff(),
                Package {
                    standalone: true,
                    ..update(1)
                },
            ],
            None,
        )
        .unwrap();
        assert_eq!(out["updates"], json!([[1, false, null], [0, true, 1]]));
        let empty = Package {
            real: false,
            program: None,
            ..base(APP)
        };
        let out = scan("game", &[empty, diff()], None).unwrap();
        assert_eq!(out["programs"], json!([[0, APP, null, [[2, 1]]]]));
        assert_eq!(out["updates"], json!([[1, true, null]]));
    }

    #[test]
    fn family_defaults_and_explicit_selection() {
        let mut packages = [base(APP + 6), base(APP + 2)];
        let out = scan("game", &packages, None).unwrap();
        assert_eq!(out["selected"], 2);
        assert_eq!(out["multi_program"], true);
        assert_eq!(
            out["programs"],
            json!([[6, APP + 6, 0, []], [2, APP + 2, 1, []]])
        );
        packages[0] = Package {
            ids: (Some(APP), None).into(),
            ..base(NEXT + 6)
        };
        let out = scan("game", &packages, None).unwrap();
        assert_eq!(out["selected"], 6);
        assert_eq!(out["multi_program"], false);
        assert_eq!(scan("game", &packages, Some(2)).unwrap()["selected"], 2);
        assert_eq!(
            scan("game", &packages, Some(5)).unwrap_err().to_string(),
            "game: no program 5; it holds 2 (0100000000010002), 6 (0400000000010006)"
        );
    }

    #[test]
    fn dlc_precedence_and_limits() {
        let mut packages = [
            Package {
                ids: (None, Some(100)).into(),
                ..update(5)
            },
            Package {
                ids: (None, Some(200)).into(),
                ..update(4)
            },
            Package {
                ids: (None, Some(300)).into(),
                ..base(APP)
            },
            Package {
                ids: (None, Some(400)).into(),
                ..base(APP + 1)
            },
        ];
        for (i, expected) in [100, 200, 300, 400].into_iter().enumerate() {
            assert_eq!(scan("game", &packages, None).unwrap()["aoc_base"], expected);
            packages[i].ids.take();
        }
        let a = APP + 0x1000;
        let out = scan("game", &[base(NEXT), addon(a + 2000), addon(a + 1)], None).unwrap();
        assert_eq!(out["aoc_base"], a);
        assert_eq!(out["dlc"], json!([[a + 2000, 1], [a + 1, 2]]));
        for id in [0, a, a + 2001, u64::MAX] {
            rejects(&[base(APP), addon(id)], "is not a DLC");
        }
        rejects(
            &[base(NEXT), addon(a + 1), addon(NEXT + 0x1002)],
            "is not a DLC",
        );
        rejects(&[base(APP), addon(a + 1), addon(a + 1)], "more than once");
        rejects(
            &[
                base(APP),
                Package {
                    romfs: false,
                    ..addon(a + 1)
                },
            ],
            "has no romfs/",
        );
        assert!(scan("game", &[base(u64::MAX)], None).is_err());
    }

    #[test]
    fn reject_ambiguous_or_inconsistent_programs() {
        rejects(&[base(APP), base(NEXT)], "different applications");
        rejects(
            &[
                base(APP),
                Package {
                    ids: (Some(APP), None).into(),
                    ..base(NEXT)
                },
            ],
            "two programs of index",
        );
        rejects(&[base(APP), base(APP)], "2 base packages");
        rejects(
            &[base(APP), update(1), update(1)],
            "two updates of version 1",
        );
        rejects(&[base(APP), update(0)], "an update of version 0");
        rejects(
            &[
                Package {
                    program: None,
                    ..base(APP)
                },
                base(APP),
                base(APP + 1),
            ],
            "which one it belongs to is unknown",
        );
    }
}
