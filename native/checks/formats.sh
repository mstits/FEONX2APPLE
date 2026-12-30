#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
tex=engine/dm/gfx/tex
cpu=${FEO_CPU:-native}
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O --crate-type=staticlib \
    native/formats.rs -o "$work/formats.a"
clang -O2 -Dnvn_fmt_to_mtl=ref_nvn_fmt_to_mtl -c "$tex/nvn_fmt_mtl.c" -o "$work/ref.o"
for test in "$tex/tests/t_fmt_mtl.m" native/checks/formats.m; do
    clang -O2 -Wall -fobjc-arc -I"$tex" "$test" "$work/ref.o" "$work/formats.a" \
        -framework Metal -framework Foundation -o "$work/test"
    "$work/test"
done
python3 -B - "$work" <<'PY'
import sys
from pathlib import Path
sys.path.insert(0, 'native')
import integrate_formats as host
work = Path(sys.argv[1])
out = work / 'dm/gfx/nvn/nvn_mtl.m'
out.parent.mkdir(parents=True)
text = Path('engine/dm/gfx/nvn/nvn_mtl.m').read_text()
out.write_text(text)
host.apply(work)
(work/'original.h').write_text(text[text.index(host.FIRST):text.index(host.AFTER)])
(work/'replacement.h').write_text(host.DECLARATIONS)
PY
clang -mcpu="$cpu" -O2 -Wall -fobjc-arc -I"$tex" -I"$work" -I"$tex/../nvn/include" \
    native/checks/formats_rgb.m "$work/formats.a" -framework Metal -framework Foundation -o "$work/test"
"$work/test"
