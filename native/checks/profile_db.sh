#!/bin/sh
# The reference and port see independent synthetic system folders.
set -eu
cd "$(dirname "$0")/../.."
host=$PWD/engine/dm/host
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
san=
feature=
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address)
        # Match a nightly Rust compiler with the corresponding Clang (LLVM 22).
        set -- +nightly -Zsanitizer=address
        san=-fsanitize=address
        feature='#![feature(sanitize)]' ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
build() {
    rustc "$@" --edition=2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings
}
compile() {
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" "$@"
}
run() {
    (cd "$work" && env -i PATH=/usr/bin:/bin HOME="$work" CFFIXED_USER_HOME="$work" TMPDIR="$work" "$@") \
        2>"$work/log" || { tail -20 "$work/log" >&2; exit 1; }
}

# Retain the packed layout and CRC writer used to construct the upstream
# fixture. Route its private state assertions through test-only accessors.
{
    sed '/^static void mii_default/,$d' "$host/hle_mii.c"
    sed -n '/^enum { MII_DB_SIZE/,/^}/p; /^enum { MII_HOST_HEAD/p; /^enum { MII_SRC_DATABASE/p' "$host/hle_mii.c"
    cat <<'C'
extern const hle_force_ent feo_profile_services[18];
extern int mii_db_parse(const uint8_t *, size_t, mii_charinfo *);
extern void mii_db_load(void);
extern int owned(void);
extern void resize_database(int);
extern void get_record(int, mii_charinfo *);
static mii_charinfo record;
#define g_mii_n h_mii_Count(NULL, MII_SRC_DATABASE)
#define g_mii_own owned()
C
    awk -v names="$work/names" '
        /^HLE_FORCE\(/ {
            split($0, desc, "\"")
            sub(/^HLE_FORCE\("[^"]+", *"[^"]+", */, "")
            sub(/\) *\{.*/, "")
            split($0, signature, /, */)
            label = signature[2]
            sub(/^[^,]+, *[^,]+, */, "")
            printf "#define %s ((%s (*)(%s))feo_profile_services[%d].fn)\n", label, signature[1], $0, n++
            printf "%s\t%s\t%s\n", substr(label, 7), desc[2], desc[4] > names
        }
        END { if (n != 18) exit 1 }' "$host/hle_mii.c"
    sed -e '/^#include "..\/hle_mii.c"/d' \
        -e 's/memset(g_mii_db, 0, sizeof g_mii_db); mii_db_load();/resize_database(0); mii_db_load(); get_record(2, \&record);/' \
        -e 's/g_mii_db\[2\]/record/g; s/g_mii_n = MII_DB_MAX;/resize_database(MII_DB_MAX);/; s/g_mii_n = 2;/resize_database(2);/' \
        "$host/tests/t_mii.c"
} >"$work/unit.c"
compile -c "$host/hle_bigstack.c" -o "$work/stack.o"
compile -x c -c - -o "$work/ref.o" <<'C'
#include "hle_mii.c"
void fixture_reload(void) { mii_db_load(); }
C
compare() {
    side=$1; shift
    build "$@" native/checks/profile_db.rs -Clink-arg="$work/stack.o" \
        -Clink-arg=-Wl,-dead_strip -o "$work/$side"
    mkdir "$work/$side.dir"
    run "$work/$side" "$side.dir" >"$work/$side.out"
}
export FEO_PROFILE_NAMES="$work/names"
compare reference "$@" -Clink-arg="$work/ref.o"

src=$PWD/native/profile_db.rs
if [ -n "$san" ]; then
    # Do not put global redzones between section entries.
    sed '/^#\[unsafe(link_section/i\
#[sanitize(address = "off")]
' "$src" > "$work/profile_db.rs"
    src=$work/profile_db.rs
fi
build "$@" --crate-type=staticlib -Ccodegen-units=1 - -o "$work/profile.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$src"] mod profile_db;
use profile_db::{Record, DATABASE};
#[unsafe(no_mangle)]
unsafe extern "C" fn mii_db_parse(data: *const u8, len: usize, out: *mut Record) -> i32 {
    match profile_db::parse_console(unsafe { std::slice::from_raw_parts(data, len) }) {
        Ok(records) => {
            unsafe { std::ptr::copy_nonoverlapping(records.as_ptr(), out, records.len()) };
            records.len() as i32
        }
        Err(e) => e,
    }
}
#[unsafe(no_mangle)]
extern "C" fn mii_db_load() { *DATABASE.lock().unwrap() = profile_db::load(); }
#[unsafe(no_mangle)]
extern "C" fn fixture_reload() { mii_db_load() }
#[unsafe(no_mangle)]
extern "C" fn owned() -> i32 { DATABASE.lock().unwrap().own as i32 }
#[unsafe(no_mangle)]
extern "C" fn resize_database(len: i32) { DATABASE.lock().unwrap().rows.resize(len as usize, [0;88]); }
#[unsafe(no_mangle)]
unsafe extern "C" fn get_record(i: i32, out: *mut Record) {
    unsafe { out.write(DATABASE.lock().unwrap().rows[i as usize]) };
}
RS
compare port "$@" -Clink-arg="$work/profile.a" -Clink-arg=-Wl,-u,_feo_profile_services
cmp "$work/reference.out" "$work/port.out"
echo 'Profile database matched 18 registrations, 256 ordinary and 256 guarded trials, 256 concurrent appends and persistence checks'

mkdir "$work/build"
compile "$work/unit.c" "$work/profile.a" -Wl,-u,_feo_profile_services -o "$work/unit"
run "$work/unit"
sed '/^#include "..\/hle_mii.c"/d; s|^#include "../hle_fs.c"|#include "hle_fs.c"|' \
    "$host/tests/t_mii_sysdata.c" >"$work/system.c"
compile "$work/system.c" "$host/hle_bigstack.c" "$host/save_sync.c" "$host/hle_account_users.c" \
    "$work/profile.a" -lz -o "$work/system"
run "$work/system" >"$work/system.out" || { cat "$work/system.out"; exit 1; }
tail -1 "$work/system.out"
