#!/bin/sh
# Check the Rust import table against the pin and run the host callbacks
# with a single codegen unit, matching the shipping Metal archive.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/vk-host.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
work=$(cd "$work" && pwd -P)
. native/checks/vk_host_common.sh

# Preserve every alias target, big-stack call and declaration position.
sed -En 's/^VK\((vk[^,]+),.*/direct!(\1),/p
         s/^VKB\((vk[^,]+),.*/big!(\1),/p
         s/^VK_ALIAS\((vk[^,]+), (vk[^)]+)\).*/direct!(\1,\2),/p' "$original" >"$work/pin"
awk '/^    (direct|big)!\(/ {
    row=$0
    while (row !~ /\),$/ && getline) row=row $0
    gsub(/[[:space:]]/,"",row)
    print row
}' native/vk_services.rs >"$work/rust"
cmp "$work/pin" "$work/rust"
test "$(wc -l <"$work/pin")" -eq 207

cp native/checks/vk_host_completion.rs "$work/vk_host/completion.rs"
printf '\n#[path = "completion.rs"] mod completion;\n' >>"$work/vk_host/queue.rs"
cat native/checks/vk_host.rs "$work/modules.rs" >"$work/check.rs"
rustc "$@" --edition=2024 --test -Dwarnings -O -Ctarget-cpu="$cpu" \
    -Ccodegen-units=1 --out-dir "$work" --emit=obj,link "$work/check.rs"
nm -u "$work/check.o" >"$work/undefined"
if grep -q '^_h_vk' "$work/undefined"; then
    echo 'An import refers to an undefined Vulkan implementation' >&2
    exit 1
fi
nm -gmU "$work/check.o" | grep -F '(__DATA,swhle) external _feo_vk_services'
"$work/check" --test-threads=1 snapshot_owns_all_metal_objects completion_publishes_queries_before_waking_waiters
