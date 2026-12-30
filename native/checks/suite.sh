#!/bin/sh
# Run serially so the CPU timing comparisons don't compete with other tests.
set -eu
cd "$(dirname "$0")/../.."
export FEO_CPU=${FEO_CPU:-native}
for test in audio capture mapping archive; do
    python3 -IB "native/checks/$test.py"
done
for test in layout texture formats primitive pacing; do
    "native/checks/$test.sh"
done
