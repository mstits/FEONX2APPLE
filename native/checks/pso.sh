#!/bin/sh
# Check the installed Mac PSO driver with synthetic libraries. The upstream
# fixtures replace the compiler and host with temporary-file producers.
set -eu
cd "$(dirname "$0")/../.."
base=${1:-"$HOME/Library/Application Support/NX2AppleRust"}
base=$(cd "$base" && pwd -P)
runtime=$(cd "$base/runtime" && pwd -P)
if [ "$(native/id.sh)" != "$(cat "$runtime/.feo-revision")" ]; then
    echo 'Run ./setup.sh to install the matching pipeline tools first.' >&2
    exit 1
fi
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
work=$(cd "$work" && pwd -P)
# Load the fixture from the exact tree verified by the Mac installer.
tree=$(sed -n 's/^const TREE: .*= "\([0-9a-f]*\)";$/\1/p' installer/src/export.rs)
test "${#tree}" = 40
/usr/bin/git --no-replace-objects -C engine cat-file blob "$tree:dm/tools/tests/test_pso_offline.py" >"$work/source"
# Drop the old C trimmer bootstrap. The test archives are dummy bytes, so
# leave them whole. The separate archive comparison checks real trim logic.
# Supply the Mac platform and minimum OS to the two generic build helpers.
# Rust builds the script directly. Vary one declared function constant in
# place of the upstream script mock and verify that only its value changes.
# Rust now checks the merged bytes directly. Replace the obsolete Python
# validator mock with the fixture's wrapped Mach-O section on a successful
# metal-pack output. Require the offset diagnostic and publication cleanup.
sed -e 's/^REPO = Path(__file__).resolve().parents\[3\]$/REPO = Path.cwd()/' \
    -e '/^def setUpModule():/,/^$/d' \
    -e "s/^        args = \\['--game',/        args = ['--platform', 'macos', '--os-min', '27.0', '--game',/" \
    -e '/^    def test_pipeline_entry_and_descriptor_changes_rebuild(self):$/a\
        (self.lib / "f_b.metallib").write_bytes(metallib([("main0", ("dm_border_off",))]))' \
    -e '/^        original = po\.script$/,/^        with mock\.patch\.object(po, .script., changed):$/c\
        script = self.work / "bases.mtl4-json"\
        expected = json.loads(script.read_bytes())\
        spec, = expected["function_descriptors"]["specialized_function_descriptors"]\
        constant, = spec["constant_values"]\
        self.assertIs(constant["value"]["data"], True)\
        constant["value"]["data"] = False\
        changed = dict(po.HOST_CONSTANTS, dm_border_off=(po.abi.BORDER_FC, False))\
        with mock.patch.object(po, "host_constants", return_value=changed):' \
    -e '/^    def test_pipeline_entry_and_descriptor_changes_rebuild(self):$/,/^$/ {
        /^            self.assertEqual(len(self.calls), 3)$/a\
            self.assertEqual(json.loads(script.read_bytes()), expected)
    }' \
    -e '/mock\.patch\.object(po, .macho_offsets_ok., return_value=False)/c\
        def wrapped_merge(cmd, **kw):\
            result = runner(cmd, **kw)\
            if "metal-pack" in cmd:\
                self.assertEqual(result.returncode, 0)\
                dst = Path(cmd[cmd.index("-o") + 1])\
                self.assertGreater(dst.stat().st_size, 0)\
                dst.write_bytes(self._fake_macho(2000, 1000, wrapped=True))\
                self.assertFalse(po.macho_offsets_ok(dst))\
            return result\
        with mock.patch.object(self, "fake_run", wrapped_merge), mock.patch.object(po, "plan", return_value=(bases, [], {})), self.assertRaisesRegex(SystemExit, "exceeded 32-bit archive offset limits"):' \
    "$work/source" >"$work/pso_mac.py"
grep -q '^        def wrapped_merge(cmd, \*\*kw):$' "$work/pso_mac.py"
test "$(grep -Fc 'self.assertEqual(json.loads(script.read_bytes()), expected)' "$work/pso_mac.py")" = 2
grep -q '^REPO = Path.cwd()$' "$work/pso_mac.py"
cd "$runtime"
# Restrict PATH to the empty workspace. The only external executable the
# tests need is the Rust packer, which the driver addresses by absolute path.
env -i PATH="$work" HOME="$work" CFFIXED_USER_HOME="$work" TMPDIR="$work" \
    DM_PSO_ARCH_TRIM=0 "$base/python/bin/python3" -I -B "$work/pso_mac.py" \
    Pairs Compute SparseOffFallback \
    Functions.test_function_list_and_constants \
    Plan.test_bases_rest_and_left_out \
    Plan.test_fragment_early_depth_keeps_both_pipeline_bases \
    Plan.test_vertex_entry_is_the_name_the_reflection_gives_the_library \
    Plan.test_a_pulling_library_with_names_of_its_own \
    Plan.test_border_constant_is_specialized_as_the_host_does \
    Plan.test_sb_fits_specialized_once_per_pair_and_kernel \
    Plan.test_a_specialized_function_after_the_first_has_a_library_of_its_own \
    Plan.test_script \
    LocalScratch.test_single_and_warm_reuse_create_no_scratch_on_cache_hit \
    LocalScratch.test_batched_compile_and_merge_run_locally_and_persist_batches_incrementally \
    LocalScratch.test_a_local_work_folder_stays_as_it_is \
    LocalScratch.test_loose_msl_folder_on_slow_fs_copies_libraries \
    LocalScratch.test_publish_across_volumes_and_cleanup_on_error \
    LocalScratch.test_low_space_fallback_warns_once_and_runs_on_work \
    Build.test_macos_takes_this_macs_major_version \
    Build.test_macos_without_prewarm_host_clears_stale_prewarm \
    Build.test_a_library_folder_is_read_each_run \
    Build.test_a_changed_image_with_preserved_size_and_mtime_is_read_again \
    Build.test_metadata_only_changes_reuse_but_refresh_runtime_lists \
    Build.test_pipeline_entry_and_descriptor_changes_rebuild \
    Build.test_stale_reflection_cannot_reuse_archive \
    Build.test_depth_override_and_bad_key \
    Build.test_profile_archives_match_observed_depth \
    Build.test_library_content_invalidates_archive \
    Build.test_constant_only_pairs_are_left_to_device \
    Build.test_no_pairs_builds_nothing \
    Build.test_cover_only_pairs_skip_bases_and_keep_compute \
    Build.test_pairs_all_left_out_is_an_error \
    Build.test_base_jobs_default_caps_by_cpu_and_memory \
    Build.test_groups_of_bases_compile_in_parallel_and_merge_in_order \
    Build.test_parallel_base_failures_keep_group_order_in_rest_pairs \
    Build.test_batch_failure_preserves_completed_work_and_publishes_nothing \
    Build.test_merge_failure_never_publishes_partial_archive \
    Build.test_parts_of \
    Build.test_a_failed_part_merge_publishes_no_file \
    Build.test_groups_of_a_longer_list_are_removed \
    Build.test_compute_pipelines_alone_make_an_archive \
    Build.test_render_and_compute_batches_report_separate_counts_atomically \
    Build.test_only_changed_batch_is_recompiled \
    Prewarm.test_rows \
    Prewarm.test_prewarm_key_matches_streaming_encoder \
    Prewarm.test_prewarm_insert_preserves_full_batches \
    Prewarm.test_prewarm_cached_binary_uses_current_host_keys \
    Prewarm.test_partial_prewarm_does_not_rehash_valid_members_on_unchanged_repeat \
    Prewarm.test_partial_prewarm_rechecks_inputs_and_compacts_sparse_archives \
    Prewarm.test_partial_prewarm_rejects_incomplete_or_unverifiable_archives \
    Prewarm.test_partial_prewarm_discards_damaged_member_index \
    Prewarm.test_partial_prewarm_does_not_project_across_gpus \
    Prewarm.test_prewarm_removal_keeps_last_full_batch \
    Prewarm.test_shader_change_recompiles_only_affected_batch \
    Prewarm.test_macos_prewarm_compiles_via_cached_metal_tt_and_adds_other_gpus \
    Prewarm.test_macos_prewarm_only_bundle \
    Prewarm.test_macos_other_gpu_prewarm_failure_keeps_working_gpu_files
