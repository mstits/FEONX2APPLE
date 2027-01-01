//! Verify Darwin and dm.h assumptions against Clang's view of the
//! unmodified pinned translation unit, before running either executable.
use std::{
    env, fs,
    process::{Command, Stdio},
};

fn verify_abi() {
    let layout = fs::read_to_string("layout").unwrap();
    let macros = fs::read_to_string("macros").unwrap();
    for (name, value) in [
        ("CTL_KERN", "1"),
        ("KERN_PROC", "14"),
        ("KERN_PROC_PID", "1"),
        ("RLIMIT_NOFILE", "8"),
        ("ARM32_STACK_START", "0x10000000u"),
        ("p_starttime", "p_un.__p_starttime"),
    ] {
        let entry = format!("#define {name} {value}");
        assert!(macros.lines().any(|line| line == entry), "missing {entry}");
    }
    for (name, size) in [("timeval", 16), ("kinfo_proc", 648), ("dm_flags", 24)] {
        let header = format!("0 | struct {name}");
        let record = layout
            .split("\n\n")
            .find(|r| r.lines().any(|line| line.trim() == header))
            .unwrap();
        assert!(record.contains(&format!("[sizeof={size},")), "{name} size");
        if name == "kinfo_proc" {
            for field in [
                "struct extern_proc kp_proc",
                "p_un",
                "struct timeval __p_starttime",
            ] {
                assert!(
                    record
                        .lines()
                        .any(|line| line.trim_start().starts_with("0 |") && line.ends_with(field)),
                    "{field} offset"
                );
            }
        }
    }
}

// Every trial needs a fresh process. Startup mutates the environment,
// descriptor limits and single-use preload state.
fn run(side: &str, round: usize, args: &[&str], opts: &[(&str, &str)], want: i32) -> String {
    let root = env::current_dir().unwrap();
    let output = Command::new(format!("./{side}"))
        .env_clear()
        .env("PATH", "/usr/bin:/bin")
        .env("HOME", &root)
        .env("TMPDIR", &root)
        .env("ROUND", round.to_string())
        .envs(opts.iter().copied())
        .args(args)
        .stderr(Stdio::inherit())
        .output()
        .unwrap();
    let trace = String::from_utf8(output.stdout).unwrap();
    assert_eq!(
        output.status.code(),
        Some(want),
        "{side} failed round {round}: {args:?}\n{trace}"
    );
    trace
}
fn compare(round: usize, args: &[&str], opts: &[(&str, &str)], want: i32) -> String {
    let reference = run("reference", round, args, opts, want);
    let port = run("port", round, args, opts, want);
    assert_eq!(reference, port, "round {round}: {args:?}");
    port
}

fn main() {
    verify_abi();
    fs::create_dir("modules").unwrap();
    let ids = [
        "alpha",
        "beta",
        "0123456789abcdef0123456789abcdef987",
        "none",
        "unlisted",
        "",
        "alpha trailing",
    ];
    for round in 0..512 {
        let id = ids[round / 2 % ids.len()];
        fs::write(
            "modules/main.fixups.tsv",
            format!("comment {round}\n# BUILD_ID\t{id}\n# BUILD_ID beta\n"),
        )
        .unwrap();
        // The pin frees the early-start argv copy when the loader joins.
        // Test explicit arguments synchronously, then exercise retained
        // arguments on the Rust side in both guest ABIs below.
        let trace = if round < 256 && round % 3 == 1 {
            let label = format!("round {round}");
            let words: Vec<_> = (1..=round % 71).rev().map(|n| format!("word{n}")).collect();
            let mut args = vec!["modules", "--", &label, "", "--"];
            args.extend(words.iter().map(String::as_str));
            compare(round, &args, &[], 0)
        } else {
            let args: &[&str] = match round / 2 % 5 {
                0 => &["modules", "one/two", "sdk"],
                1 => &["modules", "--"],
                _ => &["modules"],
            };
            compare(round, args, &[], 0)
        };
        assert!(
            trace.lines().any(|s| s == "done"),
            "incomplete round {round}"
        );
    }
    for round in [512, 513] {
        let trace = run(
            "port",
            round,
            &["modules", "--", "retained after preload", ""],
            &[("DM_PRELOAD", "1")],
            0,
        );
        assert!(
            trace
                .lines()
                .any(|s| s == " [game] [retained after preload] []"),
            "preload argv round {round}"
        );
    }
    compare(514, &["--check-tables"], &[], 1);
    for (mode, want) in [("1", 0), ("2", 1)] {
        compare(
            514,
            &[],
            &[("DM_PSO_PREBUILD", "tool"), ("PSO", mode)],
            want,
        );
    }
    compare(514, &[], &[], 91);
    compare(600, &["modules"], &[], 91);
    compare(601, &["modules"], &[], 91);
    println!(
        "Host entry matched 512 synthetic ARM32 and AArch64 launches, table, prebuild and fatal paths. Preloaded guest arguments survived the join."
    );
}
