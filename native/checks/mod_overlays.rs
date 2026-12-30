//! Run in an empty temporary folder with a clean environment. Compare the
//! complete report, including counts, source ordering and warning placement.
#[path = "../mod_overlays.rs"]
mod mod_overlays;
use std::{
    env,
    ffi::{CStr, OsStr, c_char},
    fs, io,
    os::unix::{ffi::OsStrExt, fs::symlink},
};

unsafe extern "C" {
    fn upstream_checks() -> i32;
    fn setup_case(i: u32);
    fn report(reference: i32) -> *const c_char;
}

fn overlays(i: u32) {
    let specs = [
        "",
        "plugin",
        ":plugin::missing:",
        "plain:folder π",
        "plugin:link",
        "missing:plain::plugin",
        "::",
        "link:link",
    ];
    let keys = [
        "DM_ROMFS_OVERLAY",
        "DM_AOC_OVERLAY_10",
        "DM_AOC_OVERLAY_2147483647",
        "DM_AOC_OVERLAY_2",
        "DM_AOC_OVERLAY_0",
        "DM_AOC_OVERLAY_100",
        "DM_AOC_OVERLAY_9",
        "DM_AOC_OVERLAY_4",
        "DM_AOC_OVERLAY_1",
        "DM_AOC_OVERLAY_29",
        "DM_AOC_OVERLAY_30",
        "DM_AOC_OVERLAY_3",
    ];
    // SAFETY: this standalone fixture is single threaded. No caller retains
    // environment pointers between reports.
    unsafe {
        for (idx, key) in keys.iter().enumerate() {
            if i.is_multiple_of(17) {
                env::remove_var(key);
            } else {
                env::set_var(key, specs[(i as usize + idx) % specs.len()]);
            }
        }
        for invalid in [
            "",
            "01",
            "-1",
            "2147483648",
            "99999999999999999999",
            "+1",
            "2x",
            " 1",
        ] {
            env::set_var(format!("DM_AOC_OVERLAY_{invalid}"), "plugin");
        }
        if i.is_multiple_of(19) {
            env::set_var(
                "DM_ROMFS_OVERLAY",
                OsStr::from_bytes(b"invalid-\xff:plugin"),
            );
        }
    }
}

fn main() -> io::Result<()> {
    // SAFETY: fixture owns all state and runs its upstream suite only once.
    assert_eq!(unsafe { upstream_checks() }, 0);
    fs::create_dir("plugin")?;
    fs::create_dir("folder π")?;
    fs::write("plain", b"not a directory")?;
    symlink("plugin", "link")?;
    fs::write(
        "plugin/sdk.exefs.tsv",
        b"# sdk decaf\nA\taddon.ips\tprivate\n",
    )?;
    let headers = [
        "# main ABCDE012: table\r\n",
        "# main bad\n",
        "# main\x0bbad\n",
        "#\x0bmain ABCDE012\n",
        "# other xyz\n",
        "#\tmain\tAbCde012\n",
        "# main\n",
        "",
        "#main ABCDE012g\n",
        "0\tkept\n# main FFFF\n",
        "# main 00112233445566778899aabbccddeeff\n",
    ];
    for i in 0..512u32 {
        let mut tsv = headers[i as usize % headers.len()].as_bytes().to_vec();
        tsv.extend(format!("{i:016x}\tpatch%{i}.ips\tprivate\r\n").bytes());
        tsv.extend_from_slice(b"no tab\n\tno hash\n3\t\tmissing\n4\tbad\0tail\n5\t\xff.ips\n");
        if i.is_multiple_of(4) {
            // The original uses 1,399-byte fgets chunks.
            tsv.extend(std::iter::repeat_n(b'x', 1397 + (i as usize % 7)));
            tsv.extend_from_slice(b"6\tboundary\n");
        }
        tsv.extend_from_slice(b"7\tlast.ips");
        fs::write("main.exefs.tsv", tsv)?;
        overlays(i);
        // SAFETY: report() returns a NUL-terminated static buffer. Copy the
        // reference before the second call reuses that buffer.
        unsafe {
            setup_case(i);
            let expected = CStr::from_ptr(report(1)).to_owned();
            let actual = CStr::from_ptr(report(0));
            assert_eq!(actual, expected.as_c_str(), "overlay trial {i}");
            assert!(!actual.to_string_lossy().contains("private"));
        }
    }
    println!("512 synthetic module, overlay and menu reports matched the pinned host");
    Ok(())
}
