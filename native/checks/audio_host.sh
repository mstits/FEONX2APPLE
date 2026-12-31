#!/bin/sh
# The HAL, capture backend and guest event table are local to the fixture.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-audio-host.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
host=engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
# Call through swforce on both sides using the pin's types, names and reasons.
awk '/^HLE_FORCE\(/ {
    decl=$0
    while (decl !~ /\) *\{/) { if (getline <= 0) exit 1; decl=decl " " $0 }
    split(decl,fields,"\"")
    sub(/^HLE_FORCE\("[^"]+", *"[^"]+", */, "", decl)
    sub(/\) *\{.*/, "", decl)
    split(decl,parts,/, */)
    sub(/^[^,]+, *[^,]+, */, "", decl)
    printf "#define %s ((%s (*)(%s))lookup(\"%s\",\"%s\"))\n", parts[2], parts[1], decl, fields[2], fields[4]
}' "$host/hle_audio.c" > "$work/calls.h"
test "$(wc -l < "$work/calls.h")" -eq 80
{
    if [ -n "$san" ]; then
        echo '#![feature(sanitize)]'
        # Preserve the packed swforce table in the ASan build.
        sed '/^#\[unsafe(link_section.*__DATA,swforce"/i\
#[sanitize(address = "off")]
' native/audio_host.rs > "$work/audio_host.rs"
        cp native/audio_host_*.rs "$work/"
        printf '#[path = "%s/audio_host.rs"] mod audio_host;\n' "$work"
    else
        echo '#[path = "native/audio_host.rs"] mod audio_host;'
    fi
    echo '#[path = "native/force.rs"] mod force;'
    echo '#[path = "native/audio.rs"] mod audio;'
} | rustc "$@" --edition 2024 -O -Cpanic=abort -Ctarget-cpu="$cpu" -Dwarnings \
    --crate-type=staticlib -Ccodegen-units=1 - -o "$work/audio.a"
set -- $san
for side in reference rust; do
    if [ "$side" = rust ]; then
        if [ -n "$san" ]; then
            rt=$(rustc +nightly --print target-libdir)
            # The C fixture was checked above by Apple Clang ASan. Its
            # runtime ABI differs from the one required by nightly Rust.
            set -- "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
        fi
        set -- "$@" -DRUST "$work/audio.a" -Wl,-u,_FEO_AUDIO_HOST
    fi
    "$cc" -O2 -mcpu="$cpu" -Wall -Werror -Wno-unused-function -I"$work" -I"$host" \
        native/checks/audio_host.c "$@" -framework CoreFoundation -Wl,-dead_strip -o "$work/$side"
    nm -u "$work/$side" > "$work/imports"
    if grep -Eq '_(AudioObject|AudioUnit|AudioOutputUnit|AudioComponent|AudioFormat|dm_audio_input_)' "$work/imports"; then
        echo 'Unexpected audio import' >&2
        exit 1
    fi
    mkdir "$work/$side-dumps"
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" DM_AUDIO=0 DM_AUDIO_MUTE=1 \
        "$work/$side" "$work/$side-dumps/pcm" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out" || { diff -u "$work/reference.out" "$work/rust.out" | head -65; exit 1; }
test -s "$work/reference-dumps/pcm"
diff -rq "$work/reference-dumps" "$work/rust-dumps"
echo 'Audio host matched 80 registrations, 240 lifecycles per API, mock device changes, PCM callbacks and dumps'
