#!/bin/sh
# Offscreen Metal equivalence through the registered GL/EGL entry points.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/gl-host.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
export FEO_MSL_TABLE="$PWD/native/checks/gl_host_table.rs"
unset DM_GL_LOG DM_GL_CAPTURE DM_GL_CAPTURE_COMPILER DM_GL_RENDERPROGS DM_GL_MISSES DM_GL_STUBS DM_MSL_DIR DM_ROMFS
"${CC:-clang}" -O2 -mcpu="$cpu" -Iengine/dm/host -Iengine/dm/gfx -Iengine/dm/gfx/nvn \
    -fobjc-arc -fblocks -c engine/dm/gfx/gl/hle_gl.m -o "$work/gl.o"
build(){
    name=$1
    shift
    rustc --edition 2024 --cfg feo_host_msl -O -Cpanic=abort -Ctarget-cpu="$cpu" \
        -Clink-arg=-Wl,-dead_strip -l framework=Foundation -Dwarnings \
        native/checks/gl_host.rs "$@" -o "$work/$name"
    if ! "$work/$name" >"$work/$name.out" 2>"$work/$name.log"; then
        tail -40 "$work/$name.log" >&2
        exit 1
    fi
}
build reference -Clink-arg="$work/gl.o"
build rust --cfg test -Clink-arg=-Wl,-u,_feo_gl_services
cmp "$work/reference.out" "$work/rust.out"
echo 'GL host matched 330 pinned registrations and 256 rendering rounds, then passed offscreen draw and texture checks'
