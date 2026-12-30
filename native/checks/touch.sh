#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
host=engine/dm/host
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
# For full instrumentation, use a CC matching nightly Rust (e.g. LLVM 22).
case "${FEO_SANITIZER:-}" in
    "") san= ;;
    address) san=-fsanitize=address ;;
    *) echo "Use address with FEO_SANITIZER" >&2; exit 2 ;;
esac

# Keep the independent host implementation under a second set of ABI names.
set --
for fn in dm_touch_observer dm_touch_set dm_touch_script dm_touch_mode_change \
          touch_fill touch_fill_n gesture_fill; do
    set -- "$@" "-D$fn=ref_$fn"
done
"$cc" $san -mcpu="$cpu" -O2 -I"$host" "$@" -c "$host/hle_touch.c" -o "$work/ref.o"

set --
if [ -n "$san" ]; then set -- +nightly -Zsanitizer=address -Coverflow-checks=yes; fi
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    --crate-name touch_host --crate-type staticlib - -o "$work/touch.a" <<'RS'
#[path = "native/gestures.rs"] mod gestures;
#[path = "native/touch.rs"] mod touch;
RS

# dm.h supplies the weak logger, as in the upstream unit tests.
for test in t_touch t_gesture t_oe; do
    "$cc" -mcpu="$cpu" -O1 -fsanitize=address,undefined -fno-sanitize-recover=all \
        -Wall -Werror -Wno-unused-function -I"$host" -include dm.h \
        "$host/tests/$test.c" "$work/touch.a" -o "$work/test"
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$work/test" \
        > "$work/log" 2>&1 || { tail -40 "$work/log"; exit 1; }
    tail -1 "$work/log"
done
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings \
    native/checks/touch.rs -Clink-arg="$work/ref.o" -Clink-arg="$work/touch.a" -o "$work/check"
env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin "$work/check"
# The two producers must log identical reports, including both 500-line
# budgets and the single touch limit notice, before concurrent reads begin.
env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin DM_TOUCH_LOG=1 \
    "$work/check" >/dev/null 2>"$work/log" || { tail -40 "$work/log"; exit 1; }
awk '/^\[dm\]/ { seen[$0]++ }
     END { for (line in seen) { if (seen[line] != 2) { print line; exit 1 } n++ }
           if (n != 1001) { print "Unexpected number of distinct log lines", n; exit 1 } }' "$work/log"
