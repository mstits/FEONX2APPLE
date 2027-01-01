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
mkdir "$work/checks"
cat native/guest_file.rs native/checks/guest_file.rs > "$work/checks/guest_file.rs"
cp native/profile.rs "$work/profile.rs"
cp native/checks/guest_file_driver.rs "$work/checks/main.rs"
set --
if [ "${FEO_SANITIZER:-}" = address ]; then
    # Use CC matching nightly Rust (for example, llvm@22) for both objects.
    set -- +nightly -Zsanitizer=address
fi
# Only the implementation and the pin's static accessors differ.
for side in ref rust; do
    define=
    cfg=
    if [ "$side" = ref ]; then
        define=-DREFERENCE
        cfg="--cfg reference"
    fi
    "$cc" -I"$host" -I"$work" -Wall -Werror -Wno-unused-function -O2 -mcpu="$cpu" \
        -DDM_GAME_PROFILE_IMPL -DDM_LOG_IMPL $san $define -c native/checks/guest_file.c -o "$work/$side.o"
    rustc "$@" --edition 2024 --cfg test $cfg -Cpanic=abort -Ccodegen-units=1 -Ctarget-cpu="$cpu" \
        -Dwarnings -O "$work/checks/main.rs" -Clink-arg="$work/$side.o" -o "$work/$side"
done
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
