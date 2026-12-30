#!/bin/sh
# The real and reference services share fake kernel calls and no HID drivers.
set -eu
cd "$(dirname "$0")/../.."
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
# For sanitizers choose a CC matching nightly Rust, e.g. LLVM 22 clang.
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
case ${FEO_SANITIZER:-} in
    "") flags=; set -- ;;
    address) flags="-g -fsanitize=address"; set -- +nightly -Zsanitizer=address ;;
    thread) flags="-g -fsanitize=thread" ;;
    *) echo "Use address or thread with FEO_SANITIZER" >&2; exit 2 ;;
esac

# Keep the reference out of the service table. Reach the Rust callback
# through its C registration record, just as the service dispatcher does.
"$cc" -mcpu="$cpu" -O2 $flags -Iengine/dm/host -Wall -Werror -Wno-unused-function \
    -x c -c - -o "$work/reference.o" <<'C'
#include "hle.h"
#undef SF_SERVICE
#define SF_SERVICE(svc, fn)
#include "hle_hid_sv.c"
extern const sf_service_ent feo_hid_service;
sf_answer hid_reference(void) { return hid_server_answer; }
sf_answer hid_native(void) { return !strcmp(feo_hid_service.name, "hid") ? feo_hid_service.answer : NULL; }
C

if [ "${FEO_SANITIZER:-}" = thread ]; then
    # TSan needs an instrumented standard library, including the mutexes.
    mkdir "$work/checks"
    cp native/hid_service.rs native/service.rs "$work/"
    cp native/checks/hid_service.rs "$work/checks/"
    cat > "$work/Cargo.toml" <<'TOML'
[package]
name = "hid_trial"
edition = "2024"
version = "0.1.0"
[[bin]]
name = "trials"
path = "checks/hid_service.rs"
[profile.dev]
panic = "abort"
opt-level = 1
TOML
    target=aarch64-apple-darwin
    export CARGO_TARGET_DIR="$work/target"
    export RUSTFLAGS="-Ctarget-cpu=$cpu -Zsanitizer=thread -Dwarnings"
    cargo +nightly rustc --manifest-path "$work/Cargo.toml" --offline -q --bin trials \
        -Zbuild-std=std,panic_abort --target "$target" -- -C "link-arg=$work/reference.o"
    check="$work/target/$target/debug/trials"
else
    check="$work/check"
    rustc "$@" --edition=2024 -Cpanic=abort -Ctarget-cpu="$cpu" -O -Dwarnings \
        native/checks/hid_service.rs -C "link-arg=$work/reference.o" -o "$check"
fi
"$check" 2>"$work/log" || { cat "$work/log" >&2; exit 1; }
for name in hid hid:ar; do
    test "$(grep -Fxc "[dm] [RED] $name: unimplemented command 99" "$work/log")" = 2
done
