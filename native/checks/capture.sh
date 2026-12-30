#!/bin/sh
# Share the Rust audio library build and sanitizer flags with the output tests.
exec "$(dirname "$0")/audio.sh" capture
