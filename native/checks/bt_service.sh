#!/bin/sh
# Compare offline Bluetooth replies using synthetic kernel handles only.
set -eu
cd "$(dirname "$0")/../.."
cpu=${FEO_CPU:-native}
# For ASan set CC to the Clang matching nightly Rust (e.g. llvm@22).
cc=${CC:-clang}
host=engine/dm/host
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
case ${FEO_SANITIZER:-} in
    "") flags=; set -- ;;
    address) flags="-g -fsanitize=address"; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Expose the two reference callbacks without registering duplicate services.
sed -e '/^SF_SERVICE/d' \
    -e 's/^static Result bt_answer/Result ref_bt_answer/' \
    -e 's/^static Result btm_user_answer/Result ref_btm_user_answer/' \
    "$host/hle_bt_sv.c" > "$work/reference.c"
"$cc" -O2 -mcpu="$cpu" $flags -Wall -Werror -Wno-unused-function -I"$host" \
    -c "$work/reference.c" -o "$work/reference.o"
rustc "$@" --edition=2024 -O -Cpanic=abort -Ctarget-cpu="$cpu" -Dwarnings \
    native/checks/bt_service.rs -Clink-arg="$work/reference.o" -o "$work/check"
"$work/check" 2>"$work/log" || { cat "$work/log" >&2; exit 1; }
# Unknown commands must emit the same diagnostic on both sides.
for name in bt btm:u btm:uc; do
    test "$(grep -Fxc "[dm] [RED] $name: unimplemented command 4294967295" "$work/log")" = 2
done
