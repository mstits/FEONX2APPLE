# Apple silicon porting checklist

The target is a Rust application and game host on Apple silicon macOS. The AppKit launcher is written in Rust. There is no Swift UI dependency. Keep the engine checkout separate and leave the patch queue intact. The installer prepares a disposable, pinned export.

## Measure what remains

The latest M4 Max inventory contains 64 C, 12 Objective-C, one C++ and four assembly objects. The 77 C-family units include partially ported files. Metal shaders and third-party codecs remain separate dependencies.

Run `./setup.sh` from this branch, then inspect the actual host with the package test.

```sh
cargo test --locked --release -p feo-install --test package -- --ignored --nocapture
```

The report lists first-party C, Objective-C, C++ and assembly objects by path. It checks the Rust object members of the archive and the final Mach-O image. This inventory excludes third-party libraries, generated source, Metal shaders, inline adapters and Python. A partially ported source still counts while its object is linked. The engine checkout is ignored by Git, so counting tracked file extensions understates the work.

## Replace a unit

1. Inspect the header, all callers, the registration tables and the existing upstream fixtures. Implement the ABI in `native/`. Avoid heap allocation, locks and logging in real-time callbacks. Keep the host's required calling conventions and symbol visibility.
2. Add synthetic differential fixtures to `native/checks/` and register them in `suite.sh`. Exercise the upstream checks, at least 200 varied inputs, invalid inputs, teardown, concurrency where relevant and sanitizer runs for unsafe paths. Keep hardware mocks separate from actual device tests.
3. Add the source and header digests to `installer/src/host.rs`, the retired object to `EXCLUDED` and public Rust entry points to `KERNELS` in `installer/src/ported.rs`. Check private symbols and section-based registrations separately. Remove any obsolete adapter code and duplicate sources in tests.
4. Finish edits to all installed sources before setup. `native/id.sh` includes every top-level Rust module in `native/`, even a draft. A change during compilation invalidates the build. Run the Mac checks from the README and inspect the linked inventory after each batch.

### Where to continue

The Rust implementation of `thread.c` owns TLS and gate stack setup. SDK worker startup in `hle_guestthread.c` remains separate. Account storage is Rust, while `hle_account.c` still implements the guest service. Haptics routing is Rust, while `haptics_apple.m` still controls the physical device. These are independent areas for further work.

Use `native/nv_bridge.rs` and `native/checks/nv_bridge.sh` as a reference for services registered in the Mach-O `__DATA,swforce` section. Include registration tables in `REGISTRATIONS` so the linker retains them. Verify all guest names, aliases and calling conventions on both ordinary and guarded stacks. The remaining renderer work includes `nvn_mtl.m`, the GL and Vulkan front ends and the C++ SPIR-V adapter.

## Game preparation

The Rust packer validates NUP input tables, applies update layers, decodes the selected files, stages the executable directory, builds and verifies filesystem images, writes the survey manifest and stages add-ons. Tests in `packer/tests/extract.rs` use synthetic containers. Run the following installed-driver checks as well.

```sh
base="$HOME/Library/Application Support/NX2AppleRust"
(
    cd "$base/runtime" &&
    "$base/python/bin/python3" -B -I dm/tools/tests/test_nsp_nup.py \
        Programs StandaloneCLI Main ExternalDlc Read Head ChildNames \
        TrailingToc Lz4b Survey SplitContainers ShiftedMeta Pack \
        ImageReuse.test_ctime_only_change_reuses_after_payload_verification \
        ImageReuse.test_extract_stage_reports_verified_reuse \
        Verify.test_clean_container_succeeds_and_writes_nothing \
        Verify.test_damaged_entries_are_all_reported_and_exit_one \
        Verify.test_missing_zstd_guard
)
```

The remaining Python work includes the top-level build driver, program and version selection, metadata and control data, extracted-folder preparation, profile inference, guest module rewriting, shader conversion and cache orchestration. Start with the selection logic used by `scripts/pack_nup.py` and its callers in `scripts/build_ipa_from_nsp.py`. Keep coverage for split inputs, sibling programs, standalone updates and malformed tables. Remove the interpreter dependency only after the normal Mac build can finish without importing or spawning Python.

Synthetic packaging and a GPU round trip do not establish title compatibility. Keep package contents, personal settings, hardware logs and save data out of Git.
