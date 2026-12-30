#!/bin/sh
set -eu
cd "$(dirname "$0")"
test "$(uname -m)" = arm64
umask 077
cargo build --locked --release -p feo-install --bin feo-install
exec target/release/feo-install install "$HOME/Library/Application Support/NX2AppleRust"
