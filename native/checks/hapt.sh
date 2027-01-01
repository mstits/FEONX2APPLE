#!/bin/sh
# Run the guarded-call comparison with throwing constructors and ARC checks.
set -eu
exec "$(dirname "$0")/haptics_core.sh" faults
