//! Alternate the two implementations to reduce warmup and ordering bias.
//! Compare CPU time from the fixture, excluding process launch and setup.
use std::{env, path::Path, process::Command};

fn measure(root: &Path, side: &str) -> (f64, u32) {
    let result = Command::new(root.join(side))
        .arg(side)
        .output()
        .expect("run indirect draw probe");
    assert!(result.status.success(), "probe failed for {side}");
    let line = std::str::from_utf8(&result.stdout).unwrap().trim();
    let (ms, count) = line
        .strip_suffix(" hits)")
        .and_then(|s| s.rsplit_once(" ms ("))
        .expect("expected timing and hit count");
    let ms: f64 = ms.split_whitespace().next_back().unwrap().parse().unwrap();
    assert!(ms.is_finite() && ms > 0.);
    (ms, count.parse().unwrap())
}

fn main() {
    const PAIRS: usize = 200;
    let root = env::args_os().nth(1).expect("fixture directory");
    let mut times = [Vec::with_capacity(PAIRS), Vec::with_capacity(PAIRS)];
    let mut faster = 0;
    for i in 0..PAIRS {
        let mut hits = [0; 2];
        let mut pair = [0.0; 2];
        for side in [i % 2, 1 - i % 2] {
            (pair[side], hits[side]) = measure(Path::new(&root), ["reference", "port"][side]);
        }
        assert_eq!(hits[0], hits[1], "lookup mismatch in pair {i}");
        assert!(hits[0] > 0);
        for (samples, elapsed) in times.iter_mut().zip(pair) {
            samples.push(elapsed);
        }
        faster += usize::from(pair[1] < pair[0]);
    }
    let [reference, port] = times.map(|mut values| {
        values.sort_unstable_by(f64::total_cmp);
        (values[PAIRS / 2 - 1] + values[PAIRS / 2]) / 2.
    });
    println!(
        "Indirect draws, {PAIRS} pairs of 1,024 builds with 512 ranges and probes each. Median CPU time {reference:.3} ms pinned, {port:.3} ms Rust. Rust faster in {faster} pairs."
    );
}
