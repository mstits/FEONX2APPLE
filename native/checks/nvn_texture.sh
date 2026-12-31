#!/bin/sh
# Compare the full texture API to the pinned NVN interface and layout code.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/nvn_texture.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
pkg=engine/dm/gfx/nvn

# Extract complete function definitions, including the private query helpers,
# without building any Metal, virtual memory or guest runtime implementation.
awk '
    /^#define (TB|TX|CTX|VW)\(/ || /^#define ONCE_LOG\(/ || /^static uint64_t g_layout_logged;/ {
        print; next
    }
    /^NVN(_NOPROTO)?\(nvnTexture(Builder|View|Get|Compare|SetDebugLabel)/ {
        ++entries; body = 1
    }
    /^static (void|int|size_t|unsigned|ptrdiff_t) (log_layout|sparse_layout|tex_bytes_elsewhere|zcull_size|tex_swz|view_offset)\(/ {
        body = 1
    }
    body { print; if (/^}/ || /^[a-zA-Z].*[{].*[}]/) body = 0 }
    END { if (body || entries != 79) exit 1 }
' "$pkg/hle_nvn.c" > "$work/reference.inc"

set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address,undefined; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    --crate-type=staticlib native/checks/nvn_texture.rs -o "$work/texture.a"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -Wno-missing-field-initializers \
    -I"$work" -I"$pkg" -I"$pkg/include" -Iengine/dm/host \
    native/checks/nvn_texture.c "$work/texture.a" -o "$work/check"
"$work/check"
