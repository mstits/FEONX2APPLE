#!/bin/sh
set -eu
cd "$(dirname "$0")/../.."
exec cargo test --release --locked -p feo-install --test formats -- --ignored --nocapture
