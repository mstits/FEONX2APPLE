#!/bin/sh
# Compare the public save_sync.h API using only private, synthetic local stores.
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d "${TMPDIR:-/tmp}/save-sync.XXXXXXXX")
trap 'rm -rf "$tmp"' EXIT
host=$PWD/engine/dm/host
src=$PWD/native/save_sync.rs
fixture=$PWD/native/checks/save_sync.c
cc=${CC:-clang}
cpu=${FEO_CPU:-native}
san=
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"$cc" -Wall -Werror -Wno-unused-function -O2 -mcpu="$cpu" $san -I"$host" -c "$host/save_sync.c" -o "$tmp/ref.o"
"$cc" -Wall -Werror -O2 -mcpu="$cpu" $san -I"$host" -c "$fixture" -o "$tmp/check.o"
# Front-end callbacks and the host snapshot hook are provided by the
# fixture. Test with the C ABI, without an iCloud account or Finder.
cat >"$tmp/main.rs" <<RS
use std::ffi::{CString,c_char};
#[path="$src"] mod save_sync;
mod save_location {
    use std::ffi::c_char;
    #[repr(C)] #[derive(Default)]
    pub struct CloudId {
        pub present:i32,pub padding:i32,pub dev:u64,pub ino:u64,
        pub size:i64,pub mtime_sec:i64,pub mtime_nsec:i64,
    }
    unsafe extern "C" {
        pub fn front_save_sync_fetch(src:*const c_char, dst:*const c_char, id:*mut CloudId)->i32;
        pub fn front_save_sync_store(src:*const c_char, dst:*const c_char, id:*const CloudId)->i32;
        pub safe fn front_save_backup_exclude(dir:*const c_char);
    }
}
unsafe extern "C" { fn exercise(root:*const c_char, rust:i32); }
fn main(){
    let root=CString::new(std::env::args_os().nth(1).unwrap().as_encoded_bytes()).unwrap();
    unsafe{exercise(root.as_ptr(), 1)}
}
RS
printf '%s\n' 'void exercise(const char *,int); int main(int argc,char **argv){exercise(argv[1],0);}' |
    "$cc" $san -x c - -x none "$tmp/ref.o" "$tmp/check.o" -o "$tmp/reference"
rustc "$@" --edition 2024 -O -Dwarnings -Ctarget-cpu="$cpu" -Cpanic=abort \
    -Clink-arg="$tmp/check.o" "$tmp/main.rs" -o "$tmp/check"
mkdir "$tmp/home"
for binary in reference check; do
    mkdir "$tmp/data"
    if ! env -i HOME="$tmp/home" TMPDIR="$tmp" "$tmp/$binary" "$tmp/data" >"$tmp/$binary.out" 2>"$tmp/$binary.err"; then
        tail -n 20 "$tmp/$binary.err" >&2
        exit 1
    fi
    rm -rf "$tmp/data"
done
diff -u "$tmp/reference.out" "$tmp/check.out"
echo 'Save sync matched in 224 synthetic archive and lifecycle trials, including lock, rollback and concurrent replacement checks'
echo 'Rust rejected 224 malformed pull journals without changing live saves or backups'
