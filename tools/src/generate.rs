//! Rebuild the tracked indexes that change when applying this Mac fork's
//! queue. A whole-tree check catches any drift from the reviewed pin.
use crate::queue::{Patch, slug};
use crate::*;
use regex::Regex;
use std::collections::{BTreeMap, BTreeSet};
fn symptoms(tree: &Path) -> Result<()> {
    let folder = tree.join("docs/reference");
    let file = tree.join("docs/agents/symptoms.md");
    if !file.exists() {
        return Ok(());
    }
    let old = regular(&file)?;
    let mut out = old
        .split_once("\n## ")
        .context("Invalid symptom index")?
        .0
        .to_string();
    let link = Regex::new(r"(?m)^\| \[[^\]]+\]\(([a-z-]+\.md)\)")?;
    let tags = Regex::new(r"<[^>]+>")?;
    let punctuation = Regex::new(r"[^\pL\pN _-]")?;
    let href = Regex::new(r"\[([^\]]+)\]\([^)]*\)")?;
    let heading = Regex::new(r"^(#{1,6}) (.*?)\s*#*$")?;
    for m in link.captures_iter(&regular(&folder.join("README.md"))?) {
        let name = &m[1];
        let page = regular(&folder.join(name))?;
        let mut seen = BTreeMap::<String, usize>::new();
        let mut title = None;
        let mut fence = false;
        let mut rows = Vec::new();
        for line in page.lines() {
            if line.starts_with("```") {
                fence = !fence;
                continue;
            }
            if fence {
                continue;
            }
            if let Some(h) = heading.captures(line) {
                let visible = tags.replace_all(&h[2], "");
                let slug = punctuation
                    .replace_all(&visible.trim().to_lowercase(), "")
                    .replace(' ', "-");
                let n = seen.entry(slug.clone()).or_default();
                let anchor = if *n == 0 { slug } else { format!("{slug}-{n}") };
                *n += 1;
                title = (h[1].len() == 3).then(|| (h[2].to_owned(), anchor));
            } else if let (Some(text), Some((h, a))) =
                (line.strip_prefix("- **Symptom:** "), &title)
            {
                let summary = href.replace_all(text.trim(), "$1");
                rows.push(format!("- {summary} → [{h}](../reference/{name}#{a})"));
            }
        }
        if !rows.is_empty() {
            let h = page
                .lines()
                .next()
                .and_then(|l| l.strip_prefix("# "))
                .context("Missing reference title")?;
            write!(out, "\n## {h}\n\n{}\n", rows.join("\n"))?;
        }
    }
    atomic(&file, out.as_bytes())
}
fn settings(root: &Path, tree: &Path) -> Result<()> {
    let fork = root.join("patches/fork_settings.md");
    let dest = tree.join("docs/settings.md");
    if !fork.exists() || !dest.exists() {
        return Ok(());
    }
    let start = "<!-- NX2APPLE_FORK_SETTINGS_BEGIN -->";
    let end = "<!-- NX2APPLE_FORK_SETTINGS_END -->";
    let re = Regex::new(&format!(r"(?s)\n*{start}.*?{end}\n*"))?;
    let text = regular(&dest)?;
    let clean = re.replace_all(&text, "\n");
    let mut base = clean.trim_end_matches('\n').to_owned();
    let extra = regular(&fork)?;
    if !extra.trim_matches('\n').is_empty() {
        write!(base, "\n\n{start}\n{}\n{end}", extra.trim_matches('\n'))?
    }
    base.push('\n');
    atomic(&dest, base.as_bytes())
}
fn referenced(tree: &Path) -> Result<BTreeSet<String>> {
    let name = "DM_[A-Z0-9_]*[A-Z0-9]";
    let direct = Regex::new(&format!(
        r#"(?:getenv\(|environ(?:\.get\(|\[))\s*["']({name})["']"#
    ))?;
    let define = Regex::new(&format!(r"#\s*define\s+({name})"))?;
    let enums = Regex::new(r"\benum\s*\w*\s*\{([^}]*)\}")?;
    let member = Regex::new(&format!(r"\b({name})\s*="))?;
    let quoted = Regex::new(&format!(r#"["']({name})=?["']"#))?;
    let family = Regex::new(&format!(r#"["']({name}_)%[duix]"#))?;
    let shell = Regex::new(&format!(r#"\$\{{?({name})\b|["']({name})["']"#))?;
    let mut macros = BTreeSet::new();
    let mut reads = BTreeSet::new();
    let mut uses = BTreeSet::new();
    for file in output(git(tree).args([
        "ls-files",
        "-z",
        "--",
        "dm",
        "gui",
        "scripts",
        "docs",
        "README.md",
    ]))?
    .split_terminator('\0')
    {
        if file.split('/').any(|p| p == "third_party")
            || file == "dm/ios/Sources/player_env.h"
            || file.ends_with(".md")
        {
            continue;
        }
        if !file.starts_with("scripts/")
            && !matches!(
                file.rsplit('.').next(),
                Some("c" | "m" | "h" | "inc" | "swift" | "py" | "sh" | "S")
            )
        {
            continue;
        }
        let path = tree.join(file);
        if !path.symlink_metadata()?.is_file() {
            continue;
        }
        let bytes = fs::read(&path)?;
        let text = String::from_utf8_lossy(&bytes);
        if !text.contains("DM_") {
            continue;
        }
        macros.extend(define.captures_iter(&text).map(|m| m[1].to_owned()));
        for e in enums.captures_iter(&text) {
            macros.extend(member.captures_iter(&e[1]).map(|m| m[1].to_owned()));
        }
        uses.extend(direct.captures_iter(&text).map(|m| m[1].to_owned()));
        if file.to_ascii_lowercase().contains("/tests/") {
            continue;
        }
        if file.ends_with(".sh") {
            reads.extend(
                shell
                    .captures_iter(&text)
                    .map(|m| m.get(1).or_else(|| m.get(2)).unwrap().as_str().to_owned()),
            );
        } else {
            reads.extend(quoted.captures_iter(&text).map(|m| m[1].to_owned()));
        }
        reads.extend(family.captures_iter(&text).map(|m| format!("{}<n>", &m[1])));
    }
    reads.retain(|key| !macros.contains(key));
    reads.extend(uses);
    Ok(reads)
}
fn catalog(root: &Path, tree: &Path) -> Result<()> {
    let table = tree.join("docs/env_switches.tsv");
    if !table.exists() {
        return Ok(());
    }
    let mut rows = BTreeMap::new();
    for src in [&table, &root.join("patches/fork_env_switches.tsv")] {
        if !src.exists() {
            continue;
        }
        for row in regular(src)?.lines().filter(|r| r.starts_with("DM_")) {
            let (name, _) = row.split_once('\t').context("Malformed switch row")?;
            rows.insert(name.to_owned(), row.to_owned());
        }
    }
    let mut text = "name\tclass\tmeaning\n".to_string();
    let mut allowed = Vec::new();
    // Read the pinned declarative exclusions as data, without invoking Python.
    let spec = regular(&tree.join("dm/tools/env_switches.py"))?;
    let block = spec
        .split_once("PLAYER_ENV_BLOCK = frozenset({")
        .and_then(|(_, s)| s.split_once("})"))
        .context("Missing environment exclusions")?
        .0;
    let blocked: BTreeSet<_> = block.split('\'').skip(1).step_by(2).collect();
    for name in referenced(tree)? {
        let row = rows
            .get(&name)
            .with_context(|| format!("Undocumented environment setting {name}"))?;
        let fields: Vec<_> = row.split('\t').collect();
        ensure!(
            fields.len() == 3
                && !fields[2].is_empty()
                && matches!(
                    fields[1],
                    "player" | "path" | "switch" | "diagnostic" | "test"
                ),
            "Malformed setting {name}"
        );
        writeln!(text, "{row}")?;
        if !name.ends_with("_<n>")
            && (fields[1] == "player"
                || (matches!(fields[1], "path" | "switch")
                    && !blocked.contains(name.as_str())
                    && !name.starts_with("DM_NVN_")
                    && !name.starts_with("DM_RESOURCE_")))
        {
            allowed.push(format!("\"{name}\""));
        }
    }
    atomic(&table, text.as_bytes())?;
    let header = tree.join("dm/ios/Sources/player_env.h");
    let mut text = regular(&header)?;
    let token = "allowed[] = {\n";
    let a = text.find(token).context("Missing allowed-name array")? + token.len();
    let b = a + text[a..]
        .find("    };")
        .context("Unterminated allowed list")?;
    let mut list = String::new();
    for group in allowed.chunks(4) {
        writeln!(list, "        {},", group.join(", "))?;
    }
    text.replace_range(a..b, &list);
    atomic(&header, text.as_bytes())
}
pub fn refresh(root: &Path, tree: &Path, queue: &[Patch]) -> Result<()> {
    symptoms(tree)?;
    settings(root, tree)?;
    catalog(root, tree)?;
    let names = queue
        .iter()
        .map(|p| format!("{}\n", slug(&p.name)))
        .collect::<String>();
    fs::create_dir_all(tree.join("dm"))?;
    atomic(&tree.join("dm/fork_patches.txt"), names.as_bytes())?;
    Ok(())
}
