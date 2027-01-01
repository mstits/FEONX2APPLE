# FEONX2APPLE for Apple silicon

FEONX2APPLE is a macOS-only fork of [NX2Apple](https://github.com/LNPANDY/NX2Apple). [@mstits](https://github.com/mstits) is the sole maintainer of this fork. The project retains its upstream history and [credits](NOTICE).

The goal is to turn a local, unencrypted package or extracted folder into a playable Mac app with a Rust launcher, build tools and game host on Apple silicon.

**The launcher and game runner are Rust today. Preparing a new game still requires Python.** The Mac build contains no Swift source.

On an M4 Max, the maintainer built a game from a local NUP, launched it through Play and reported 60 FPS on the [PR #18 build](https://github.com/mstits/FEONX2APPLE/pull/18). That observation covers one game and one build. There is no frame-time trace or before-and-after comparison. Newer host changes have separate tests described under [Verification](#verification).

## What changed in this fork

The [starting tree](https://github.com/mstits/FEONX2APPLE/tree/8d13f1071af87a2a6fd60fc5b91427953b451b43) tracked 1,015 Swift files and 189 Python files across several platforms. This tree tracks zero of either. We dropped the other platforms, replaced the desktop UI with Rust calling AppKit directly, and moved repository tools and Mac app packaging into Rust. Some upstream features, including cloud sync and the pregame settings window, are absent.

Setup still fetches a pinned copy of [nxnative](https://github.com/seedds/nxnative) into a separate checkout. The installer verifies it, builds a private working copy and links our Rust implementations in place of the upstream ones. That separate build explains why GitHub's language chart can't tell you how much of the host has moved to Rust.

The Mac build no longer ships the LibHac-based `nx_extract` program. The Rust packer handles unencrypted NUP v1 files and extracted folders, including filesystem surveys and image reuse. It does not implement LibHac as a general library. The [shader translator](translator/src) now links Rust into Ryujinx. Its remaining C# code compiles to native arm64 during setup. SPIRV-Cross and native codecs remain separate dependencies.

The M4 Max package check covers **2,547 Rust functions** and **41 registration tables** in the linked host, up from 2,223 functions in [PR #22](https://github.com/mstits/FEONX2APPLE/pull/22). The build omits 94 upstream C and Objective-C files. **Eight first-party C-family units** and four assembly objects still link. The eight files shrank from 58,127 to 53,103 lines. All 5,024 lines of net reduction came from the Metal backend, now at 39,027 lines of Objective-C. A partially ported file counts until its object disappears from the host. See the [remaining files](MIGRATION.md#measure-what-remains).

Rust loads guest modules, schedules guest threads and handles system calls, files, saves, networking, audio and input. In graphics, Rust handles all **591 implemented NVN operations**, including frame presentation and virtual memory mapping. Rust also handles all **193 Vulkan guest handlers**, with 14 aliases preserved. The host still has 15 empty entries and 137 unimplemented names. The Rust backend scans draw lists, tracks texture residency, prepares pipeline descriptors, handles deferred clears and plans tiled writes. Objective-C still handles much of the Metal encoding and resource ownership. Rust handles Mac window setup, file selection, controller prompts, preferences, display changes, the Metal HUD and the FPS overlay. Cocoa runs the event loop.

The Mac build no longer prepares iOS or iPadOS apps, creates mobile Xcode projects or checks for the iPhone SDK. The only file installed under `dm/ios/` is `tools/ios_metal.py`. Mac shader tools import it and its contents contribute to the shader version.

The installed translator now contains **27,085 C# lines across 194 files**, down from 36,463 lines in PR #22. Rust handles more Maxwell and Ampere instruction decoding and emission, memory access planning, graph simplification and SPIR-V generation. Removing unused decoder helpers and grammar entries also reduced the count. C# still owns the graph objects and some translation passes. Setup still requires .NET.

The [Mac-only cleanup](https://github.com/mstits/FEONX2APPLE/pull/3) reduced the installed runtime from 381 MB to 251 MB on M4 Max. The 273 installed Python files now total **84,578 lines**, down from 88,806 in PR #22. Rust took over more of shader archive decoding, Vulkan geometry conversion, ray-tracing preparation and stage scheduling. The installed Python build driver is down to 4,194 lines from 6,388 at the engine pin. The Python environment, engine checkout and game data live separately.

The [Metal pass benchmark](native/README.md#metal-render-pass-scan) reproduces the draw-list workload that took 11% longer in PR #22. It compares the updated Rust scanner with two previous releases and the pinned engine across ten workloads. These timings cover CPU work before command submission.

On M4 Max, [collecting affected sparse texture tiles](native/README.md#m4-max-metal-and-texture-measurements) took 7.63 µs in Rust against 38.19 µs in the pinned renderer. Sampling one repeated 512×512 texture was 1.64× faster than in PR #20. Both measure CPU work. A separate Metal device check transferred 4,288,302 texels across six packed formats and matched the expected bytes on every readback.

[Indirect draw planning](native/README.md#indirect-draw-planning) took 11.84 ms in Rust and 30.79 ms in the pinned renderer for 1,024 synthetic range builds on M4 Max. Rust completed the CPU work faster in all 200 pairs. This test excludes GPU rendering.

On the same Mac, [writing a pipeline lookup index](native/README.md#mac-build-operations) for 32,768 render bases fell from 183 ms to 45 ms in isolated synthetic tests. In the installed release, [writing 200 Metal compiler plans](native/README.md#metal-compiler-plans-and-archive-reuse) took 4.23 seconds against 7.72 seconds in Python. Small jobs can take longer because of process startup. We have no paired timing for a complete game build.

In [200 paired folder builds](native/README.md#building-folder-images) on M4 Max, the new packer cut median image preparation time by 14.8%. Large directories of small files benefited most. The benchmark checks every output byte against the previous build.

[NEON restart scans](native/README.md#primitive-restart-scans) speed up indexed drawing when the input has long runs between restart markers. Short runs benefit less. The densest geometry case was about 5% slower on one compiler.

The [ARM64 stack frame planner](native/README.md#guest-rewrite-measurements) ran 4.38× faster on the M4 Max across 256 paired synthetic inputs. The [Rust Vulkan shader worker](native/README.md#native-translator-measurements) prepared ordinary modules 7.64× faster than Python and material modules 9.96× faster in paired tests. These measurements exclude full shader translation and game rendering.

Across [200 synthetic module loads](native/README.md#guest-rewrite-measurements), direct decoding into the rewriter's buffer took 290 ms in Rust and 529 ms in Python. Compressed modules benefited most. Uncompressed modules were slower in Rust once library startup was included. In a separate 200-trial test with a mock translator, shader dispatch took 2.78 seconds in Rust and 3.49 seconds with the original scheduler. The test excludes shader compilation.

In [200 existing-build surveys](native/README.md#existing-build-surveys), Rust took 2.04 seconds against 2.96 seconds for Python. At 1,024 files the median fell from 30.67 ms to 9.23 ms. At eight files it rose from 1.20 ms to 9.33 ms.

We compare Rust replacements with the pinned implementation using synthetic inputs, then check the signed app, Metal device and audio output on a Mac. See [migration status](#migration-status) for the component breakdown and [the porting checklist](MIGRATION.md) to reproduce the counts.

### How a build works

1. The Rust launcher checks the input and starts a separate build process.
2. Rust plans the build, checks the toolchain, selects the version, language and profile, and decides which modules and shaders can be reused. It stages filesystem images, schedules each step and prepares the Mac app or host launch. A single Rust scheduling pass now advances through consecutive stages until it needs a callback. Python still supplies live package objects, some file readers, worker threads and process launches.
3. Rust reads executable segments, plans memory layout and stack frames, scans ARM64 instructions and records changes. The Python rewriter still resolves symbols, relocates code and emits patches. For shaders, Rust decodes graphics headers, builds Maxwell and Ampere tables, analyzes control flow, simplifies expressions and emits part of the SPIR-V instruction stream. Ryujinx still uses C# to build graph objects, emit some instructions and apply optimizations. SPIRV-Cross converts SPIR-V to Metal source. Rust handles reflection, shader facts, SPIR-V arithmetic rewriting, Vulkan module preparation, live shader requests and Metal pipeline planning. Python still runs compiler callbacks and coordinates workers.
4. The app starts through the Rust runner. The runner validates its profile and save location, then hands control to the native host. The packaged app contains no Python interpreter or scripts.

## Build on a Mac

The launcher requires macOS 14 or newer. Building and running the current game host requires macOS 26.6 or newer. Install current stable Rust, Xcode with the Metal toolchain, Python 3.14, glslang and zstd. Building the shader translator also requires the Arm64 .NET SDK on your `PATH`.

Setup links Rust into the pinned Ryujinx translator and compiles its remaining C# code ahead of time for `osx-arm64`. The project targets .NET 10. We tested SDK 11.0.101. Setup restores dependencies from NuGet.org in locked mode using [the package lockfile](translator/packages.lock.json). The resulting translator runs without a separate .NET installation.

Check the SDK and run setup from the repository root.

```sh
git config core.hooksPath .githooks
dotnet --version
./setup.sh
./package.sh
open dist/FEONX2APPLE.app
```

Setup needs network access for the pinned engine and build dependencies. It builds the game host and runner in a private folder, verifies the required symbols and switches the runtime link after validation. A matching installation is reused. The launcher and runner select the Apple M4 CPU target on M4 Max. Other Apple silicon machines use the M1 target. Build locally for each target Mac.

To play an existing trusted nxnative app, only the packaging step is needed. It creates a local ad hoc signed launcher. The app never runs setup on its own.

### Run a GPU check without a game

After setup, run this test from the checkout. It generates 200 Maxwell and 200 Ampere compute programs, compares the installed translator with the pinned version, then sends the translated code through SPIRV-Cross and Metal. It reads the results back from the GPU and checks that writes stayed inside the expected range.

```sh
MTL_DEBUG_LAYER=1 cargo test --locked --release -p feo-install --test ryu_metal -- --ignored --nocapture
```

On M4 Max, all 400 kernels ran and 67,330 words matched the expected values. This exercises compute shaders. Game rendering, input and timing still need separate verification.

To test the texture path, run the following command. It compares packed Vulkan formats with the pinned renderer, moves the data through private Metal textures and checks the readback and padding.

```sh
MTL_DEBUG_LAYER=1 MTL_SHADER_VALIDATION=1 native/checks/vk_metal.sh
```

## Build and play

1. Choose **Build from NUP or Folder** and select a trusted game you own. Select a complete, unencrypted NUP v1 file, a folder containing a single NUP, or an extracted game folder. Extracted games need nonempty `exefs/main` and `exefs/main.npdm` files plus a `romfs/` directory, directly or under `base/`. The launcher has no encrypted package or key import workflow.
2. **Precompile Metal pipelines** asks the engine to prepare supported pipeline archives ahead of time. Results depend on the game and GPU.
3. Build status shows elapsed time, the active stage and any reported step percentage. The stage count can grow as the driver discovers work. **Open Games** shows timestamped build folders and their private logs. Cancellation signals the build process group and allows two seconds for cleanup before stopping remaining processes. Partial files stay on disk.
4. Choose **Play** and select the built app. The status distinguishes signature verification from launch. macOS can accept a request before the game window appears. Quit a running game before changing mute or Metal HUD options. **Refresh** reads the default CoreAudio output and GPU. The displayed buffer time covers one buffer. Total output latency also depends on the device and game.

New game apps launch directly. The Rust runner reads previously saved settings and respects launch overrides. It validates the profile and module list, checks the save volume and locks the title while playing. It uses local saves on writable APFS volumes, follows an existing save-location record and leaves the data in place. An explicit `DM_SAVE` override applies only to launches that supply it. An unavailable recorded volume, ambiguous save folders or enabled cloud sync can block launch to protect existing progress. The old pregame settings window, online prewarm updates and uploads are absent. Rebuild old game apps to use the new runner and host.

Builds, the cache and the installed host live under `~/Library/Application Support/NX2AppleRust/`. Default saves remain under `~/Library/Application Support/nxnative/<title ID>/`. Game logs live under `~/Library/Logs/nxnative/`. Keep logs, game files, keys and extracted content private.

### Check a package without launching a build

```sh
dist/FEONX2APPLE.app/Contents/MacOS/feonx2apple --check-input "/path/to/game.nup"
```

The Rust reader checks the header, table of contents, SHA-256 of the table, package records, file extents, directory links and path components. It accepts front and trailing tables up to 512 MiB. It reads no payloads. This check cannot establish whether a package is complete enough to play, whether its content is trustworthy or whether the host supports the title.

During extraction the Rust packer rechecks the selected table and verifies the length and SHA-256 of each file it decodes. It supports raw, Zstandard and LZ4B storage, applies layered changes and deletions, and stages the new ExeFS directory and RomFS images separately. Each successful replacement is atomic. It can reuse an unchanged local image or verify the existing files when a cache record is missing.

## Migration status

See [the porting checklist](MIGRATION.md) for how to reproduce the inventory from the linked executable and test another replacement.

| Component | Current implementation |
| --- | --- |
| Desktop launcher | Rust with AppKit, Metal and CoreAudio framework bindings |
| Game runner | Rust settings, profile validation, local saves, microphone consent, overlays, logging and process replacement |
| Host services | Rust import lookup, service dispatch, guest clocks, object tracking, shutdown, account registry and session handling, per-user saves, guest and SDK worker threads, thread-local storage, gate and worker stacks, guarded host callbacks, time services, SDK initialization, error dialogs and libc imports |
| Guest interfaces | Rust graphics driver registration, friends and offline responses, Bluetooth, HID and infrared service requests, module reports, network and TLS requests, JIT service calls, execution probes and crash diagnostics |
| Applets | Rust keyboard conversion and sessions, local album storage, profile records and offline WebKit sessions, including navigation, resource loading, input and snapshots. AppKit presents the UI. |
| Installer | Rust export of verified Git objects, host integration, cache checks, compilation, validation and atomic publication |
| Graphics | Rust display and layer services, shader version checks, guest GLSLC callbacks, Metal library loading and device cache, embedded shader image access, GPU command capture, Metal 3 and 4 texture dispatch, compiler cache management, texture layout, Metal formats, transfers, upload planning, RGB conversion, shader cache trimming, geometry expansion, render target validation, depth clears, sampler border correction, GPU address maps, write tracking, replay cache lookups, writable texture hashes, texture pool updates, GPU scheduling, frame pacing, Metal pass planning, vertex conversion, GPU clock policy, presentation history, GL pixel transfers, EGL contexts, query objects, Vulkan dispatch, NVN state and object ownership, and virtual memory range tracking |
| Shader translation | Rust header decoding, Maxwell and Ampere lookup table generation and instruction lowering, basic blocks and structured control flow, texture queries, instruction feature scans, control-flow and register analysis, constant folding, branch elimination, SSA merge analysis, structured operand types, attribute linking, scalar and atomic SPIR-V operations, vertex linking, transform feedback, geometry classification, single-lane subgroup rewriting, compute shader selection, resource reflection, double precision detection, vertex counter lowering, SPIR-V type and opcode tables, binary serialization, control-flow decoding, bindless access, memory barriers, function matching, SPIR-V field declarations and execution modes |
| Audio and video | Rust audio renderer, movie scheduling and demultiplexing, Opus and video decoder interfaces, voice mixing, routing, resampling, CoreAudio input and output backends, capture stream lifecycle, queue processing, DualSense USB microphone setup and YUV conversion |
| Controls and data | Rust motion fusion, dead zones, keyboard and controller mapping, controller slots, discovery and device transports, Switch 2 Bluetooth transport, Core Haptics and HID output, touch and gesture tracking, game profile loading, coordinated save access, process and GPU diagnostics, session events, NUP program and layer selection, verification, control metadata, manifests, extraction and DLC image publication |
| Build tools | Rust engine sync and patch queue, Git hooks, tree exports, host Metal compiler driver, guest bridge generation, Mac profile and launcher settings generation, profile derivation, module inventories, build stage selection and progress, ARM stack frame planning, shader job grouping, Metal library reuse, archive planning, build fingerprints, version and metadata selection, extracted-folder discovery, surveys, executable staging, flat and layered filesystem images, prewarm list merging, shader cache keys and selection, profile registration and alias indexing, toolchain checks, capture file scans, game app assembly and code signing |
| Remaining work | Python workers, metadata readers, executable rewriting and shader tools. C# graph objects, remaining instruction emitters, optimizer and SPIR-V handlers. Remaining AppKit and graphics code, guest cheat service, assembly and Metal shaders. |

The Rust code calls macOS frameworks directly. The engine still uses a foreign function interface and unsafe code. The host contains unimplemented graphics calls. A passing test suite cannot establish support for a particular title.

## Trust boundaries

Use trusted local inputs, tools and apps. Building can execute third-party tools and game code. The launcher checks installed component digests before building and verifies the selected bundle's executable and signature before opening it. The launcher and engine run outside the App Sandbox. Local integrity checks cannot protect against an attacker who can replace the software and its markers. Ad hoc signatures do not identify a publisher. This build has no Developer ID signature or notarization.

## Verification

```sh
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
cargo test --locked -p feo-tools -- --ignored
./tools/feo check
./package.sh
dist/FEONX2APPLE.app/Contents/MacOS/feonx2apple --smoke-test
```

After setup, run these additional checks on a Mac with Metal and a default audio output.

```sh
cargo test --locked -p feonx2apple -- --include-ignored
cargo test --locked --release -p feo-install --test package --test runner --test selection --test dump_image --test versions --test shader_keys -- --ignored --nocapture
cargo test --locked -p feo-install --bin feo-install -- --include-ignored
cargo test --locked -p feo-ryu -- --include-ignored
cargo test --locked --release -p feo-install --test build_inputs --test build_reuse --test build_scheduler --test build_space --test profile_programs -- --ignored --nocapture
cargo test --locked --release -p feo-install --test module_load --test module_unwind --test guest_registers --test guest_order --test changed_runs --test rewrite_plan --test rewrite_pipeline -- --ignored --nocapture
cargo test --locked --release -p feo-install --test build_plan --test metal_jobs --test module_info --test cache -- --ignored --nocapture
cargo test --locked --release -p feo-install --test driver_modules --test driver_lib --test driver_progress --test driver_build --test frame_plan -- --ignored --nocapture
cargo test --locked --release -p feo-install --test driver_main --test driver_cli --test driver_app --test driver_stages --test driver_romfs --test driver_split -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_fetch --test shader_finish --test shader_reflect --test pso_compiler -- --ignored --nocapture
cargo test --locked --release -p feo-install --test pso_records --test pso_build --test shader_groups --test job_plan -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_alpha --test shader_atomic --test shader_geometry --test shader_logic --test shader_vin --test shader_wide --test shader_batch --test shader_chain -- --ignored --nocapture
cargo test --locked --release -p feo-install --test mac_inputs --test clear_storage --test image_reuse --test container_inventory -- --ignored --nocapture
cargo test --locked --release -p feo-install --test mac_export --test mac_driver --test profile_guess --test profile_writer --test languages -- --ignored --nocapture
cargo test --locked --release -p feo-install --test derive --test existing_build --test fingerprints --test mac_manifest --test module_plan --test nacp_meta --test obsolete --test seen_shaders --test shader_cache --test shader_rows -- --ignored --nocapture
cargo test --locked --release -p feo-install --test ryu_translator --test ryu_spv_generator --test ryu_header --test ryu_resources --test ryu_decode --test ryu_vertex -- --ignored --nocapture
cargo test --locked --release -p feo-install --test driver_chain --test driver_external --test driver_fingerprint --test driver_layers --test driver_measurements -- --ignored --nocapture
cargo test --locked --release -p feo-install --test driver_regions --test driver_reports --test driver_survey --test dump_pack --test nup -- --ignored --nocapture
cargo test --locked --release -p feo-install --test pso_export --test pso_index --test pso_libs --test pso_warm --test pso_worker -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_build --test shader_dryrun --test shader_entry --test shader_extent --test shader_facts -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_meshstage --test shader_metalwa --test shader_pools --test shader_pull --test shader_rewrite -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_side --test shader_storage --test shader_wrap -- --ignored --nocapture
cargo test --locked --release -p feo-install --test ryu_spv_half --test pso_config --test shader_vk_containers --test shader_vk_geom --test shader_vk_gro -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_vk_layout --test shader_vk_viewport --test shader_cache_stage --test shader_compile_stages -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_fragment --test shader_guards --test shader_loops --test shader_mesh_output -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_rt --test shader_rt_build --test shader_rt_compile -- --ignored --nocapture
cargo test --locked --release -p feo-install --test split_aplib --test split_archives --test split_effects --test split_loose --test split_lzx --test split_networks -- --ignored --nocapture
cargo test --locked --release -p feo-install --test split_nvn --test split_programs --test split_rdhs --test split_snows --test split_snvn -- --ignored --nocapture
cargo test --locked --release -p feo-install --test driver_addons --test driver_capture --test driver_formats --test driver_mods --test driver_nvn -- --ignored --nocapture
cargo test --locked --release -p feo-install --test driver_selection --test driver_siblings --test driver_ue --test msl_trailer -- --ignored --nocapture
cargo test --locked --release -p feo-install --test pso_digest --test pso_prebuild --test pso_targets --test pso_tools -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_abi --test shader_ampere --test shader_compiler --test shader_discard --test shader_inputs -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_ios --test shader_live --test shader_mesh --test shader_mtlcache --test shader_pch -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_pvm --test shader_split --test shader_tess --test shader_vk -- --ignored --nocapture
native/checks/spirv.sh
cargo test --locked --release -p feo-install --test feedback --test ryu_geometry --test tool_probe --test profile_lookup --test capture_plan --test pso_batch -- --ignored --nocapture
native/checks/host.sh
native/checks/vk_metal.sh
native/checks/nvn_owner.sh --metal
native/checks/driver.sh
cargo test --locked --release -p feo-install --test pso_pairs --test pso_planner --test pso_identity --test pso_keys --test pso_archive -- --ignored --nocapture
native/checks/pso.sh
native/checks/metal_archive.sh
native/checks/suite.sh
```

The host checks use the actual Metal device and a silent CoreAudio recovery test. The package and runner tests use temporary synthetic apps. The Rust comparison programs link against reference objects compiled from the pinned engine. See [the measurement notes](native/README.md) for scope and reproducible commands.

### What runs during a build

Setup compiles one version of the host for the selected Mac, including the Metal libraries. On M4 Max, setup can build the runtime tools and the shader translator concurrently. It waits for both before generating the shader version and compiling the host. The Rust packer validates that host and the profile compiler before staging a game. Repeated builds reuse an unchanged executable. The launcher settings come from the primary program's resolved profile, control data and the capabilities detected across its programs. Profile changes do not require compiling the host again.

The packer clones files on APFS where supported and falls back to copying on other volumes. It signs up to four independent resource bundles at once and verifies the entire app before replacement. It checks the title ID before replacing an existing app. A failed cache write restores the previous bundle. The tests include 200 warm requests, secondary program changes, damage to packaged data, contention for the build lock and rollback after signing.
