use anyhow::{Result, bail};
use feo_tools::{guard, hooks, pin, queue, sync};
use std::{
    env,
    io::{self, Read},
};
fn input() -> Result<String> {
    let mut s = String::new();
    io::stdin().read_to_string(&mut s)?;
    Ok(s)
}
fn main() -> Result<()> {
    let mut args: Vec<_> = env::args().skip(1).collect();
    if args.first().is_some_and(|x| x == "guard") {
        if let Some(reason) = guard::check(&input()?) {
            eprintln!("{reason}");
            std::process::exit(2)
        }
        return Ok(());
    }
    if args.first().is_some_and(|s| s == "--repo") {
        if args.len() < 3 {
            bail!("Expected --repo PATH COMMAND")
        }
        env::set_current_dir(&args[1])?;
        args.drain(0..2);
    }
    let root = env::current_dir()?;
    let quiet = args.first().is_some_and(|s| s == "-q" || s == "--quiet");
    if quiet {
        args.remove(0);
    }
    match args.first().map(String::as_str) {
        Some("sync") => sync::sync(&root, args.iter().any(|a| a == "--force")),
        Some("bump" | "refresh" | "export") => feo_tools::maintain::run(&root, &args),
        Some("candidates") => feo_tools::candidates::run(&root, &args[1..]),
        Some("tree" | "tree-manifest") => feo_tools::tree::run(&root, &args),
        Some("check") => sync::check(&root),
        Some("stale") => sync::current(&root),
        Some("hook") => {
            match sync::sync(&root, false) {
                Ok(()) => println!("Engine ready. See engine/AGENTS.md."),
                Err(e) => println!("Engine setup failed. {e}"),
            }
            Ok(())
        }
        Some("status") => {
            for p in queue::load(&root)? {
                println!("{}  {}  {}", p.name, p.status, p.reason)
            }
            sync::current(&root)
        }
        Some("relink") => queue::pages(&root, &pin(&root)?, true),
        Some("pre-commit") => hooks::pre_commit(&root),
        Some("pre-push") => hooks::pre_push(&root, &input()?),
        _ => bail!(
            "Expected sync, stale, status, check, export, refresh, bump, candidates, relink, tree, tree-manifest, hook, guard, pre-commit or pre-push"
        ),
    }
}
