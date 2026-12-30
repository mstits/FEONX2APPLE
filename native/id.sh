#!/bin/sh
# The ID covers everything that changes the installed game host, excluding tests.
set -eu
cd "$(dirname "$0")"
export LC_ALL=C
manifest=$(/usr/bin/shasum -a 256 *.rs *.py engine-id id.sh)
printf '%s\n' "$manifest" | /usr/bin/shasum -a 256 | cut -c1-64
