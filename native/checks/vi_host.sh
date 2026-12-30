#!/bin/sh
# Run the same display, presentation and HDR fixtures against each swforce table.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
host=$PWD/engine/dm/host
vi=$PWD/engine/dm/gfx/hle_vi.c
set --
feature=
section=
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san=-fsanitize=address
        set -- +nightly -Zsanitizer=address
        feature='#![feature(sanitize)]'
        section='#[sanitize(address = "off")]' ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

# Keep only the signatures, deriving typed function pointers from the pinned
# declarations. Resolve them by name, without relying on linker ordering.
awk '/^HLE_FORCE\(/ {
    while (!/\) \{/) { if ((getline nextline) <= 0) exit 1; $0=$0 nextline }
    sub(/\) \{.*/, ")"); print
}' "$vi" >"$work/services.h"
test "$(wc -l <"$work/services.h")" -eq 36
{
    cat <<'C'
#include "hle.h"
#include <assert.h>
void dm_vi_layer_size(int *, int *);
void dm_vi_layer_crop(int *);
void dm_vi_frame_queued(uint64_t, uint64_t, uint64_t, uint64_t);
void dm_vi_frame_ticket(uint64_t, uint64_t);
#undef HLE_FORCE
#define HLE_FORCE(symbol, reason, ret, fn, ...) ret (*fn)(__VA_ARGS__);
#include "services.h"
#undef HLE_FORCE
static void *resolve(const char *symbol, const char *reason) {
    unsigned long bytes;
    const hle_force_ent *table = (const void *)getsectiondata(DM_HOST_IMAGE, "__DATA", "swforce", &bytes);
    assert(table && bytes == 36 * sizeof(*table));
    for (unsigned i = 0; i < 36; ++i) {
        if (strcmp(table[i].name, symbol)) continue;
        assert(table[i].fn && !table[i].to && !strcmp(table[i].why, reason));
        return table[i].fn;
    }
    fprintf(stderr, "Missing display service %s\n", symbol);
    abort();
}
void bind_handlers(void) {
#define HLE_FORCE(symbol, reason, ret, fn, ...) fn = resolve(symbol, reason);
#include "services.h"
#undef HLE_FORCE
}
C
    # Reuse upstream stubs and assertions. Grow only the mock ticket and
    # GPU timelines for the additional 200 rounds following those assertions.
    sed -e '/^#include "..\/..\/gfx\/hle_vi.c"/d' -e 's/^int main(void)/int upstream(void)/' \
        -e 's/\[64\]/[4096]/g' -e 's/n < 64 ?/n < 4096 ?/' -e 's/f >= 64)/f >= 4096)/' \
        "$host/tests/t_vi_history.c"
    cat <<'C'
static uintptr_t guest_sp;
static unsigned switches;
int dm_guest_as_contains(uintptr_t p) {
    if (!guest_sp || p + 65536 < guest_sp || p > guest_sp + 65536) return 0;
    ++switches;
    return 1;
}
void display(unsigned pass, int w, int h, unsigned peak, const char *res) {
    guest_sp = (pass & 1) ? (uintptr_t)&pass : 0;
    g_disp_w = w; g_disp_h = h; g_ounce = (pass >> 1) & 1;
    g_opmode = (pass >> 2) & 1; g_vrr_avail = (pass >> 3) & 1;
    g_hdr_req = (pass >> 4) % 3; g_hdr_on = g_hdr_req == 2 && peak;
    g_hdr_peak = peak; g_vsync_hz = (pass >> 5) & 1 ? 60 : 120;
    if (res) assert(!setenv("DM_DISPLAY_RES", res, 1)); else assert(!unsetenv("DM_DISPLAY_RES"));
}
void sample(int out[5]) {
    out[0] = g_present_layer_calls; out[1] = g_present_layer_w; out[2] = g_present_layer_h;
    out[3] = g_vrr_rate; out[4] = g_ext_ticks;
}
void frame_clock(uint64_t frame, uint64_t done, uint64_t guest, uint64_t host) {
    assert(frame < 4096);
    g_count = g_in = frame; g_done = done; g_gns = guest; g_hns = host;
}
void frame_result(int gpu, uint64_t end, double shown) {
    assert(g_count > 0 && g_count < 4096);
    g_gd[g_count - 1] = gpu; g_gde[g_count - 1] = end; g_pt[g_count] = shown;
}
void check_switches(void) { assert(switches >= 100); }
C
} >"$work/probe.c"
for unit in "$host/hle_bigstack.c" "$work/probe.c" "$vi"; do
    name=$(basename "$unit" .c)
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -c "$unit" -o "$work/$name.o"
done

run() {
    label=$1
    shift
    rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
        native/checks/vi_host.rs -Clink-arg="$work/hle_bigstack.o" -Clink-arg="$work/probe.o" \
        -Clink-arg=-Wl,-dead_strip -o "$work/$label"
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin \
        "$work/$label" >"$work/$label.out" 2>"$work/$label.log" || {
        tail -20 "$work/$label.log" >&2; exit 1
    }
}
run reference "$@" -Clink-arg="$work/hle_vi.o"
# As in registration.h, suppress only ASan padding in the registration section.
awk -v section="$section" '/^#\[unsafe\(link_section/ { print section } { print }' \
    native/vi_host.rs > "$work/vi_host.rs"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/vi.a" <<RS
$feature
#[path="$PWD/native/force.rs"] mod force;
#[path="$work/vi_host.rs"] mod vi_host;
RS
run native "$@" -Clink-arg=-Wl,-u,_feo_vi_services -Clink-arg="$work/vi.a"
for stream in out log; do
    cmp "$work/reference.$stream" "$work/native.$stream"
done
echo 'VI display: 36 handlers, upstream assertions and 200 synthetic layer, HDR, VRR and frame history rounds matched'
