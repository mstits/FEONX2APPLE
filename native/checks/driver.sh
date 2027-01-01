#!/bin/sh
# Exercise the installed adapter with upstream synthetic files and profiles.
set -eu
cd "$(dirname "$0")/../.."
base=${1:-"$HOME/Library/Application Support/NX2AppleRust"}
base=$(cd "$base" && pwd -P)
runtime=$(cd "$base/runtime" && pwd -P)
if [ "$(native/id.sh)" != "$(cat "$runtime/.feo-revision")" ]; then
    echo 'Run ./setup.sh to install the matching driver first.' >&2
    exit 1
fi
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
export HOME="$work" CFFIXED_USER_HOME="$work"
# Read only the selected synthetic fixtures from the same immutable tree
# that setup verifies. All imports of production tools use the installed Mac
# runtime. The dump checks import test_nsp_nup from this temporary directory.
tree=$(sed -n 's/^const TREE: .*= "\([0-9a-f]*\)";$/\1/p' installer/src/export.rs)
test "${#tree}" = 40
# Removed extractor calls still have fail-if-called mocks. Allow mocks to
# install those absent names, and seed stale sidecars as plain fixture files.
for name in nsp_registered_update nsp_incremental nsp_scan nsp_existing_build \
            languages profile_guess nsp_alias nsp_dump nsp_nup; do
    file="test_$name.py"
    /usr/bin/git --no-replace-objects -C engine cat-file blob "$tree:dm/tools/tests/$file" >"$work/source"
    sed -e 's/^REPO = Path(__file__).resolve().parents\[3\]$/REPO = Path.cwd()/' \
        -e "s|REPO / 'dm/tools/tests'|Path(__file__).resolve().parent|g" \
        -e "s/mock.patch.object(nsp, 'PROD_KEYS', '')/mock.patch.object(nsp, 'PROD_KEYS', '', create=True)/g" \
        -e "s/mock.patch.object(nsp, 'find_nx_extract', side_effect=/mock.patch.object(nsp, 'find_nx_extract', create=True, side_effect=/g" \
        -e "s/mock.patch.object(nsp, 'find_nx_extract', return_value=/mock.patch.object(nsp, 'find_nx_extract', create=True, return_value=/g" \
        -e "s/mock.patch.object(nsp, 'extract', side_effect=/mock.patch.object(nsp, 'extract', create=True, side_effect=/g" \
        -e "s/mock.patch.object(nsp, 'package_reader', side_effect=/mock.patch.object(nsp, 'package_reader', create=True, side_effect=/g" \
        -e '/^            out = nsp\.extract_aoc(.*dlc_nsp/c\
            out = self.work / "aoc"\
            self._make_img(out / "1.img")\
            (self.work / "aoc.key").write_text("stale")
' \
        -e '/^        repo = self.*nx_extract.*mkdir/,/^            nsp\.extract_html(/c\
        (out / "html/html0").mkdir(parents=True)\
        (out / "html/html0/page.html").write_text("nsp page")\
        (out / "html.key").write_text("stale")
' \
        "$work/source" >"$work/$file"
    grep -q '^REPO = Path.cwd()$' "$work/$file"
done
cd "$runtime"
python="$base/python/bin/python3"
"$python" -B -I "$work/test_nsp_registered_update.py"
# The Rust split cache skips the package (null), hashes stale bytes
# ([null, null]), or hashes a hit ([note, digest]). Count both measured
# outcomes alongside the upstream Python spy on the newly installed package.
# Assert the actual cache trace and the precomputed digest passed to output.
# The loader fixture copies the chain into an isolated repo. Include its
# installed Rust bridge and ABI inputs so the probe can run there too.
sed -e '/^        real_pkg_key = nsp\.package_key$/a\
        real_plan, trace = nsp._driver_plan, []\
        def count_plan(stage, **facts):\
            nonlocal calls\
            result = real_plan(stage, **facts)\
            op = facts.get("op")\
            if stage == "fingerprint" and op in ("cache", "package", "output"):\
                self.assertEqual(facts["pkg"], self.pkg)\
                if op == "cache" and result is not None:\
                    calls += 1\
                    trace.append((op, (result[0] is not None, result[1])))\
                else:\
                    trace.append((op, facts["pkg_key"] if op == "output" else result))\
            return result\
        patch = mock.patch.object(nsp, "_driver_plan", count_plan)\
        patch.start()\
        self.addCleanup(patch.stop)
' \
    -e '/^            self\.assertEqual(calls, 4)$/a\
            self.assertEqual(trace, [\
                ("cache", None), ("package", k1), ("output", k1),\
                ("cache", (True, k1)),\
                ("cache", (False, None)), ("package", k1), ("output", k1),\
                ("cache", None)])
' \
    -e '/^        repo = self\.tmp .* loader = repo \/ nsp\.PROFILE_LOADER$/a\
        for dep in ("dm/gfx/tools/dmsh_abi.py", "dm/gfx/nvn/dmsh_abi.h", "dm/mac/libfeo_shader.dylib"):\
            (repo / dep).parent.mkdir(parents=True, exist_ok=True)\
            shutil.copyfile(REPO / dep, repo / dep)
' \
    "$work/test_nsp_incremental.py" >"$work/incremental_mac.py"
grep -q '^            self.assertEqual(trace, \[$' "$work/incremental_mac.py"
"$python" -B -I "$work/incremental_mac.py" \
    ProvisionalVersionSelection ProvisionalModules SplitShaders ShaderToolFiles \
    ShaderProfileKey StreamedFingerprints ExtractAocCleanup \
    CollectNrosDiscovery DlcOnlyShaders ComputeReaderAdditions
"$python" -B -I "$work/test_nsp_scan.py" Scan
"$python" -B -I "$work/test_nsp_existing_build.py" \
    ExistingBuild.test_detects_and_scans_versions_in_numeric_order \
    ExistingBuild.test_selects_the_requested_version_without_copying_it \
    ExistingBuild.test_rejects_invalid_missing_mixed_or_corrupt_sibling_build_folder \
    ExistingBuild.test_packages_take_precedence_over_extract_folder \
    ExistingBuild.test_refuses_a_different_work_folder_and_accepts_same_work_folder \
    ExistingBuild.test_main_asks_for_no_keys_and_skips_extraction
"$python" -B -I "$work/test_languages.py"
"$python" -B -I "$work/test_profile_guess.py"
# Three package-only alias cases simulate program extraction and its exit
# codes. The Mac folder and existing-build equivalents use build_inputs.rs.
"$python" -B -I "$work/test_nsp_alias.py" -k test_by_build -k test_derived_profile \
    -k test_the_titles -k test_a_title -k test_both_titles -k test_a_repeat_build \
    -k test_a_damaged_prewarm -k test_app_version
# The selected dump now goes to the Rust scheduler for measurement. Trace
# its real result as well as the original Python counter, which still catches
# a second walk in extract_dump. Probe one byte short and exactly enough.
sed -e '/^        real_tree_size, walked, stages = /a\
        selected = d / f"updates/{VER}/romfs"\
        size = real_tree_size(selected)[1]\
        real_plan = nsp._driver_plan\
        def count_plan(stage, **facts):\
            result = real_plan(stage, **facts)\
            if stage == "main" and facts.get("op") == "schedule":\
                self.assertEqual(facts["images"], [(f"v{VER}", str(selected))])\
                self.assertEqual(result, ["dump", {f"v{VER}": size}])\
                walked.extend(Path(path) for _, path in facts["images"])\
            elif stage == "extraction":\
                self.assertEqual(facts["sizes"], [size])\
            return result\
        patch = mock.patch.object(nsp, "_driver_plan", count_plan)\
        patch.start()\
        self.addCleanup(patch.stop)
' \
    -e "/'free_gb'/s|return_value=1\\.0)|return_value=6 + (size - 1) / 2**30)|" \
    -e "/'free_gb'/s|return_value=100\\.0)|return_value=6 + size / 2**30)|" \
    "$work/test_nsp_dump.py" >"$work/dump_mac.py"
"$python" -B -I "$work/dump_mac.py"
# The Rust packer owns the image cache and decoder. Their tests live in
# packer/tests/ and installer/tests/selection.rs, including Python without zstd.
# Run all six update label cases on mac-app. With no version in an
# update's control file or profile, Mac uses the update label, even if
# the base has a different version (upstream #953). Only the phone
# shell packaging test requires a script absent from the Mac export.
# Give Rust the actual 16 mock ID bytes that the Python test injects
# into build_id() so both implementations see the same ExeFS metadata.
# Check stale DLC replacement on NUP input without invoking another extractor.
sed -e "s/'--platform', 'ios'/'--platform', 'mac-app'/" \
    -e "s/('1.2.3', '?', META, label)/('1.1.1', '?', META, label)/" \
    -e "/^    def test_app_version_is_never_the_base_games_for_an_update/,/^    def test_ipa_settings_read_/s/write_bytes(b'main')/write_bytes(bytes(64) + bytes.fromhex('aa' * 16))/" \
    -e 's/^    def test_ipa_settings_read_/    def phone_only_settings_read_/' \
    -e '/^        work, logs, p = self.out(),.*dlc.nsp/,/^        self.assertEqual(.*from the NSP/c\
        work = self.out()\
        (work / "aoc").mkdir(parents=True)\
        (work / "aoc/1.img").write_bytes(b"stale")\
        (work / "aoc.key").write_text("stale")\
        fam = dict(dlc=[(t, None, k) for t, k in dlc.items()], nup=n)\
        aoc = nsp.extract_aoc(None, None, REPO, work, app, fam, work / "logs")\
        self.assertFalse((work / "aoc.key").exists())\
        self.assertIn("dlcfile", romfs_image.read_index(aoc / "1.img"))
' \
    "$work/test_nsp_nup.py" >"$work/nup_mac.py"
"$python" -B -I "$work/nup_mac.py" \
    Programs StandaloneCLI Main ExternalDlc Read Head ChildNames \
    TrailingToc Lz4b Survey SplitContainers ShiftedMeta Pack \
    ImageReuse.test_ctime_only_change_reuses_after_payload_verification \
    ImageReuse.test_extract_stage_reports_verified_reuse \
    Verify.test_clean_container_succeeds_and_writes_nothing \
    Verify.test_damaged_entries_are_all_reported_and_exit_one
