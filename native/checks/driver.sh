#!/bin/sh
# Exercise the installed adapter with upstream synthetic files and profiles.
set -eu
cd "$(dirname "$0")/../.."
base=${1:-"$HOME/Library/Application Support/NX2AppleRust"}
base=$(cd "$base" && pwd -P)
if [ "$(native/id.sh)" != "$(cat "$base/runtime/.feo-revision")" ]; then
    echo 'Run ./setup.sh to install the matching driver first.' >&2
    exit 1
fi
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
export HOME="$work" CFFIXED_USER_HOME="$work"
cd "$base/runtime"
python="$base/python/bin/python3"
"$python" -B -I dm/tools/tests/test_nsp_registered_update.py
"$python" -B -I dm/tools/tests/test_nsp_incremental.py \
    ProvisionalVersionSelection ProvisionalModules SplitShaders ShaderToolFiles \
    ShaderProfileKey StreamedFingerprints ExtractAocCleanup
"$python" -B -I dm/tools/tests/test_nsp_alias.py
"$python" -B -I dm/tools/tests/test_nsp_dump.py
# The Rust packer owns the image cache and decoder. Their tests live in
# packer/tests/ and installer/tests/selection.rs, including Python without zstd.
"$python" -B -I dm/tools/tests/test_nsp_nup.py \
    Programs StandaloneCLI Main ExternalDlc Read Head ChildNames \
    TrailingToc Lz4b Survey SplitContainers ShiftedMeta Pack \
    ImageReuse.test_ctime_only_change_reuses_after_payload_verification \
    ImageReuse.test_extract_stage_reports_verified_reuse \
    Verify.test_clean_container_succeeds_and_writes_nothing \
    Verify.test_damaged_entries_are_all_reported_and_exit_one
