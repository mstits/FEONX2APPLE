// SPDX-License-Identifier: MIT
use super::*;
use std::{
    os::unix::fs::symlink,
    time::{Duration, UNIX_EPOCH},
};

#[test]
fn capture_selection_and_names() {
    for mask in 0..256 {
        let queue = (mask & 1 != 0).then_some(17);
        let id = capture_target(queue, 5, mask & 2 != 0, mask & 4 != 0);
        assert_eq!(id, if mask & 7 == 1 { 17 } else { 5 });
        let frame = u64::MAX - mask;
        let name = trace_name((mask * 86400) as i64, frame).unwrap();
        assert!(name.starts_with("dm_1970") || name.starts_with("dm_1969"));
        assert!(name.ends_with(&format!("_f{frame}.gputrace")));
        let count = mask as i64 - 32;
        let setting = CString::new(format!("  {count} extra")).unwrap();
        assert_eq!(keep_previous(Some(&setting)), (count - 1).max(0) as usize);
    }
    assert_eq!(keep_previous(None), 1);
    assert_eq!(keep_previous(Some(c"unlimited")), 0);
}

#[test]
fn trace_boundary_matches_stable_newest_first() {
    for i in 0..256usize {
        let mut traces: Vec<_> = (0..(i * 23) % 127)
            .map(|k| Trace {
                date: (!(k + i).is_multiple_of(13))
                    .then_some(UNIX_EPOCH + Duration::from_secs(((k * 37 + i) % 31) as u64)),
                order: k,
                path: PathBuf::new(),
            })
            .collect();
        let keep = i * 43 % 103;
        let mut reference: Vec<_> = traces.iter().map(|t| (t.date, t.order)).collect();
        reference.sort_by_key(|v| std::cmp::Reverse(v.0));
        let mut wanted: Vec<_> = reference.into_iter().skip(keep).map(|v| v.1).collect();
        let mut got: Vec<_> = expired(&mut traces, keep).iter().map(|t| t.order).collect();
        wanted.sort_unstable();
        got.sort_unstable();
        assert_eq!(got, wanted);
    }
}

#[test]
fn only_direct_matching_entries_are_pruned() {
    let root = PathBuf::from(std::env::var_os("FEO_CAPTURE_FIXTURE").unwrap());
    let dir = root.join("new traces");
    fs::create_dir(&dir).unwrap();
    let outside = root.join("outside");
    fs::create_dir(&outside).unwrap();
    fs::write(outside.join("sentinel"), b"unchanged").unwrap();
    symlink(&outside, dir.join("dm_link.gputrace")).unwrap();
    let package = dir.join("dm_folder.gputrace");
    fs::create_dir(&package).unwrap();
    fs::write(package.join("nested"), b"dummy").unwrap();
    fs::write(dir.join("dm_old.gputrace"), b"").unwrap();
    for keep in ["recording.gputrace", "dm_notes", "dm_old.gputrace.backup"] {
        fs::write(dir.join(keep), b"").unwrap();
    }
    let mut removed = 0;
    prune(&dir, 0, |_| removed += 1).unwrap();
    assert_eq!(removed, 3);
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 3);
    assert_eq!(fs::read(outside.join("sentinel")).unwrap(), b"unchanged");
}
