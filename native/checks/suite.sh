#!/bin/sh
# Run serially so the CPU timing comparisons don't compete with other tests.
set -eu
cd "$(dirname "$0")/../.."
export FEO_CPU=${FEO_CPU:-native}
cargo build --release --locked -p feo-install --bin feo-install
for test in audio mixer dualsense mic input_stream game_profile account_users guest_thread nv_bridge sysprof memstat haptics msl_mount nvn_capture save_location session_events metal_library video mapping controls layout texture formats primitive pacing renderer; do
    "native/checks/$test.sh"
done
cargo test --release --locked -p feo-install --test archive -- --ignored --nocapture
