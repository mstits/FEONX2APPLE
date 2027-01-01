// SPDX-License-Identifier: MIT
//! Replay each successful session with one exception at every reachable call.
use super::*;

unsafe extern "C" {
    fn mock_inject(index: usize, kind: usize);
    fn mock_fired() -> bool;
    fn mock_count() -> usize;
    fn mock_calls() -> Id;
    fn mock_live() -> i32;
}

fn exercise(rust: bool, plain: bool, variant: usize, index: usize) -> (Vec<Owned>, usize) {
    let h = fake(c"FaultHaptics");
    let pad = channel(&h, 0, plain, 0, 0);
    let v = variant as f32;
    // The reference catches NSException. For the same operation on the Rust
    // path also inject arbitrary objects and exceptions with throwing getters.
    let kind = if rust && variant >= 4 {
        1 + variant % 2
    } else {
        0
    };
    // Each run finishes before the next starts. The mock retains all its
    // engines. The old reset and snapshots transfer one retain to this scope.
    unsafe {
        mock_inject(index, kind);
        let start = mock_begin(pad.0, rust, 1. + 0.125 * v, 0.015 * v);
        let snapshot = || Owned(mock_snapshot(h.0, start));
        mock_send(v.mul_add(0.03, 0.25), 0.15);
        let mut trace = vec![snapshot()];
        let old = Owned(mock_save_reset(h.0));
        mock_advance((variant as f64).mul_add(0.02, 0.37));
        mock_send(0., 0.);
        mock_advance(1.1);
        trace.push(snapshot());
        assert_eq!(mock_fired(), index != 0);
        let length = mock_count();
        mock_advance(1.3);
        mock_send(0.42, v.mul_add(0.025, 0.15));
        mock_invoke(old.0);
        trace.push(snapshot());
        mock_disconnect(rust);
        mock_advance(2.);
        trace.push(snapshot());
        assert_eq!(mock_pending(), 0);
        dm_haptics_init(None, 0);
        trace.push(Owned(mock_calls()));
        (trace, length)
    }
}

pub(super) fn run() {
    let mut cases = 0;
    for plain in [false, true] {
        for variant in 0..8 {
            let mut count = 0;
            let mut index = 0;
            while index <= count {
                pooled(|| {
                    let (expected, length) = exercise(false, plain, variant, index);
                    let (actual, observed) = exercise(true, plain, variant, index);
                    let name = format!("plain {plain} variant {variant} fault {index}");
                    assert_eq!(length, observed, "{name} call count before recovery");
                    compare(format_args!("{name}"), &expected, &actual);
                    if index == 0 {
                        count = length;
                    } else {
                        cases += 1;
                    }
                });
                assert_eq!(unsafe { mock_live() }, 0, "ARC leak at fault {index}");
                index += 1;
            }
        }
    }
    assert!(cases >= 640);
    println!(
        "Core Haptics matched {cases} throwing mock sessions including ARC cleanup and recovery"
    );
}
