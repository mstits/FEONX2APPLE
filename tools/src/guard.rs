//! Conservative pre-tool check for protected pushes. This parses shell
//! arguments without running them. Git's pre-push hook remains authoritative.
use crate::*;
use serde_json::Value;
use std::path::PathBuf;
const BRANCH: &str = "Use a feature branch and a pull request for changes to main or master.";
const VERIFY: &str = "The pre-commit and pre-push checks must remain enabled.";

fn segments(input: &str) -> Vec<Vec<String>> {
    let mut out = vec![];
    let mut args = vec![];
    let mut word = String::new();
    let mut quoted = None;
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        match (quoted, c) {
            (Some(q), c) if q == c => quoted = None,
            (None, '\'' | '"') => quoted = Some(c),
            (Some('\''), _) => word.push(c),
            (_, '\\') => {
                if let Some(next) = chars.next()
                    && next != '\n'
                {
                    word.push(next)
                }
            }
            (Some(_), _) => word.push(c),
            (None, '#') if word.is_empty() => {
                while chars.peek().is_some_and(|x| *x != '\n') {
                    chars.next();
                }
            }
            (None, ' ' | '\t' | '\r' | '&' | '|' | '(' | ')' | '\n' | ';') => {
                if !word.is_empty() {
                    args.push(std::mem::take(&mut word));
                }
                if !" \t\r".contains(c) && !args.is_empty() {
                    out.push(std::mem::take(&mut args));
                }
            }
            _ => word.push(c),
        }
    }
    if !word.is_empty() {
        args.push(word)
    }
    if !args.is_empty() {
        out.push(args);
    }
    out
}
fn protected(s: &str) -> bool {
    matches!(
        s.strip_prefix("refs/heads/").unwrap_or(s),
        "main" | "master"
    )
}
fn inspect(args: &[String], cwd: &Path, depth: u32) -> Option<&'static str> {
    let mut parts = args.iter().map(String::as_str).peekable();
    let bin = loop {
        let part = parts.next()?;
        let basename = part.rsplit('/').next()?;
        if !matches!(
            basename,
            "sudo" | "env" | "command" | "time" | "nohup" | "exec"
        ) && !part.split_once('=').is_some_and(|(k, _)| {
            !k.is_empty() && k.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
        }) {
            break basename;
        }
    };
    if matches!(bin, "bash" | "sh" | "zsh") {
        while let Some(opt) = parts.next() {
            if opt.starts_with('-') && opt.contains('c') {
                return verdict(parts.next()?, cwd, depth + 1);
            }
        }
    }
    if bin != "git" {
        return None;
    }
    let mut path = cwd.to_owned();
    let command = loop {
        let part = parts.next()?;
        if !part.starts_with('-') {
            break part;
        }
        match part {
            "-C" => path.push(parts.next()?),
            "-c" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env" => {
                parts.next()?;
            }
            _ => {}
        }
    };
    if !matches!(command, "push" | "commit") {
        return None;
    }
    let current = || query(&path, &["branch", "--show-current"]).is_ok_and(|s| protected(&s));
    let mut positional = Vec::new();
    let mut has_repo = false;
    while let Some(arg) = parts.next() {
        if arg == "--no-verify"
            || (command == "commit"
                && arg.starts_with('-')
                && !arg.starts_with("--")
                && arg[1..].bytes().all(|b| b.is_ascii_alphabetic())
                && arg.contains('n'))
        {
            return Some(VERIFY);
        }
        if command == "commit" {
            continue;
        }
        match arg {
            "--all" | "--mirror" | "--branches" => return Some(BRANCH),
            "-o" | "--push-option" | "--receive-pack" | "--exec" | "--repo" => {
                has_repo |= arg == "--repo";
                parts.next()?;
            }
            s if s.starts_with("--repo=") => has_repo = true,
            s if !s.starts_with('-') => positional.push(s),
            _ => {}
        }
    }
    if command != "push" {
        return None;
    }
    let refs = positional.get(usize::from(!has_repo)..).unwrap_or_default();
    if refs.is_empty() && current() {
        return Some(BRANCH);
    }
    for spec in refs {
        let dest = spec.trim_start_matches('+').rsplit(':').next()?;
        if protected(dest) || (dest == "HEAD" && current()) {
            return Some(BRANCH);
        }
    }
    None
}
fn verdict(input: &str, cwd: &Path, depth: u32) -> Option<&'static str> {
    if depth > 12 {
        return Some("Nested shell command exceeds the guard's parser limit.");
    }
    segments(input)
        .iter()
        .find_map(|args| inspect(args, cwd, depth))
}
pub fn check(input: &str) -> Option<&'static str> {
    let call: Value = serde_json::from_str(input).ok()?;
    let cwd = call["cwd"]
        .as_str()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())?;
    verdict(call["tool_input"]["command"].as_str()?, &cwd, 0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn guard_cases() {
        for i in 0..200 {
            for refname in ["main", "master", "refs/heads/main", "refs/heads/master"] {
                for wrapper in [
                    "",
                    "git fetch && ",
                    "env GIT_TRACE=1 ",
                    "time /usr/bin/",
                    "sudo ",
                    "cd .; ",
                ] {
                    let line = format!(
                        "{wrapper}git -c user.name=t push --force-with-lease -o ci=yes origin +topic-{i}:{refname}"
                    );
                    assert_eq!(verdict(&line, Path::new("."), 0), Some(BRANCH), "{line}");
                }
            }
            for text in [
                "git push origin main \"",
                "bash -lc 'git push origin main'",
                "git push --all",
                "git push --mirror",
                "git push origin --delete master",
                "git push --repo origin main",
                "git push origin +main",
            ] {
                assert_eq!(verdict(text, Path::new("."), 0), Some(BRANCH), "{text}");
            }
            for text in [
                "git commit -nm x",
                "git push --no-verify origin dev",
                "git commit --no-verify",
            ] {
                assert_eq!(verdict(text, Path::new("."), 0), Some(VERIFY));
            }
            for text in [
                "echo 'git push origin main'",
                "git commit -m 'git push origin master'",
                "git push -n origin topic",
                "git push origin main-fix",
                "git commit --amend",
                "git push origin main:topic",
            ] {
                assert_eq!(verdict(text, Path::new("."), 0), None, "{text}");
            }
            let input = serde_json::json!({"tool_input":{"command":format!("git push origin change-{i}:main")}});
            assert_eq!(check(&input.to_string()), Some(BRANCH));
        }
        assert_eq!(check("garbage"), None);
    }
}
