#!/bin/sh
# Exercise the mapping layer in isolation. All bytes are synthetic data.
# No mapped code is called and no installed host is needed.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/loader_maps.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") ;;
    address) set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"$cc" -mcpu="$cpu" -O2 -Wall -Werror -Wno-unused-function -Iengine/dm/host \
    -c native/checks/loader_maps.c -o "$work/check.o"
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O -Dwarnings - \
    -Clink-arg="$work/check.o" -o "$work/check" <<'RS'
#[allow(dead_code)]
#[path = "native/profile.rs"]
mod profile;
include!(concat!(env!("PWD"), "/native/loader_abi.rs"));
#[path = "native/loader_maps.rs"]
mod maps;
unsafe extern "C" {
    #[link_name = "maps_install"]
    fn install_key_page(m: *mut Module);
    fn compare_mappings();
}
#[unsafe(no_mangle)]
unsafe extern "C" fn rust_begin(modules: *mut Module, n: i32) {
    unsafe {
        g_mod = modules;
        maps::jit_layout_init();
        maps::mod_span_init(n);
    }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn rust_image(m: *mut Module) {
    unsafe { maps::map_image(m, (*m).dir) }
}
#[unsafe(no_mangle)]
unsafe extern "C" fn rust_end(n: i32) {
    unsafe {
        for i in 0..n {
            maps::unmap_image(g_mod.add(i as usize));
        }
        maps::teardown_spans();
        free(g_mod.cast());
        g_mod = ptr::null_mut();
    }
}
fn main() { unsafe { compare_mappings() } }
RS
(
    cd "$work"
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin ./check
    env -i HOME="$work" TMPDIR="$work" PATH=/usr/bin:/bin DM_JIT_SERVE=. ./check
)
