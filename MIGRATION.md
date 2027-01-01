# Apple silicon porting checklist

The target is a Rust application and game host on Apple silicon macOS. The AppKit launcher is written in Rust. There is no Swift UI dependency. Keep the engine checkout separate and leave the patch queue intact. The installer prepares a disposable, pinned export.

## Measure what remains

The latest M4 Max inventory contains 2 C, 5 Objective-C, one C++ and four assembly objects. The 8 C-family units include partially ported files and the exception guard in `native/haptics_guard.m`. Metal shaders and third-party codecs remain separate dependencies.

| Linked area | Remaining first-party source files |
| --- | --- |
| Guest runtime | `hle_cheats.c` |
| Mac window and exceptions | `front_mac.m`, `haptics_guard.m` |
| Graphics | `hle_nvn.c`, `nvn_mtl.m`, `hle_gl.m`, `hle_vk.m`, `vk_spirv.cpp` |

### Size of the remaining source

These counts come from the installed M4 Max runtime before and after the latest Rust ports. The first row covers only the eight files listed above. The Python and C# rows cover the full staged source trees, including the build tools. Each count includes comments, blank lines and interface code.

| Installed source | [PR #22](https://github.com/mstits/FEONX2APPLE/pull/22) lines | Current lines | Lines removed, net |
| --- | ---: | ---: | ---: |
| Eight linked C-family files | 58,127 | 53,103 | 5,024 |
| Python, 273 files | 88,806 | 84,578 | 4,228 |
| C#, 203 files → 194 | 36,463 | 27,085 | 9,378 |

The largest file, `nvn_mtl.m`, fell from 44,051 to 39,027 lines. The other seven linked files are unchanged. The 141 headers and `.inc` files directly under `dm/host`, `dm/gfx/gl`, `dm/gfx/vk` and `dm/gfx/nvn` still total 23,513 lines. These files include declarations and implementation code. The separate SMOL-V decoder helper was never one of the eight host objects.

In the fork itself, two production C-family files total 230 lines. They handle exceptions and the SPIRV-Cross interface and are already counted above. Rust installer modules also contain source templates for the staged C-family and C# interfaces. Separately, C-family files and headers in `native/checks` grew from 30,618 lines in 122 files to 31,976 in 129. These include reference implementations, mocks and ABI probes for comparisons against the pinned renderer.

Run `./setup.sh` from this branch, then inspect the actual host with the package test.

```sh
cargo test --locked --release -p feo-install --test package -- --ignored --nocapture
```

The report lists first-party C, Objective-C, C++ and assembly objects by path. It checks the Rust object members of the archive and the final Mach-O image. It reports staged Python and C# separately. The linked unit count excludes third-party libraries, generated source, Metal shaders, headers and inline adapters. A partially ported source still counts while its object is linked. The engine checkout is ignored by Git, so counting tracked file extensions understates the work.

## Keep the runtime Mac-only

Verify the complete pinned Git listing and blob stream before accepting an export. The installer omits mobile sources, packaging tools, obsolete launchers and upstream test fixtures outside the Mac suites. The shared Metal helper under `dm/ios/tools` still contributes to the chain ID. Verify the original header, adapt the tools in the disposable tree and regenerate `dm/gfx/nvn/dmsh_chain.h` before compiling the host. The driver defaults to `mac-app` and supports `mac` for a host run command. Neither target needs the iPhone SDK.

The installer compares the arm64 UUIDs of the host and its dSYM before discarding intermediate objects and libraries in the fresh staging directory. Keep the Rust archive, generated headers, Metal table and dSYM for packaging and verification. The Mac test scripts read the selected Python fixtures from the pinned Git tree. No files under `dm/tools/tests` are installed. Recreating the dSYM from object files requires a rebuild.

## Downstream tools

The pinned nxnative checkout is the reference for the Rust replacements. The installer verifies all upstream Git objects before filtering the Mac export. Do not edit the pin to make an adapter pass. The launcher and installer use the same component list in `src/jobs/components.rs`.

The Mac export omits the LibHac-based `nx_extract` binary and its two project files. Its third-party notices remain installed. Input detection checks the Rust packer and the engine stamp. Unsupported formats stop before any extractor fallback. The Rust inventory reader can list PFS0 and HFS0 directory metadata for diagnostics. It bounds the directory tables and rejects member ranges outside their container. This does not add these formats as build inputs.

Rust surveys a clear existing build, reads its ExeFS and RomFS image index, stages sidecars and writes its manifest. A build seed uses the header and index for image identity. Changes to the payload or an optional Metal trailer do not change this index identity. It is separate from verifying files during extraction. The NUP scanner also shares base-package content status with the metadata selector to avoid a second tree walk.

Run the installed input-routing test with the extractor absent, then run the driver suite. The harness seeds old sidecars to exercise stale-file cleanup. Three legacy alias tests require the removed program extractor. The Rust build input suite covers the supported folder and existing-build paths.

## Replace a unit

1. Inspect the header, all callers, the registration tables and the existing upstream fixtures. Implement the ABI in `native/`. Avoid heap allocation, locks and logging in real-time callbacks. Keep the host's required calling conventions and symbol visibility.
2. Add synthetic differential fixtures to `native/checks/` and register them in `suite.sh`. Exercise the upstream checks, at least 200 varied inputs, invalid inputs, teardown, concurrency where relevant and sanitizer runs for unsafe paths. Keep hardware mocks separate from actual device tests.
3. Add the source and header digests to `installer/src/host.rs`, the retired object to `EXCLUDED` and public Rust entry points to `KERNELS` in `installer/src/ported.rs`. Check private symbols and section-based registrations separately. Remove any obsolete adapter code and duplicate sources in tests.
4. Finish edits to all installed sources before setup. `native/id.sh` includes every top-level Rust module in `native/`, even a draft. A change during compilation invalidates the build. Run the Mac checks from the README and inspect the linked inventory after each batch.

### Where to continue

The host executable starts in `feo_host_main`. Its early loader owns a copy of the arguments across the thread join. The installer forces the Rust entry point at link time and verifies its Mach-O section along with the rest of the host exports. The synthetic entry check exercises both guest architectures, the table check, precompilation and startup failures.

The Rust loader maps modules, resolves their imports and handles teardown. The ARM32 compiler writes both the C reference header and a typed Rust bridge table. Validate their 2,189 descriptors together when changing registration parsing. Guest memory observers are registered by the preload worker before loading begins.

The filesystem and save services run in Rust. The save tests cover transaction rollback, concurrent replacement, legacy journals and rejection of conflicting recovery records. Tests use temporary directories and simulated storage callbacks.

Rust now resolves imports, dispatches guest calls, tracks guest objects and clocks, handles display layers and coordinates Mac shutdown. The link check inspects the two clock thread-local descriptors separately from the 2,547 functions and 41 registration tables. The guest clock tests exercise the saved register pair through the actual arm64 return path. The iOS shell callbacks have no Mac callers and are omitted.

Rust handles guest thread initialization, the SDK worker lifecycle, gate stacks and SDK stack allocation. Guarded callbacks use a per-thread host stack. The Rust module retains the arm64 assembly needed to switch stacks while preserving argument registers. If a thread exits on its host stack, the mapping stays live until the kernel reports the thread has exited. The time service covers 40 guest registrations. The staged 32-bit teardown resets the worker stack pool before another session. Rust also owns the account registry and guest account services, friends and offline service handlers, module diagnostics and the libc import table. The keyboard, profile database, local album and offline web sessions are Rust. Rust calls WebKit directly for offline pages. The installer extracts the original JavaScript from the pinned source, including its boundary newlines. The descriptor sampler starts at host entry only when `DM_FD_LOG` requests it. Rust handles Switch 2 reports, Bluetooth sessions and haptics. Keep the Objective-C exception handlers in `native/haptics_guard.m` around Core Haptics calls. Rust manages guest scheduling, wait queues, controller discovery and raw device transports. The Cocoa event loop and utility panel remain in Objective-C.

The Rust movie service uses the video and audio interfaces directly. Build the pinned stb_vorbis decoder once as a separate dependency with the same feature flags the movie host used. Rust also owns the audio renderer, guest JIT service and socket and TLS dispatch. The Darwin socket backend, LAN discovery, LDN callbacks, CoreAudio output and guest audio buffers are Rust. Fatal signal handlers notify a dedicated reporter through a pipe. This reserves a waiting thread and two file descriptors while the reporter is active. Initialize NVN write tracking before the host starts and quiesce users before teardown.

Use `native/force.rs` and `native/checks/stack_alloc.sh` for callbacks in the Mach-O `__DATA,swforce` section. Include tables in `REGISTRATIONS` so the linker retains them. Direct libc imports use `__DATA,swhle` and 16-byte entries. Check ordinary and guarded stacks. The service dispatcher reads a different section, `__DATA,swsf`. The installer and package test verify that all five Rust registrations form a contiguous array. The audio renderer now uses the same strong external symbol check as the other four services. The package test also checks the byte size of each of the three sections against the pinned inventory.

Rust supplies the shader translation-chain ID from the regenerated Mac header and handles the guest GLSLC callbacks. The Metal adapter redirects seven pinned headers to Rust for pipeline formats, D16 clears, sampler borders, GPU clock policy, GPU memory maps, replay cache lookups and texture hashes. Rust also checks the texture streaming pool on presentation when the game profile requests it. Header changes do not remove a linked object. The standalone C prewarm parser still uses inline format helpers. Rust validates Vulkan fallback modules, repairs missing array strides and removes function names before passing the words to SPIRV-Cross. Rust collects reflected descriptors. The C++ bridge calls SPIRV-Cross and catches C++ exceptions.

All 591 implemented NVN operations now enter Rust. Another 15 entries are empty and 137 names lead to the unimplemented-call diagnostic. The installer preserves the registration order and the 615 ARM32 bridge entries.

`nvnQueuePresentTexture` now transfers presentation receipts under the acquire lock and releases tickets after unlocking. Rust tracks display cadence, crop and frame statistics. `nvnMemoryPoolMapVirtual` chooses between aliasing and sparse storage, waits for GPU writes when needed and checks the mapping again after the wait. A failed first alias leaves the memory reservation available for a later partial mapping. The mapping comparison checks 1,280 such retries. Rust manages the VM reservations, page mappings, sparse backing, upload callbacks, command recording and scheduling. Pending retirements drop their pool pointer before a reservation is freed. Timer scans take the same lock as teardown.

Rust scans draw commands, converts indices, prepares argument buffers and resolves deferred clears and alias conflicts. The same backend handles attachment geometry, heap reuse, texture pools, tiled writes, resource hazards, frame timing and HDR presentation policy. It prepares pipeline descriptors, exports archives and schedules prewarming. Objective-C still encodes commands and owns Metal objects. Run `native/checks/nvn_owner.sh --metal` for resource ownership and `native/checks/vk_metal.sh` for device texture transfers.

All 193 Vulkan guest handlers now enter Rust. The installer retains 14 aliases and 28 large-stack entries. Objective-C still creates and owns Metal objects and handles some encoding. The GL port covers EGL contexts and surfaces, query objects, buffer storage, readback, texture uploads, sampler settings, encoder state and shader linking. The pinned comparisons include out-of-range buffer offsets, invalid image rebinds and repeated teardown.

The Rust front end controls live Settings, preferences, the Metal HUD, FPS display, focus, window and screen state, HDR, controller prompts, screenshots and text input. Rust sets up the window and display layer, keyboard shortcuts, observers, main menus, the optional catalog and file picker. The Cocoa run loop and utility panel remain in `front_mac.m`. Keep the C++ SPIRV-Cross and Objective-C Core Haptics exception handlers on the foreign side of the Rust boundary. Their tests exercise both normal calls and exception recovery.

## Game preparation

Rust plans add-ons, sibling programs, mods, version selection, shader capture and cache recovery. Conflicting cache databases now stop migration before either file can overwrite the other. The extractor also rejects output names that point back to the source image, including hard links. Python retains the live package handle, virtual filesystem callbacks and some publication steps.

The offline pipeline builder delegates architecture selection, library digests, tool discovery, prewarming and build decisions to Rust. The live shader worker runs in `feo-pack`. Rust also performs stage pairing and prepares the shader tables. Python still parses Python syntax when calculating shader fingerprints and invokes platform tools.

The Rust packer reads NUP inventories and metadata, defers file listings until needed, and resolves and stages versions from extracted folders. The in-process driver plans library reuse, surveys and memory ranges. Malformed UTF-8 in a cache stamp forces regeneration.

The Rust installer fingerprints the shader, translator and packer source sets at compile time. The Metal archive publication key includes a separate index writer version. An index change regenerates the lookup table while preserving compatible compiler pieces. Run the installed `pso_index` test to check cold builds, quick reuse and invalidation.

The Rust packer validates NUP tables, resolves programs and update chains, stages control data, decodes selected files, builds and verifies filesystem images, writes survey manifests and stages add-ons. Full verification streams all records and reports damaged entries. Version extraction rechecks the selected program ID before touching the destination, even for a cache hit. It invalidates the previous extraction key under the output lock before publishing code. The folder scanner resolves flat, layered and two-program folders, including add-on ownership. For extracted folders, `dump-stage` validates the program ID, reuses identical modules and publishes changed code and metadata under a directory lock. It rejects output that overlaps a source RomFS, including a sibling program or underlying layer. The extracted-folder survey publishes a new directory after staging the executable files, NROs, control data and manifest. The prewarm merger preserves first-use order across plain and gzip lists. It warns and skips damaged inputs, including lists over 128 MiB stored or expanded.

For flat and layered folders, `dump-image` streams files in breadth-first index order and rechecks the source before publication. The first run rebuilds Python-generated images with a new source digest. Later builds reuse the image when the digest and file identity match. After an interruption, a recognizable partial image stays in place and the retry uses a private file. The byte counter may stay at the old value during that retry. `dump-prune` retires stale numbered add-ons and sibling images after the new set succeeds. `check-formats` checks frame signatures and writes the upstream-compatible `.formats` cache.

The Rust version planner chooses the newest numeric version by default, checks for stale provisional profiles and decides when shader tables require a derived profile. Rust reads NUP display labels and control versions, hashes the translator and shader inputs in batches and checks generated tables on both fresh and cached splits.

Rust selects the language from update or base control data, then falls back to the seed language list. It chooses provisional profile settings from the survey and publishes a new `game.tsv` after the tables. Existing hand edits survive. A Mac update uses its own display version or registered version, then its update label. The Mac test harness runs the six synthetic update cases with that rule and leaves out the phone shell packaging test.

Rust processes ordinary CLI requests, plans preparation and chooses the next build step after each callback. Python supplies upstream readers, command execution, progress callbacks and help. The in-process Rust module also plans Mac launch arguments and writes packed filesystem images. A persistent Rust worker handles library reuse and shader splits. A pending record allows an interrupted upgrade image to be distinguished from an existing program on retry.

The Mac driver loads the Rust profile and capture readers in process. Rust indexes alternate main build IDs while reading registered profiles and handles copying a profile into the build folder. Python constructs the selected game object and supports custom profile providers. Rust also checks the discovered tool versions and opens the installed Capstone decoder. The interpreter still checks which Python modules it can import.

For Metal pipeline retries, Rust divides failing batches and records which pipelines can be reused or isolated. Python invokes the compiler and merges archive pieces. The extra process has a cost on failure. The successful initial compilation path skips it.

The Rust scheduler advances through consecutive build stages until it needs a live callback. Across 384 synthetic driver traces, this cut calls to `driver_step` from 3,244 to 1,504 while preserving the order and arguments of the callbacks. This comparison counts calls, without timing a full build.

Rust summarizes unknown headers and writes the survey report using tool logs and metadata supplied by the driver. The Mac driver now batches file fingerprints, existing-build discovery, derived profile publication, executable module inventories, sibling plans, version and icon selection, and last-build records through `feo-pack`. It still obtains some facts through Python, including virtual RomFS streams, live NUP objects, module imports and constants in profile scripts. A profile cache hit preserves the current shader tables and manual edits. Do not change the order of the driver adapters without rerunning `compose_mac_driver` against the pinned tree.

Rust compares generated shader tables, detects optional and compute changes, selects previously seen shaders, checks reports and prunes the active Mac cache using the system SQLite library. A busy cache, malformed usage list or damaged image defers cleanup. Only dated build and pipeline generations older than the current build are candidates for removal from `obsolete/`. Unknown entries stay in place. Redirected cleanup directories are refused.

The packer reads pipeline lists, compute maps and prewarm records together. The host stamp still covers the concatenated bytes of the pair lists. The private reuse key also records the length of each file because a cover section ends at the file boundary. The launcher and installer verify the installed pipeline driver against `.feo-pso`. Changes to the Rust planner, index or archive code invalidate the driver's reuse key.

Rust reads Metal library declarations, selects render and compute functions, writes compiler configurations, computes archive keys, emits lookup indexes and groups and trims archives. The Mac GPU query uses `MTLDevice.architecture` directly. Use `native/checks/pso.sh` for the simulated compiler cases and `native/checks/metal_archive.sh` for a real synthetic compute library on the local GPU architecture.

Rust plans builds for each target, computes library digests, writes compiler descriptors and decides whether to reuse an existing archive. It publishes completed archives and recovers interrupted updates. Rust normalizes library paths and computes keys for all requested architectures together. A library move can reuse an archive. A changed function, descriptor, attachment or toolchain must invalidate it. Keep Python's field order and escapes for compiler files and its sorted keys for archive identity. Rust plans prewarm jobs, groups compiler work and determines which archive records to reuse. Rust parses common pipeline options and supplies startup defaults. Python still coordinates concurrent workers, assembles prewarm configurations and calls Apple's compiler and linker. The archive test changes one Metal function constant and checks that the generated descriptor changes once and the next build reuses the result.

Rust checks Mac SDK versions and native compiler tools, preserves explicit worker limits and selects work, output and scratch folders. Scratch cleanup checks the folder owner, process and directory identity. Redirected scratch roots are refused except for the system aliases under `/tmp` and `/var`. Python still supplies filesystem type and free capacity for the automatic scratch decision.

For extracted folders, matching an existing build reads the 16-byte ID from each candidate's main executable. The old lookup copied whole module directories into scratch. The Rust driver helpers also check module architecture, report compatibility with registered profiles and resolve related programs from ordered profile search roots. The shared ExeFS staging path still runs when the modules themselves are needed.

The Rust rewrite planner checks output completeness, including the changed-word map, and budgets workers. Rust reads NSO and NRO segments, plans memory layout and page placement, builds unwind ranges, plans stack frames, scans ARM64 instructions for reserved-register uses, handles memory ordering and stack spills, and writes changed-word runs. The installed rewriter still uses Python for symbol handling, relocations, code emission and the optional ZBIC codec. A change to a Rust pass invalidates the installed rewrite fingerprints. The installer and launcher verify both adapted scripts against their recorded digests.

The rewriter opens each module once and decodes directly into its bytearray through `libfeo_module.dylib`. The module handle closes on errors. The Python buffer can grow again after the Rust call returns. The installer loads both native libraries before publishing a new runtime.

The in-process `feo-shader` crate converts shadow vertex inputs, geometry capture, fragment alpha and logic operations, image atomics and wide storage accesses. It computes translation keys, filters cache records, assembles metadata, groups related shaders and plans translation jobs. Rust also resolves screen reads, analyzes raster and driver-buffer declarations, sequences final transformations and prepares offline compiler requests. Python retains the database connection, locks and worker pool. An assignment in the installed shader ABI module ties the Rust sources to both the per-shader fingerprint and the translation chain. The Mac host and offline builder must use the same new chain ID. Setup checks the pinned translator sources and binary, regenerates just their two entries in the private lock and preserves the SPIRV-Cross and Metal versions. A changed chain requires rebuilding the affected shader library. Only setup writes the installed header. A build with conflicting translation options must fail before changing it.

Rust now handles additional Ryujinx passes for control-flow decoding, function matching, bindless access, shared memory fences, storage buffers, direct constant-buffer writes, multiply-add recognition, loop exits, first-store hoisting, SPIR-V declarations and execution modes. Rust also selects AST rewrites, resolves bindless spills, checks sample masks and recognizes multiply patterns. Rust builds basic blocks, computes reachability and plans structured scopes. C# applies these plans to the managed graph.

Rust reads more shader containers, including compressed streams, and handles SMOL-V decoding without the standalone C++ decoder helper. Zero-length SNVN records return an error to ensure forward progress. Some codec error messages differ from the Python originals. Rust handles Vulkan geometry, viewport conversion, descriptor layout and mesh output, plus ray-tracing metadata, immutable job plans and Metal function tables. Python retains compiler callbacks, cache access and process control.

The shader worker calls Rust directly for SPIR-V arithmetic rewriting. Rust reads shader facts and canonicalizes their cache rows. It accepts standard JSON with a nesting limit of 128. Rust computes chain and profile digests, reads shader ABI definitions, plans shader splits and prepares ordinary and material Vulkan modules. The Python interfaces remain for existing scripts. The dry-run command delegates to `feo-pack shader-dryrun`.

The adapter delegates Maxwell operand fields, SSA definitions, arithmetic simplifications, texture and geometry lowering, resource planning, helper functions and additional SPIR-V operations to Rust. New instruction paths include integer and floating-point operations, conversion, comparison, moves and Ampere tensor operations. Rust plans Maxwell emission one function at a time. The arm64 instruction record fell from 48 to 40 bytes in the .NET layout check. Preserve operand identity as well as values when comparing the resulting instructions. Some diagnostic messages now appear when the batch is flushed.

Only the SPIR-V output path is used by the Mac CLI. The verified export omits the GLSL output backend and narrows Ryujinx.Common from 145 C# files to four. It also keeps only the SPIR-V grammar overloads and enum members the adapted translator references. Those deletions contribute to the C# reduction independently of the Rust ports. Apply instruction and decoder adapters before the structured IR adapters. Run the grammar adapters last so they see the final managed call sites. Instruction tests compare operands, operation order, diagnostics and definition and use links. Shared callbacks can have different method names under reflection.

The Mac translator combines Rust and Ryujinx in a single arm64 executable. During setup, Rust generates the 16,384 Maxwell lookup slots from 294 pinned instruction rows and 4,096 Ampere slots from 192 registrations. At runtime the managed code calls Rust for graphics headers, texture slot resolution, double precision detection, vertex counter lowering, control-flow postorder, dominators, dominance frontiers, register analysis, instruction feature scans, constant folding, SSA merge placement, SPIR-V type and opcode lookup and binary serialization. Rust also builds Ampere control-flow graphs, links attributes, assigns structured IR types, folds branches and supplies simplification and three-input logic tables. A single table transfer selects scalar and atomic SPIR-V handlers. C# retains the IR objects, some instruction emitters, additional optimizations and other SPIR-V operations. The separate Mac builder uses Rust to link Maxwell vertex programs, find compute entry points, decode resource bindings, prepare transform feedback, classify geometry shaders and rewrite single-lane SPIR-V subgroups.

A rebuild needs the .NET SDK and the locked NuGet graph. Temporary build products stay outside the runtime. Changes to the Rust translator, its manifest or its dependency lock change the embedded source ID. Verify translator outputs with the installed tests in the [README](README.md) and run `native/checks/spirv.sh` for a standalone generator comparison.

The pipeline test compares all seven outputs from ten synthetic modules with twenty functions each. Run these checks after setup.

```sh
cargo test --locked -p feo-pack
cargo test --locked --release -p feo-install --test selection --test dump_image --test versions --test shader_keys -- --ignored --nocapture
cargo test --locked --release -p feo-install --test mac_export --test mac_driver --test profile_guess --test profile_writer --test languages -- --ignored --nocapture
cargo test --locked --release -p feo-install --test driver_main --test driver_cli --test driver_app --test driver_stages --test driver_romfs --test driver_split -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_fetch --test shader_finish --test shader_reflect --test pso_compiler -- --ignored --nocapture
cargo test --locked -p feo-install --bin feo-install -- --include-ignored
cargo test --locked --release -p feo-install --test build_inputs --test build_reuse --test build_scheduler --test build_space --test profile_programs -- --ignored --nocapture
cargo test --locked --release -p feo-install --test module_load --test module_unwind --test guest_registers --test guest_order --test changed_runs --test rewrite_plan --test rewrite_pipeline -- --ignored --nocapture
cargo test --locked --release -p feo-install --test build_plan --test metal_jobs --test module_info --test cache -- --ignored --nocapture
MTL_DEBUG_LAYER=1 cargo test --locked --release -p feo-install --test ryu_metal -- --ignored --nocapture
cargo test --locked --release -p feo-install --test shader_alpha --test shader_atomic --test shader_geometry --test shader_logic --test shader_vin --test shader_wide --test shader_batch --test shader_chain -- --ignored --nocapture
cargo test --locked --release -p feo-install --test mac_inputs --test clear_storage --test image_reuse --test container_inventory -- --ignored --nocapture
cargo test --locked --release -p feo-install --test derive --test existing_build --test fingerprints --test mac_manifest --test module_plan --test nacp_meta --test obsolete --test seen_shaders --test shader_cache --test shader_rows -- --ignored --nocapture
native/checks/driver.sh
cargo test --locked --release -p feo-install --test pso_pairs --test pso_planner --test pso_identity --test pso_keys --test pso_archive -- --ignored --nocapture
native/checks/pso.sh
native/checks/metal_archive.sh
```

The selection test compares 572 synthetic layouts against the pinned Python implementation. It also checks a standalone sibling without control data and verifies compressed and raw packages with the Python Zstandard decoder disabled. This replaces the old Python-only missing-decoder expectation. Additional fixtures compare 200 flat and layered images byte for byte, 1,000 version and profile decisions, and cache keys for 200 shader packages. The Mac checks cover 268 profile surveys, 200 provisional writes and retries, 252 control selections, 81 language spellings and 200 build target and shader cache rounds.

Python still supplies metadata readers, profile discovery, build callbacks, worker pools, portions of executable rewriting, specialized shader transforms, cache database access and compiler invocation. Keep the existing formats covered by differential tests as these operations move. Remove the Python environment only once a complete Mac build finishes without importing or spawning it.

Synthetic packaging and a GPU round trip do not establish title compatibility. Keep package contents, personal settings, hardware logs and save data out of Git.
