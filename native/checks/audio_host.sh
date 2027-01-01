#!/bin/sh
# The HAL, capture backend and guest event table are local to the fixture.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/feo-audio-host.XXXXXXXX")
trap 'rm -r "$work"' EXIT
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
    n=split(decl,parts,/, */)
    printf "service!(%s, c\"%s\", c\"%s\", [%s]", parts[2], fields[2], fields[4], parts[1]
    for (i=3; i<=n; i++) {
        if (!match(parts[i], /[a-zA-Z_][a-zA-Z0-9_]*$/)) exit 1
        printf ", %s: [%s]", substr(parts[i],RSTART), substr(parts[i],1,RSTART-1)
    }
    print ");"
}' "$host/hle_audio.c" > "$work/calls.rs"
test "$(wc -l < "$work/calls.rs")" -eq 80
export FEO_AUDIO_CALLS="$work/calls.rs"
"$cc" -O2 -mcpu="$cpu" -Wall -Werror -Wno-unused-function $san -I"$host" \
    -DDM_LOG_IMPL -DDM_ARM32_IMPL -c "$host/hle_audio.c" -o "$work/pin.o"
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
for side in reference rust; do
    if [ "$side" = rust ]; then
        set -- "$@" --cfg feo_audio_rust -Clink-arg="$work/audio.a" -Clink-arg=-Wl,-u,_FEO_AUDIO_HOST
    else
        set -- -Clink-arg="$work/pin.o"
        if [ -n "$san" ]; then
            # Apple Clang and nightly use distinct ASan runtimes. Keep
            # Apple's runtime on the pin, instrument the Rust client with
            # the Rust host below. Upstream LLVM can instrument both here.
            if "$cc" --version | grep -q 'Apple clang'; then
                rt=$("$cc" --print-resource-dir)/lib/darwin
                set -- "$@" -Clink-arg="$rt/libclang_rt.asan_osx_dynamic.dylib" -Clink-arg="-Wl,-rpath,$rt"
            else
                set -- +nightly -Zsanitizer=address "$@"
            fi
        fi
    fi
    rustc "$@" --edition 2024 -O -Cpanic=abort -Ctarget-cpu="$cpu" -Dwarnings \
        native/checks/audio_host.rs -l framework=CoreFoundation -Clink-arg=-Wl,-dead_strip -o "$work/$side"
    set --
    if [ -n "$san" ]; then set -- +nightly -Zsanitizer=address; fi
    nm -u "$work/$side" > "$work/imports"
    if grep -Eq '_(AudioObject|AudioUnit|AudioOutputUnit|AudioComponent|AudioFormat|dm_audio_input_)' "$work/imports"; then
        echo 'Unexpected audio import' >&2
        exit 1
    fi
    mkdir "$work/$side-dumps"
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" DM_AUDIO=0 DM_AUDIO_MUTE=1 \
        "$work/$side" "$work/$side-dumps/pcm" > "$work/$side.out"
    test "$(wc -l < "$work/$side.out")" -eq 2641
    test -s "$work/$side-dumps/pcm.renders"
done
cmp "$work/reference.out" "$work/rust.out" || { diff -u "$work/reference.out" "$work/rust.out" | head -65; exit 1; }
test -s "$work/reference-dumps/pcm"
diff -rq "$work/reference-dumps" "$work/rust-dumps"
echo 'Audio host matched 80 registrations, 240 lifecycles per API, mock device changes, PCM callbacks and dumps'
