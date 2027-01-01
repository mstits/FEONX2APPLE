#!/bin/sh
# Only synthetic files on a local APFS volume. The reference handles and
# process-local caches must never be shared with a Rust trial.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/fs.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
host=$PWD/engine/dm/host
fixture=native/checks/fs.rs
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address --cfg fs_asan
        # As in registration.h, only the table must be free of redzones.
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' native/fs.rs > "$work/fs.rs"
        for m in fs_archive fs_dirs fs_io fs_mounts fs_storage romfs control_path force bigstack; do
            cp "native/$m.rs" "$work"
        done
        mkdir "$work/checks"
        cp native/checks/fs.rs "$work/checks"
        fixture="$work/checks/fs.rs"
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    -Ddm_system_dir=reference_system_dir -Ddm_save_title=reference_save_title \
    -Ddm_fs_commit_count=reference_commit_count -Ddm_fs_snapshot_committed=reference_snapshot \
    -Ddm_fs_teardown=reference_teardown -Xclang -fdump-record-layouts \
    -c "$host/hle_fs.c" -o "$work/reference.o" >"$work/layout"
"$cc" -mcpu="$cpu" -O2 $san -I"$host" -c "$host/tests/t_fs_stub.c" -o "$work/stubs.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    "$fixture" -Clink-arg="$work/reference.o" -Clink-arg="$work/stubs.o" \
    -Clink-arg=-Wl,-u,_feo_fs_services -o "$work/check"
cd "$work"
fs_trial() {
    dir=$work/$1-$2
    mkdir "$dir"
    if ! (cd "$dir" && env -i PATH=/usr/bin:/bin HOME="$dir" CFFIXED_USER_HOME="$dir" TMPDIR="$dir" \
        "$work/check" "$2" "$1" "$host/hle_fs.c" "$work/layout") > "$dir/out" 2> "$dir/log"; then
        tail -12 "$dir/log" >&2
        exit 1
    fi
}
for area in 0 1 2 3 4 5 6; do
    fs_trial "$area" 0
    fs_trial "$area" 1
    test -s "$area-0/out"
    cmp "$area-0/out" "$area-1/out"
done
echo 'FS matched 77 registrations, mounted media, directories, file I/O, archives, cache capacities, paths and transactional saves'
# Closed IDs deliberately diverge from the reference. Exercise both widths.
fs_trial 7 1
fs_trial 8 1
echo 'FS rejected stale and unowned file handles in 512 Rust-only descriptor reuse rounds'
