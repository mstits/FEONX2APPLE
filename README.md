# FEONX2APPLE for Apple silicon

FEONX2APPLE is a macOS-only fork of [NX2Apple](https://github.com/LNPANDY/NX2Apple). [@mstits](https://github.com/mstits) is the sole maintainer of this fork. The project retains its upstream history and [credits](NOTICE).

The goal is to turn a local, unencrypted package or extracted folder into a playable Mac app with a Rust launcher, build tools and game host on Apple silicon.

**The launcher, game runner and Maxwell/Ampere shader translator run in Rust.** The installed Mac runtime contains no Swift or C# source. Preparing a new game still requires Python.

On an M4 Max, the maintainer built a game from a local NUP, launched it through Play and reported 60 FPS on the [PR #18 build](https://github.com/mstits/FEONX2APPLE/pull/18). [Local measurements](#local-build-and-playback) cover build time, frame pacing and how the host used upscaling. They cover one game. The [offscreen GPU checks](#verification) exercise the newer host separately.

## What changed in this fork

The [starting tree](https://github.com/mstits/FEONX2APPLE/tree/8d13f1071af87a2a6fd60fc5b91427953b451b43) tracked 1,015 Swift files, 189 Python files and no Rust files across several platforms. The fork now tracks no Swift or Python files. We dropped the other platforms, replaced the desktop UI with Rust calling AppKit directly, and moved repository tools and Mac app packaging into Rust. Some upstream features, including cloud sync and the pregame settings window, are absent.

Setup still fetches a pinned copy of [nxnative](https://github.com/seedds/nxnative) into a separate checkout. The installer verifies it, builds a private working copy and links our Rust implementations in place of the upstream ones. That separate build explains why GitHub's language chart can't tell you how much of the host has moved to Rust.

The Mac build no longer ships the LibHac-based `nx_extract` program. The Rust packer handles unencrypted NUP v1 files and extracted folders, including filesystem surveys and image reuse. It does not implement LibHac as a general library. The Mac shader translator is a Rust port of the Ryujinx pipeline. SPIRV-Cross and native codecs remain separate dependencies.

### How much has moved to Rust?

At the [first Mac host checkpoint](https://github.com/mstits/FEONX2APPLE/tree/927afecaefbb55b6ea99e6ce6666d25c6a5e0878), the fork tracked 40,476 lines of Rust and checked 147 linked Rust functions. The current tree tracks **673,302 lines of Rust in 1,654 files**, including 120,029 lines under test, check and benchmark directories. Those physical line counts include comments, blank lines and embedded source. The installed package test checks **3,246 Rust functions and 43 registration tables** in the linked host.

The table measures the Mac build produced by setup. It excludes the separate engine checkout. The Metal row is part of the C-family total.

| Mac build | [PR #23](https://github.com/mstits/FEONX2APPLE/pull/23) | [PR #26](https://github.com/mstits/FEONX2APPLE/pull/26) | Current |
| --- | ---: | ---: | ---: |
| First-party C-family files linked | 8 | 5 | 5 |
| Lines in those files | 53,103 | 24,457 | **23,989** |
| Metal driver Objective-C lines | 39,027 | 18,317 | **17,838** |
| Staged Python lines | 84,578 | 81,900 | **81,695** |
| Staged C# lines | 27,085 | 0 | **0** |

Since PR #23, Rust has replaced the Mac window, OpenGL and Vulkan Objective-C files. Linked Objective-C is down **61.9%** across the host. The [remaining five files](MIGRATION.md#measure-what-remains) include the Metal driver and an 87-line Core Haptics guard. Four assembly objects also link. Rust handles all 591 implemented NVN operations and 193 Vulkan guest handlers. The NVN table has 15 empty entries and 137 unimplemented names.

### Latest Metal and build changes

- **Metal recording and replay.** Rust tracks the submit thread, chooses visibility buffers, records counters, handles the final draw commands and orders MetalFX work. The GPU profiler hands a frame’s label buffer to its completion handler and sizes the next allocation from the previous sample. The build treats Metal driver warnings as errors.
- **Resources and presentation.** Rust manages sparse texture placement, upload reuse, shader scratch storage, pipeline warmup, binding invalidation, texture capture and renderer reset. Objective-C still handles parts of encoder setup, object ownership, display callbacks and shared state.
- **Shader archives.** [Rust readers](shader/src/split_resources.rs) now handle IDCL, RES v5 and multipart Tiger archives. Rust also chooses RES patches and orders shader jobs within each part. This removes 205 lines across four installed Python modules. All 720 synthetic archive comparisons matched the reference. Python still handles file access, some decompression callbacks and build coordination. The main build driver contains 4,194 Python lines.
- **Save tests.** The [filesystem tests](native/README.md#host-and-metal-comparisons) now link the Rust save modules and pass all 425 checks without the previous duplicate-symbol warnings.
- **Shader translation.** Setup builds [`dmsh_xlate`](translator/src) in Rust. The previous 194 C# files, the .NET build step and the upstream translator executable are absent from the Mac runtime. The separate engine checkout retains the reference binary for comparing shader behavior, reflection and GPU output.

The Mac build no longer prepares iOS or iPadOS apps, creates mobile Xcode projects or checks for the iPhone SDK. The only file installed under `dm/ios/` is `tools/ios_metal.py`. Mac shader tools import it and its contents contribute to the shader version.

### M4 Max performance

**The new profiler handoff** used 13.7% to 23.9% less median CPU time than PR #26 across ten sample sizes on Rust 1.95. Each size had 200 measurements per implementation. This measures CPU work while profiling is enabled. [The test](native/README.md#gpu-profiler-labels) checks the results of both versions, including delayed completion.

The table separates measurements by workload and baseline. It reports medians unless marked as totals. The synthetic tests do not establish a game FPS increase or a full build speedup.

| Workload | Baseline | Rust | What was timed |
| --- | ---: | ---: | --- |
| [Profile 2,048 encoder labels](native/README.md#gpu-profiler-labels) | PR #26 7.707 µs | 6.165 µs | Record labels and complete one frame |
| [Scan 128 clipped draws](native/README.md#metal-render-pass-scan) | PR #25 738.48 ns | 659.09 ns | CPU time per scan |
| [Collect affected sparse tiles](native/README.md#m4-max-metal-and-texture-measurements) | Pinned renderer 38.19 µs | 7.63 µs | CPU time per query |
| [Plan indirect draws](native/README.md#indirect-draw-planning) | Pinned renderer 30.79 ms | 11.84 ms | 1,024 range builds |
| [Translate 12 shaders](native/README.md#native-translator-measurements) | Pinned translator 9.549 ms | 3.677 ms | Process startup and translation |
| [Translate 192 shaders](native/README.md#native-translator-measurements) | Pinned translator 53.405 ms | 32.619 ms | Process startup and translation |
| [Write 200 compiler plans](native/README.md#metal-compiler-plans-and-archive-reuse) | Python 7.72 s | 4.23 s | Total for 256–1,024 descriptors per plan |
| [Index 32,768 render bases](native/README.md#mac-build-operations) | Python 183.26 ms | 44.64 ms | Write the lookup index |
| [Index 16 render bases](native/README.md#mac-build-operations) | Python 0.41 ms | 3.46 ms | Same operation, including startup |
| [Survey 1,024 files](native/README.md#existing-build-surveys) | Python 30.67 ms | 9.23 ms | Check for a reusable build |
| [Survey eight files](native/README.md#existing-build-surveys) | Python 1.20 ms | 9.33 ms | Same check, including startup |

During the host suite, median 1080p conversion to padded RGBA fell from 3,102.92 to 486.17 µs per frame. Converting to padded NV12 took 40.46 µs in C and 40.96 µs in Rust. The 48 kHz service mixer fell from 11.80 to 5.02 µs per frame. Each comparison used 200 alternating pairs. The [guest heap test](native/README.md#av1-and-guest-heap-measurements) was nearly even at 58.67 µs in C and 59.00 µs in Rust for 2,304 allocation and free pairs.

**Where time still goes.** Starting a helper costs more than the work it saves on some small inputs. [NEON restart scans](native/README.md#primitive-restart-scans) benefited longer runs between markers, while one compiler was about 5% slower on the densest geometry case. [Folder image preparation](native/README.md#building-folder-images) took 14.8% less median time in 200 byte-checked pairs. The [host measurements](native/README.md) cover audio, video conversion, shader workers, memory queries and build planning.

**Hardware checks.** With Metal API validation enabled, the M4 Max allocated 256 sparse textures and passed 256 package reuse checks, 256 upload and readback submissions, and 1,024 crop checks. All 400 translated Maxwell and Ampere programs matched reference GPU output and metadata. [These checks](native/README.md#metal-changes-since-pr-26) use synthetic data and offscreen resources. See [verification](#verification) for commands and [migration status](#migration-status) for the component breakdown.

### Local build and playback

**The same local NUP took 26 min 48 s less to build on the M4 Max** with the [PR #27 host and tools](https://github.com/mstits/FEONX2APPLE/pull/27). The table uses the first and last build log timestamps. The launcher finished its separate signature check at 44 min 56 s on the rebuild.

| Build time (minutes and seconds) | Earlier run | PR #27 | Less time |
| --- | ---: | ---: | ---: |
| Prepare 42,847 shaders | 41:30 | 19:50 | 52.2% |
| Build the Metal pipeline archive | 24:40 | 20:26 | 17.2% |
| Assemble and sign the game app | 2:37 | 2:17 | 12.7% |
| **Whole build including other stages** | **71:33** | **44:45** | **37.5%** |

Each column represents one run. Both used pipeline precompilation, reported zero shader cache hits and left no pipelines out of 91,490 prewarm rows. The rebuild started with an empty title cache. The Metal compiler reused 1,620 libraries in the earlier run and 1,627 in the rebuild. Background work and compiler reuse differed, so the comparison cannot isolate the effect of the Rust ports. Shaders and the archive still accounted for 90% of the new build time.

**Output and storage.** The driver reported 34.8 GB for the earlier game app and 34.9 GB for the rebuild, including game data. The new arm64 runner was 569 KiB and the host executable was 15.6 MiB. We have no earlier executable sizes for comparison. The rebuild left 55.6 GiB of temporary files in the title cache. The app passed strict signature verification again after that cache was removed.

**Playback.** Both builds held the 60 FPS cap in all eight 300-frame windows covering frames 301–2,700. The rebuild ran after the title cache was removed. The host took 1.61 s longer to prepare pipelines before the first frame. Both runs used 16 workers. This timing excludes macOS app verification.

| M4 Max measurement | Earlier run | PR #27 |
| --- | ---: | ---: |
| Pipeline preparation at launch | 39.23 s | 40.84 s |
| Longest of the first 299 frame intervals | 217.66 ms | 160.38 ms |
| FPS in each subsequent window | 60.0 | 60.0 |
| Median frame interval per window | 16.66–16.70 ms | 16.68–16.73 ms |
| 95th percentile frame interval per window | 17.44–17.58 ms | 17.44–17.65 ms |
| Longest interval across those windows | 19.65 ms | 18.96 ms |
| Median time from enqueue to screen per window | 81.7–82.1 ms | 81.7–81.8 ms |

These are short samples from the same game at the same frame cap. The scenes were not controlled. We measured no FPS gain. The last row measures presentation delay after the game submits a frame. It excludes controller input time.

**A hitch on the next launch.** With local runtime data available, pipeline preparation took 0.06 s. Of the 19 windows from frame 301 through 6,000, 18 averaged 59.6–60.2 FPS. Frames 2,101–2,400 averaged **33.3 FPS**. The longest interval was **1,113 ms**. The next window returned to 60.0 FPS. The submission thread spent 3,014 ms on pipelines during the slow window. Direct archive lookups across threads took 2,295 ms in total. These counters can overlap. They suggest where to profile next. Developer tests were running concurrently.

Over the longer session, 70 of 77 consecutive 300-frame windows reached at least 59 FPS. The median was 60.0 FPS. Including stalls, the estimated rate was **57.9 FPS** across 23,100 frames. This estimate divides the frame count by the summed durations inferred from the rounded window rates. Seven windows contained an interval above 100 ms. A 60 FPS counter can hide short pauses.

**Upscaling.** The first two runs enabled MetalFX but reported bilinear presentation in the sampled windows. The next launch confirmed MetalFX presentation. Median GPU time for the presentation command buffer ranged from 0.595 to 0.971 ms across ten groups of 600 presents. The host also tried replacing individual game shaders and kept the originals for unsupported resource layouts. A quality or frame rate comparison still needs matched captures with scaling on and off.

**Sharing results.** Share the commit, Mac model, display settings, cache policy and aggregate timings. Keep generated game apps private. They contain the game itself. The launcher is separate and signed locally. Build it on the target Mac. Cross-Mac game app compatibility has not been tested.

### How a build works

1. The Rust launcher checks the input and starts a separate build process.
2. Rust plans the build, checks the toolchain, selects the version, language and profile, and decides which modules and shaders can be reused. It stages filesystem images, schedules each step and prepares the Mac app or host launch. A single Rust scheduling pass now advances through consecutive stages until it needs a callback. Python still supplies live package objects, some file readers, worker threads and process launches.
3. Rust reads executable segments, plans memory layout and stack frames, scans ARM64 instructions and records changes. The Python rewriter still resolves symbols, relocates code and emits patches. For shaders, Rust decodes Maxwell and Ampere instructions, builds and optimizes the program graph, allocates resources and emits SPIR-V. SPIRV-Cross converts SPIR-V to Metal source. Rust handles reflection, shader facts, SPIR-V arithmetic rewriting, Vulkan module preparation, live shader requests and Metal pipeline planning. Python still runs compiler callbacks and coordinates workers.
4. The app starts through the Rust runner. The runner validates its profile and save location, then hands control to the native host. The packaged app contains no Python interpreter or scripts.

## Build on a Mac

The launcher requires macOS 14 or newer. Building and running the current game host requires macOS 26.6 or newer. Install current stable Rust, Xcode with the Metal toolchain, Python 3.14, glslang and zstd.

The Rust build uses [Cargo.lock](Cargo.lock). Setup fingerprints the complete translator source tree and verifies the resulting arm64 executable and shader lock before publishing the runtime. Rebuild cached shaders after a change to the translation chain.

Run setup from the repository root.

```sh
git config core.hooksPath .githooks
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

1. Choose build options first. **Precompile Metal pipelines** prepares supported pipeline archives ahead of time. **Keep build cache for reuse** is off by default. Enable it to keep extracted files, shaders and pipeline data between builds. A single game's cache can occupy tens of gigabytes.
2. Choose **Build from NUP or Folder** and select a trusted game you own. Select a complete, unencrypted NUP v1 file, a folder containing a single NUP, or an extracted game folder. Extracted games need nonempty `exefs/main` and `exefs/main.npdm` files plus a `romfs/` directory, directly or under `base/`. The launcher has no encrypted package or key import workflow.
3. The launcher acknowledges the selection, changes the button to **Building…** and shows elapsed time, stage and any reported step percentage. The stage count can grow as the driver discovers work. A second launcher can follow the active build. Only the window that started the build can cancel it. **Open Games** shows the timestamped build folders and their private logs.
4. Choose **Play** and select the built app. The status distinguishes signature verification from launch. macOS can accept a request before the game window appears. Quit the game before changing the launcher’s play options. **Refresh** reads the default CoreAudio output and GPU. The displayed buffer time covers one buffer. Total output latency also depends on the device and game.

### Playing through Steam

Add the built game app to Steam as a non-Steam game and start it there to use Steam Input. The game's **Settings**, **Controllers** and **Controls** menus work when the launcher is closed.

- **Settings → Host FPS cap** (⇧⌘L) switches between the configured target and the game's own timing while playing. You can bind that shortcut to a Steam Input button. The change lasts for this session. It applies at the next presented frame on games with a supported frame step and target. It doesn't force a higher rate. Movies, thermal limits and the game itself may still limit FPS.
- **Controllers → Button Mapping** lists controllers that are waiting for input as well as assigned players. Press a button to join before editing a mapping. Use **Controls → Reassign Players** to change the order.
- **Refresh** in the launcher reports devices visible to macOS. A virtual Xbox-compatible gamepad can be present even when Steam is not forwarding input to this game. For supported physical Xbox, DualShock 4 and DualSense controllers, the host waits two seconds for a usable GameController profile before trying HID directly. A matching profile can take over later.

The launcher's **Host FPS cap** starts checked. Turn it off before choosing **Play** to pass `DM_FPS_TARGET=0` for that launch. This leaves saved settings intact. Apps built with earlier hosts need the updated host for the in-game controls.

### Build storage

**Disk space and cancellation.** By default, the launcher creates a temporary workspace inside the new build folder. After the driver exits, the launcher removes that workspace on success, failure or cancellation. Existing caches stay intact. Cancellation signals the build process group and allows two seconds for cleanup before stopping remaining processes. Logs and any partial output outside the workspace remain. A forced quit can leave temporary files behind.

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
| Shader translation | Rust job reader, Maxwell and Ampere decoders, control flow, register analysis, optimization, texture and storage handling, resource reflection, geometry conversion, SPIR-V generation and serialization |
| Audio and video | Rust audio renderer, movie scheduling and demultiplexing, Opus and video decoder interfaces, voice mixing, routing, resampling, CoreAudio input and output backends, capture stream lifecycle, queue processing, DualSense USB microphone setup and YUV conversion |
| Controls and data | Rust motion fusion, dead zones, keyboard and controller mapping, controller slots, discovery and device transports, Switch 2 Bluetooth transport, Core Haptics and HID output, touch and gesture tracking, game profile loading, coordinated save access, process and GPU diagnostics, session events, NUP program and layer selection, verification, control metadata, manifests, extraction and DLC image publication |
| Build tools | Rust engine sync and patch queue, Git hooks, tree exports, host Metal compiler driver, guest bridge generation, Mac profile and launcher settings generation, profile derivation, module inventories, build stage selection and progress, ARM stack frame planning, shader job grouping, Metal library reuse, archive planning, build fingerprints, version and metadata selection, extracted-folder discovery, surveys, executable staging, flat and layered filesystem images, prewarm list merging, shader cache keys and selection, profile registration and alias indexing, toolchain checks, capture file scans, game app assembly and code signing |
| Remaining work | Python build coordination, metadata readers, executable rewriting and shader tools. Metal resource ownership and encoding, guest cheat service, NVN support code, assembly and Metal shaders. |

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
DMSH_XLATE_REFERENCE="$PWD/engine/dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate" cargo test --locked -p feo-ryu -- --include-ignored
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
cargo test --locked --release -p feo-install --test split_nvn --test split_programs --test split_rdhs --test split_resources --test split_snows --test split_snvn -- --ignored --nocapture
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

Setup compiles one version of the host for the selected Mac, including the Metal libraries. On M4 Max, setup can build the runtime tools and the shader translator concurrently. It waits for both before generating the shader version and compiling the host. The Rust packer validates that host and the profile compiler before staging a game. With cache retention enabled, repeated builds can reuse an unchanged executable. The launcher settings come from the primary program's resolved profile, control data and the capabilities detected across its programs. Profile changes do not require compiling the host again.

The packer clones files on APFS where supported and falls back to copying on other volumes. It signs up to four independent resource bundles at once and verifies the entire app before replacement. It checks the title ID before replacing an existing app. A failed cache write restores the previous bundle. The tests include 200 warm requests, secondary program changes, damage to packaged data, contention for the build lock and rollback after signing.
