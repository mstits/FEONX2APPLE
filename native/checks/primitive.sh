#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
python3 -B - "$work" <<'PY'
import re, sys
from pathlib import Path
sys.path.insert(0, 'native')
import integrate_primitive as port
root = Path(sys.argv[1])
folder = Path("dm/gfx/nvn")
(root / folder).mkdir(parents=True)
for name in port.PINS:
    source = (Path("engine") / folder / name).read_text()
    (root / folder / name).write_text(source)
    # Give the original static functions external linkage for the C oracle.
    reference = re.sub(r"^static (inline )?", "", source, flags=re.M)
    (root / name).write_text(reference)
port.apply(root)
(root / 'reference.c').write_text('#include "nvn_geometry.h"\n')
PY
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O --crate-type=staticlib \
    native/primitive.rs -o "$work/primitive.a"
set --
for symbol in nvn_expand_primitive nvn_quad_strip_emit nvn_quad_strip_triangles nvn_geo_topology \
              nvn_geo_width nvn_geo_assemble nvn_geo_compact_map nvn_geo_capture_runs; do
    set -- "$@" "-D$symbol=ref_$symbol"
done
clang -O2 -Wall -Wextra -Werror -mcpu="$cpu" "$@" -c "$work/reference.c" -o "$work/ref.o"
clang -O2 -Wall -Wextra -Werror -mcpu="$cpu" -I"$work/dm/gfx/nvn" \
      native/checks/primitive.c "$work/ref.o" "$work/primitive.a" -o "$work/check"
"$work/check"
