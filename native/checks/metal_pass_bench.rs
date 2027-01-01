// SPDX-License-Identifier: MIT
//! Measure each implementation in its own process. Alternate forward and
//! reverse order so every baseline runs before and after the port equally.
//! The fixture reports thread CPU time and a checksum of all 11 outputs.
use std::{collections::BTreeMap, env, path::Path, process::Command};

fn measure(root: &Path, side: &str) -> BTreeMap<String, (u64, u64, u64)> {
    let output = Command::new(root.join(side))
        .arg("--measure")
        .output()
        .unwrap();
    assert!(output.status.success(), "pass timing failed for {side}");
    String::from_utf8(output.stdout)
        .unwrap()
        .lines()
        .map(|line| {
            let mut parts = line.split_ascii_whitespace();
            let name = parts.next().unwrap().to_owned();
            let mut number = || parts.next().unwrap().parse::<u64>().unwrap();
            let result = (number(), number(), number());
            assert!(parts.next().is_none() && result.0 != 0 && result.1 != 0);
            (name, result)
        })
        .collect()
}

fn median(samples: &mut [u64]) -> f64 {
    samples.sort_unstable();
    let mid = samples.len() / 2;
    (samples[mid - 1] + samples[mid]) as f64 * 0.5
}

fn main() {
    const PAIRS: usize = 200;
    let mut args = env::args().skip(1);
    let root = args.next().expect("fixture folder");
    let names: Vec<_> = args.collect();
    assert!(names.len() >= 2 && names[0] == "port");
    let mut samples = vec![BTreeMap::<String, Vec<u64>>::new(); names.len()];
    let expected = measure(Path::new(&root), &names[0]);
    assert_eq!(expected.len(), 10);
    for trial in 0..PAIRS {
        for step in 0..names.len() {
            // Rotate after each forward/reverse pair. With the pin and
            // three previous releases, all five slots get 40 visits each.
            let offset = if trial % 2 == 0 {
                step
            } else {
                names.len() - 1 - step
            };
            let side = (trial / 2 + offset) % names.len();
            let batch = measure(Path::new(&root), &names[side]);
            assert_eq!(batch.len(), expected.len());
            for (key, (count, elapsed, sum)) in batch {
                let (wanted, _, checksum) = expected[&key];
                assert_eq!(
                    (count, sum),
                    (wanted, checksum),
                    "{} {key} trial {trial}",
                    names[side]
                );
                samples[side].entry(key).or_default().push(elapsed);
            }
        }
    }
    let (candidate, baselines) = samples.split_first_mut().unwrap();
    for (key, (count, _, checksum)) in expected {
        let port = candidate.get_mut(&key).unwrap();
        let mut current = port.clone();
        let ns = median(&mut current) / count as f64;
        for (name, baseline) in names[1..].iter().zip(baselines.iter_mut()) {
            let reference = baseline.get_mut(&key).unwrap();
            let wins = port
                .iter()
                .zip(reference.iter())
                .filter(|(a, b)| a < b)
                .count();
            let before = median(reference) / count as f64;
            println!(
                "{key}, {count} scans, {name} {before:.2} ns, port {ns:.2} ns, delta {:+.2}%, faster {wins}/{PAIRS}, sum {checksum}",
                (ns / before - 1.) * 100.
            );
        }
    }
}
