#!/bin/sh
# Exercise only synthetic files on a local APFS volume. The C reference
# handles and process-local caches must never be shared with a Rust trial.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/fs.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
host=$PWD/engine/dm/host
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
    -c native/checks/fs.c -o "$work/fixture.o"
"$cc" -mcpu="$cpu" -O2 $san -I"$host" -c "$host/tests/t_fs_stub.c" -o "$work/stubs.o"
{
    if [ -n "$san" ]; then
        echo '#![feature(sanitize)]'
        sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' native/fs.rs > "$work/fs.rs"
        for m in archive dirs io mounts storage; do cp "native/fs_$m.rs" "$work"; done
        printf '#[path = "%s/fs.rs"] mod fs;\n' "$work"
    else
        echo '#[path = "native/fs.rs"] mod fs;'
    fi
    cat <<'RS'
#[path="native/romfs.rs"] mod romfs;
#[path="native/control_path.rs"] mod control_path;
#[path="native/force.rs"] mod force;
#[path="native/bigstack.rs"] mod bigstack;
mod game_profile {
    #[repr(C)]
    pub struct Game { _head: [u64; 4], pub program_id: u64 }
    unsafe extern "C" { pub fn dm_game_cur() -> *const Game; }
}
unsafe extern "C" { fn fs_compare(side: i32, area: i32); }
fn main() {
    let mut args = std::env::args().skip(1).map(|n| n.parse().unwrap());
    unsafe { fs_compare(args.next().unwrap(), args.next().unwrap()) }
}
RS
} | rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    - -Clink-arg="$work/fixture.o" -Clink-arg="$work/stubs.o" -Clink-arg=-Wl,-u,_feo_fs_services -o "$work/check"
cd "$work"
fs_trial() {
    dir=$work/$1-$2
    mkdir "$dir"
    if ! (cd "$dir" && env -i PATH=/usr/bin:/bin HOME="$dir" TMPDIR="$dir" "$work/check" "$2" "$1") \
        > "$dir/out" 2> "$dir/log"; then
        tail -12 "$dir/log" >&2
        exit 1
    fi
}
for area in 0 1 2 3 4 5 6; do
    fs_trial "$area" 0
    fs_trial "$area" 1
    cmp "$area-0/out" "$area-1/out"
done
echo 'FS matched 77 registrations, mounted media, directories, file I/O, archives, cache capacities, paths and transactional saves'
# Closed IDs deliberately diverge from the reference. Exercise both widths.
fs_trial 7 1
fs_trial 8 1
echo 'FS rejected stale and unowned file handles in 512 Rust-only descriptor reuse rounds'
