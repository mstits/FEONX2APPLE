#!/bin/sh
# The ID covers everything that changes the installed game host, excluding tests.
set -eu
cd "$(dirname "$0")"
export LC_ALL=C
manifest=$(/usr/bin/shasum -a 256 *.rs haptics_guard.m vk_spirv.cpp engine-id id.sh ../installer/build.rs ../installer/src/*.rs ../installer/src/bin/*.rs ../installer/src/bin/compile/*.rs ../packer/src/*.rs ../shader/src/*.rs ../shader/Cargo.toml ../translator/src/*.rs ../translator/Cargo.toml ../translator/packages.lock.json ../src/jobs/nup.rs ../src/jobs/components.rs ../packer/Cargo.toml ../tools/src/queue.rs ../tools/src/generate.rs ../tools/src/sync.rs ../runner/src/*.rs Cargo.toml ../installer/Cargo.toml ../runner/Cargo.toml ../Cargo.lock ../Cargo.toml)
printf '%s\n' "$manifest" | /usr/bin/shasum -a 256 | cut -c1-64
