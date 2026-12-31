#!/bin/sh
# Both binaries use a synthetic clock, fake descriptor table and fabricated
# interface list. Never interpose on the process-wide Darwin runtime.
# For AddressSanitizer set CC to LLVM 22 clang and SDKROOT to the macOS SDK.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/net-backend.XXXXXXXX")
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
calls='getenv clock_gettime getifaddrs freeifaddrs if_nametoindex socket socketpair fcntl close shutdown bind connect disconnectx listen accept getsockname getpeername getsockopt setsockopt recv send recvfrom sendto recvmsg sendmsg poll kqueue kevent'
for name in $calls; do
    echo "#define $name(...) fixture_$name(__VA_ARGS__)"
done >"$work/mock.h"
awk -v calls="$calls" '
    BEGIN { n=split(calls,a); for (i=1;i<=n;i++) api[a[i]]=1 }
    /^unsafe extern "C" \{/ { ffi=1 }
    /^}/ { ffi=0 }
    ffi && $1=="fn" {
        name=$2
        sub(/\(.*/, "", name)
        if (name in api) {
            print "    #[link_name = \"fixture_" name "\"]"
            seen++
        }
    }
    { print }
    END { if (seen!=n) exit 1 }
' native/net_backend.rs >"$work/backend.rs"
rustc "$@" --edition=2024 -Dwarnings -O --crate-type=staticlib -Ctarget-cpu="$cpu" \
    -Cpanic=abort -Ccodegen-units=1 "$work/backend.rs" -o "$work/backend.a"
set --
if [ -n "$san" ]; then
    rt=$(rustc +nightly --print target-libdir)
    set -- -fno-sanitize-link-runtime "$rt/librustc-nightly_rt.asan.dylib" "-Wl,-rpath,$rt"
fi
for side in reference rust; do
    if [ "$side" = reference ]; then
        obj=-DREFERENCE
    else
        obj=$work/backend.a
    fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-unused-function \
        -I"$host" -I"$work" native/checks/net_backend.c "$obj" "$@" -Wl,-dead_strip -o "$work/$side"
    nm -u "$work/$side" >"$work/imports"
    if grep -E '_(socket(pair)?|getifaddrs|freeifaddrs|if_nametoindex|connect|disconnectx|bind|listen|accept|getsockname|getpeername|[gs]etsockopt|recv(from|msg)?|send(to|msg)?|shutdown|poll|kqueue|kevent)([$].*)?$' "$work/imports"; then
        echo 'Unexpected live network API' >&2
        exit 1
    fi
    "$work/$side" >"$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
echo 'BSD transport matched 256 LAN and 256 online mock sessions, plus error mapping and table limits'
