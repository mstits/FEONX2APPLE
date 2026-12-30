#!/bin/sh
# Exercise the installed planner with a real Mac library and compiler.
set -eu
cd "$(dirname "$0")/../.."
base=${1:-"$HOME/Library/Application Support/NX2AppleRust"}
base=$(cd "$base" && pwd -P)
runtime=$(cd "$base/runtime" && pwd -P)
if [ "$(native/id.sh)" != "$(cat "$runtime/.feo-revision")" ]; then
    echo 'Install matching pipeline tools with ./setup.sh first.' >&2
    exit 1
fi
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
cd "$work"
arch=$("$runtime/dm/host/feo-compile" gpu-architecture)
cat > kernel.metal <<'METAL'
#include <metal_stdlib>
using namespace metal;
kernel void feo_add(device uint *dst [[buffer(0)]], uint id [[thread_position_in_grid]]) {
    dst[id] += id;
}
METAL
xcrun -sdk macosx metal -std=metal3.2 -mmacosx-version-min=26.6 -c kernel.metal -o kernel.air
xcrun -sdk macosx metallib kernel.air -o compute_b.metallib
echo '{"chain":"abcdef123456","entry":"feo_add","stage":"cs"}' > compute_b.json
HOME="$work" CFFIXED_USER_HOME="$work" "$base/python/bin/python3" -I -B - "$runtime" "$arch" <<'PY'
import sys
from pathlib import Path
runtime = Path(sys.argv[1])
sys.path.insert(0, str(runtime / 'scripts'))
import build_ipa_from_nsp as driver
root = Path.cwd()
assert driver.mac_gpu_arch(root, {}, root) == sys.argv[2]
assert not (root / 'tools').exists()
sys.path.insert(0, str(runtime / 'dm/gfx/tools'))
import pso_offline as p
computes, omitted = p.plan_compute(root, 'abcdef123456', ['compute_b'])
assert computes == [('compute_b', 'feo_add')] and not any(omitted.values()), (computes, omitted)
values = p.host_constants('macos', '26.6')
plan = p.script(root, [], computes, values)
p.write_script(root / 'reference.mtl4-json', plan)
p._feo_write_script(root / 'plan.mtl4-json', root, [], computes, values)
assert Path('plan.mtl4-json').read_bytes() == Path('reference.mtl4-json').read_bytes()
PY
xcrun -sdk macosx metal-tt -arch "$arch" -macos-version-min 26.6 plan.mtl4-json -o result.mtl4a
DM_PSO_ARCH_TRIM=1 "$base/python/bin/python3" -I -B - "$runtime" <<'PY'
import sys
from pathlib import Path
sys.path.insert(0, str(Path(sys.argv[1]) / 'dm/gfx/tools'))
import pso_offline as p
src, dst = Path('result.mtl4a'), Path('trimmed.mtl4a')
assert p.macho_offsets_ok(src)
assert p.trim_archive(src.resolve(), dst.resolve(), 'macos')
assert p.macho_offsets_ok(dst) and 0 < dst.stat().st_size <= src.stat().st_size
PY
echo "Metal compiler accepted the pipeline plan and Rust validated both archives for $arch"
