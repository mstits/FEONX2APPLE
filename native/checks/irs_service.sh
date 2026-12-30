#!/bin/sh
# Compare the Rust infrared service with the pinned implementation, using
# synthetic transfer handles. Neither service reads a physical sensor.
set -eu
cd "$(dirname "$0")/../.."
cpu=${FEO_CPU:-native}
# For sanitizers select Clang matching nightly Rust (for example LLVM 22).
cc=${CC:-clang}
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
case ${FEO_SANITIZER:-} in
    "") flags= ;;
    address|thread) flags="-g -fsanitize=$FEO_SANITIZER" ;;
    *) echo 'Use address or thread with FEO_SANITIZER' >&2; exit 2 ;;
esac

cat > "$work/reference.c" <<'C'
#include "hle.h"
#include <assert.h>
#undef SF_SERVICE
#define SF_SERVICE(svc, answer)
#define dm_irs_teardown reference_teardown
#include "hle_irs.c"

Result reference(sf_req *req) { return irs_answer(req); }
void reference_state(unsigned i, uint64_t *out) {
    out[0] = irs_cameras[i].function_level;
    out[1] = irs_cameras[i].firmware_check_pending;
    out[2] = irs_cameras[i].transfer.address;
    out[3] = irs_cameras[i].transfer.size;
}

uint32_t hle_new_readonly_shmem(const hle_readonly_shmem *memory) {
    assert(memory->size == 0x8000);
    assert(!memcmp(memory->bytes, irs_memory.bytes, memory->size));
    return 0x2001;
}
int hle_map_transfer_memory(hle_transfer_mapping *mapping, uint32_t h, uint64_t n, uint32_t perm) {
    if ((h != 0x2002 && h != 0x2003) || n != 0x13000 || perm) return 0;
    mapping->address = (uintptr_t)h << 20;
    mapping->size = n;
    return 1;
}
void hle_unmap_transfer_memory(hle_transfer_mapping *mapping) {
    *mapping = (hle_transfer_mapping){0};
}
C
"$cc" $flags -mcpu="$cpu" -O2 -Wall -Werror -Iengine/dm/host -c "$work/reference.c" -o "$work/ref.o"
if [ "${FEO_SANITIZER:-}" = thread ]; then
    # ThreadSanitizer requires matching instrumentation in std.
    cat > "$work/Cargo.toml" <<TOML
[package]
name = "irs_check"
edition = "2024"
version = "0.1.0"
[[bin]]
name = "trials"
path = "$PWD/native/checks/irs_service.rs"
[profile.dev]
panic = "abort"
opt-level = 1
TOML
    export CARGO_TARGET_DIR="$work/target"
    export RUSTFLAGS="-Ctarget-cpu=$cpu -Zsanitizer=thread -Dwarnings"
    target=aarch64-apple-darwin
    cargo +nightly rustc --manifest-path "$work/Cargo.toml" -q --offline --bin trials \
        -Zbuild-std=std,panic_abort --target "$target" -- -Clink-arg="$work/ref.o"
    trials="$work/target/$target/debug/trials"
else
    set --
    if [ "${FEO_SANITIZER:-}" = address ]; then set -- +nightly -Zsanitizer=address; fi
    rustc "$@" --edition=2024 -O -Cpanic=abort -Ctarget-cpu="$cpu" -Dwarnings \
        native/checks/irs_service.rs -Clink-arg="$work/ref.o" -o "$work/trials"
    trials="$work/trials"
fi
"$trials" 2>"$work/log" || { cat "$work/log" >&2; exit 1; }
test "$(grep -Fxc '[dm] [RED] irs: unimplemented command 999' "$work/log")" = 2
