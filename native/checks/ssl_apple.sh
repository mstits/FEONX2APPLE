#!/bin/sh
# Offline service ABI only. Both implementations use the same fake descriptors
# and deterministic readiness events. No network, credentials or trust work.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/ssl.XXXXXX")
trap 'rm -rf "$work"' EXIT
host=$PWD/engine/dm/host
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' >"$FEO_MSL_TABLE"
# Redirect only the Darwin calls. Do not interpose on process-wide libc.
sed -E 's/^    fn (getsockopt|getpeername|close|poll|recv|send|SSLCreateContext)\(/    #[link_name = "fixture_\1"]\
    fn \1(/' native/ssl_apple.rs >"$work/backend.rs"
test "$(grep -c '#\[link_name = "fixture_' "$work/backend.rs")" = 7
rustc "$@" --edition=2024 --cfg feo_host_msl -Dwarnings -O \
    --crate-type=staticlib -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 - -o "$work/backend.a" <<RS
#[path="native/metal_library.rs"] mod metal_library;
#[path="$work/backend.rs"] mod ssl_apple;
RS
for side in reference rust; do
    if [ "$side" = reference ]; then
        set -- -DREFERENCE
    else
        set -- "$work/backend.a"
    fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-deprecated-declarations \
        -fobjc-arc -I"$host" native/checks/ssl_apple.m "$@" \
        -framework Foundation -framework CoreFoundation -framework Security \
        -Wl,-dead_strip -o "$work/$side"
    "$work/$side" >"$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'Apple SSL service matched 256 offline mock sessions, including registry limits, options, buffers, poll and teardown'
