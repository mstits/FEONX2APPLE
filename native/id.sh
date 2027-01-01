#!/bin/sh
# The ID covers everything that changes the installed game host, excluding tests.
set -eu
cd "$(dirname "$0")"
export LC_ALL=C
manifest=$(/usr/bin/shasum -a 256 haptics_guard.m vk_spirv.cpp engine-id id.sh ../installer/build.rs ../shader/Cargo.toml ../translator/Cargo.toml ../src/jobs/nup.rs ../src/jobs/components.rs ../packer/Cargo.toml ../tools/src/queue.rs ../tools/src/generate.rs ../tools/src/sync.rs Cargo.toml ../installer/Cargo.toml ../runner/Cargo.toml ../Cargo.lock ../Cargo.toml)
# Include nested modules and generated data tables. Readdir order differs
# between filesystems, so sort the checksums with their relative paths.
inputs() {
    find . ../installer/src ../runner/src ../shader/src ../packer/src ../translator/src \
        \( -path './checks' -o -name '.?*' \) -prune -o "$@"
}
links=$(inputs -type l -print)
if [ -n "$links" ]; then
    echo 'Unexpected symlink in runtime inputs' >&2
    exit 1
fi
sources=$(inputs -type f \( -name '*.rs' -o -path '../translator/src/*' \) -exec /usr/bin/shasum -a 256 {} +)
sorted=$(printf '%s\n' "$sources" | sort)
printf '%s\n' "$manifest" "$sorted" | /usr/bin/shasum -a 256 | cut -c1-64
