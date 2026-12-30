#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cpu=${FEO_CPU:-native}
python3 -B - "$tmp" <<'PY'
from pathlib import Path
import re
import sys
import shutil
sys.path.insert(0, 'native')
import integrate_pacing as pacing
root = Path(sys.argv[1])
nvn = root/'dm/gfx/nvn'
nvn.mkdir(parents=True)
baseline = []
for name in pacing.PINS:
    header = Path('engine/dm/gfx/nvn') / name
    shutil.copyfile(header, nvn/name)
    text = header.read_text()
    # Keep matching C types from the new header. Extract the original policy
    # bodies with distinct names so the oracle cannot call Rust by mistake.
    text = re.sub(r'(?s)typedef struct \{.*?\}\s*\w+;', '', text)
    text = re.sub(r'(?m)^#.*$', '', text)
    baseline.append(re.sub(r'\b(nvn_\w+)\(', r'ref_\1(', text))
(root/'reference.h').write_text('\n'.join(baseline))
pacing.apply(root)
try:
    pacing.apply(root)
except ValueError:
    pass
else:
    raise AssertionError('Modified header accepted')
tests=nvn.parent/'tests'
tests.mkdir()
for name in ('t_pace','t_link_latch','t_link_drain'):
    shutil.copyfile(Path('engine/dm/gfx/tests')/(name+'.c'), tests/(name+'.c'))
PY
rustc --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -O --crate-type=staticlib native/pacing.rs -o "$tmp/pacing.a"
for test in "$tmp"/dm/gfx/tests/*.c native/checks/pacing.c; do
    clang -mcpu="$cpu" -O2 -Wall -Werror -I"$tmp/dm/gfx/nvn" -I"$tmp" "$test" "$tmp/pacing.a" -o "$tmp/check"
    "$tmp/check"
done
