#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-guest-file.XXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
cc=${CC:-clang}
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Isolate the pinned file-backing implementation. The fixture supplies
# neighboring SVC state, time and pressure readings in both executables.
sed -n '/^static size_t env_size(/,/^static void \*alias_windows_thread(void \*arg);/ {
    /^static void \*alias_windows_thread(void \*arg);/!p
}
/^static void guest_file_teardown(/,/^}/p' "$host/hle_svc.c" > "$work/reference.inc"
cat native/guest_file.rs native/checks/guest_file.rs > "$work/guest_file.rs"
cat > "$work/check.rs" <<RS
#![no_main]
#[allow(dead_code)]
#[path = "$PWD/native/profile.rs"] mod profile;
mod memstat {
    pub(crate) fn guest_file_vm() -> [u64;4] { [1 << 30, 2 << 30, 3 << 30, 4 << 30] }
}
mod svc {
    unsafe extern "C" {
        fn gf_sleep(sec:u32) -> i32;
        fn gf_sweep();
        fn gf_spans(out:*mut usize);
    }
    pub(crate) fn bg_sleep(sec:u32) -> bool { unsafe { gf_sleep(sec) != 0 } }
    pub(crate) fn guest_file_sweep() { unsafe { gf_sweep() } }
    pub(crate) fn guest_file_spans() -> [(usize,usize);3] {
        let mut spans = [0;6];
        unsafe { gf_spans(spans.as_mut_ptr()); }
        [(spans[0],spans[1]),(spans[2],spans[3]),(spans[4],spans[5])]
    }
}
mod guest_file;
RS
compile() {
    "$cc" -I"$host" -I"$work" -Wall -Werror -Wno-unused-function -O2 -mcpu="$cpu" \
        -DDM_GAME_PROFILE_IMPL -DDM_LOG_IMPL $san native/checks/guest_file.c "$@"
}
compile -DREFERENCE -framework CoreFoundation -o "$work/ref"
san=
compile -c -o "$work/fixture.o"
set --
if [ "${FEO_SANITIZER:-}" = address ]; then
    set -- +nightly -Zsanitizer=address
fi
rustc "$@" --edition 2024 --cfg test -Cpanic=abort -Ccodegen-units=1 -Ctarget-cpu="$cpu" \
    -Dwarnings -O "$work/check.rs" -Clink-arg="$work/fixture.o" -o "$work/rust"
cd "$work"
mkdir sparse
compare() {
    expected=$1
    shift
    for side in ref rust; do
        rc=0
        env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$@" "./$side" ${script:-} > "$side.log" || rc=$?
        if [ "$rc" != "$expected" ]; then tail -12 "$side.log"; exit 1; fi
        sed -E 's/range 0x[[:xdigit:]]+\+/range addr+/g; s/guest-[0-9]+-/guest-pid-/g; s/[0-9]+ ms chunked/time ms chunked/g' "$side.log" > "$side.out"
        test -z "$(ls -A sparse)"
    done
    diff -u ref.out rust.out
}
script=
compare 0
test "$(grep -c '^trial ' rust.out)" -eq 256
for script in 0 1 2 3 4 5 6 7 8 9 10 11 12 13; do
    case $script in
        1|3|4|5|8|9) compare 87 ;;
        *) compare 0 ;;
    esac
done
test "$(grep -c '^done 23 ' rust.out)" -eq 256
script=0
for value in 63M 65537k 2GB 18446744073709551615G; do
    compare 91 DM_GUEST_FILE_CHUNK="$value"
done
compare 91 DM_GUEST_FILE_HOST=1
echo 'Guest files matched 256 synthetic sessions, 269 pressure traces and 5 invalid sizes.'
