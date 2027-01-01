# Host integration and measurements

The installer verifies the pinned Git tree, paths, file modes and input digests before redirecting calls in a private export. It builds this crate as a static library and links that library into the Mac host. The archive name includes a content digest so changing Rust code invalidates upstream link caches. The launcher checks its build revision against the selected runtime. Keep the upstream checkout clean.

The Rust comparison programs under `checks/` call separately compiled reference objects from the pinned engine. The game host itself still has upstream C, Objective-C and C++ dependencies. The Rust runner replaces the generated app's C and Swift entry point. The Rust packer installs that runner, signs each executable and verifies the app before publication.

## Reproduce the comparison

After setup, use `FEO_CPU=apple-m4 native/checks/suite.sh` on M4 Max. Use the default `native/checks/suite.sh` on other Apple silicon Macs. Run without competing builds. Results vary with CPU scheduling, temperature and memory pressure.

One M4 Max run gave the following medians on synthetic data. Each row compares the same operation and input. These values describe individual functions, independent of frame rate, game compatibility or total device latency.

| Operation | Pinned implementation | Rust |
| --- | ---: | ---: |
| Service mixer at 48 kHz, per frame | 12.54 µs | 5.05 µs |
| 32 to 48 kHz audio output, per block | 4,742 ns | 1,747 ns |
| 5.1 to stereo, per block | 134 ns | 37 ns |
| 1080p planar YUV to padded RGBA, per frame | 3,082 µs | 493 µs |
| 1080p planar YUV to padded NV12, per frame | 41.00 µs | 41.29 µs |
| 1080p RGBA8 texture decode, order 0 | 259 µs | 206 µs |
| 1080p RGBA8 texture decode, order 1 | 344 µs | 206 µs |
| 200 index expansions, 8,192 indices each | 2.95 ms | 0.79 ms |

Audio, video and texture timing tests use 200 paired samples. Index expansion uses seven pairs of 200 draws. NV12 was effectively even in this run. Correctness checks cover edge dimensions, pitch and padding, malformed data and state history. Additional tests exercise 200 controller sequences, 200 frame-pacing sequences, 200 real Metal round trips, 200 synthetic runner launches and 200 signed bundle mutation and restoration cycles. The tests use no commercial game content.

## Building folder images

The packer scans metadata in batches of up to 1,024 entries. At 384 entries it can use up to eight readers. It writes batches larger than 16 MiB directly from the inputs. Smaller batches can overlap reads while preserving guest order. It checks file identity again before publication.

On one M4 Max, the [previous Mac packer](https://github.com/mstits/FEONX2APPLE/commit/a7ee825bbe033503a3e41b4deb45c8f7c6718d25) and the new one took 7.95 s and 6.31 s respectively across 200 uncached image builds. Median elapsed time fell 14.8% across the pairs. Folders with hundreds of small files benefited most. Smaller folders showed mixed results. For example, the two-file workload took 300 ms before and 325 ms after across 20 trials. These are filesystem timings for synthetic data. They do not measure frame rate.

To repeat the comparison, set `FEO_REFERENCE_PACKER` to the path of a trusted earlier release of `feo-pack`. Set `FEO_CANDIDATE_PACKER` to compare an installed binary or leave it unset to use Cargo's release build. Build both with the same CPU target and run the benchmark on an otherwise idle Mac.

```sh
cargo test --locked --release -p feo-pack --test folder_benchmark -- --ignored --nocapture
```

The test alternates which packer goes first across ten workloads, with 100 flat and 100 layered image pairs. It compares the output bytes, input digest and report. Timings include process startup and publication. The test does not require a speedup to pass.

## Mac build operations

Matching a folder to a registered build now reads candidate IDs directly. In 200 alternating synthetic pairs on M4 Max under concurrent build load, the median lookup fell from 64.90 ms with the pinned driver to 7.11 ms with the adapted driver and release packer. Each trial tried an update and then matched the base. Each candidate held a 512 KiB main executable, a 256 KiB SDK and control metadata. The comparison covers discovery only.

The following M4 Max medians compare the pinned Python implementation with individual Rust commands on synthetic data. Each measurement includes Rust process startup. These are separate operations, so their timings do not predict how long a whole build takes.

| Operation | Python | Rust |
| --- | ---: | ---: |
| Prune a warm shader cache with 32,768 records | 22.18 ms | 10.88 ms |
| Compare 16,384 shader table rows | 31.39 ms | 13.95 ms |
| Compare 64 shader table rows | 0.52 ms | 3.63 ms |
| Write a pipeline lookup index for 32,768 render bases | 183.26 ms | 44.64 ms |
| Write a pipeline lookup index for 16 render bases | 0.41 ms | 3.46 ms |
| Scan an image with about 10,240 module inventory entries | 19.03 ms | 3.66 ms |
| Scan an image with 80–119 entries | 0.31 ms | 2.73 ms |

The small inputs show why the driver batches file lists, metadata and table comparisons. The cache run alternated 200 pairs and checked the retained rows. The shader tests cover malformed input, duplicate rows and first-difference diagnostics.

The index run used precomputed library tags and declarations and compared the published bytes in 200 pairs. The combined times were 10.04 seconds in Python and 3.00 seconds through the isolated Rust adapter. With the installed release on a busy M4 Max, the same comparison took 14.55 seconds and 7.30 seconds. At 32,768 render bases the installed median was 106.16 ms against 266.30 ms in Python.

### Metal compiler plans and archive reuse

The first installed planner returned each configuration to Python, which sent it back to Rust to write the file. Under load, 200 pairs took 13.00 seconds through those two calls against 7.72 seconds in Python. Batch compilation now writes each plan in one Rust call. The updated measurements below used the installed M4 Max release under load. Each operation ran 200 alternating pairs with matching output. The tests exclude the Metal compiler itself.

| Operation | Pinned Python | Installed Rust |
| --- | ---: | ---: |
| Generate and write 200 plans with 256–1,024 descriptors, total | 7.72 s | 4.23 s |
| Write a plan with 256 descriptors, median | 17.10 ms | 17.31 ms |
| Write a plan with 1,024 descriptors, median | 56.44 ms | 23.42 ms |
| Compute 200 archive keys with 16–1,024 descriptors, total | 5.30 s | 2.84 s |
| Compute a key for 16 descriptors, median | 2.11 ms | 10.41 ms |
| Compute a key for 1,024 descriptors, median | 59.96 ms | 18.32 ms |

The small inputs still pay process startup costs. The main build keeps the two-step API where it needs to inspect a configuration. Direct writes cover compiler batches, sparse retries and script-only runs.

## Host and Metal comparisons

The [host test](checks/host.sh) links the Rust save coordinator and file adapter to the filesystem fixtures. The fixtures supply their own synthetic guest callbacks and snapshots. This removed 23 duplicate-symbol linker warnings while retaining all 351 filesystem checks and 74 case-sensitivity checks. [The save comparison](checks/save_sync.sh) still runs the upstream C implementation separately.

The dispatcher tests compare 200 batches of guest calls and 200 import sets. Counter reads into x29 or x30 must update the saved guest pair on the guest stack. Writing the host frame's x30 slot would replace the gate return address. The assembly fixture tests that intentional difference from the previous host along with x18 and the zero register. Four clock timebases each receive 256 trials.

The service dispatcher tests exercise all 13 registered handlers, concurrent closes and truncated messages. The display checks cover 36 registrations, 3,200 presentations and 9,600 history reads. Shutdown tests cover 200 synthetic sequences plus a delayed archive write.

The service checks cover all 41 account handlers, 51 friends handlers, 98 offline handlers and 63 libc entries. The friends checks include 400 contention trials that require wait and resume notifications around contested SDK event creation. Other fixtures exercise the Mach-O dispatcher, offline Bluetooth, HID and infrared requests, SDK worker lifetimes, error dialogs, stack guards, touch and gesture histories. Synthetic callbacks cover these paths without pairing a device or launching a game.

The keyboard checks cover 1,024 simulated input scenarios and 8,448 encoding cases. The offline web checks exercise simultaneous starts, session teardown and callback ordering with a simulated viewer. The profile fixtures use temporary databases. Album checks encode synthetic pixel arrays and compare the decoded output across image sizes and orientations. No screen capture, network session or personal file is required.

The audio renderer checks compare 4,096 work budgets and 1,680 sessions across seven SDK layouts. Movie tests cover 256 ARM64 and 32 ARM32 lifecycles plus 256 AVC flushes that preserve the previous frame until new output arrives. The codec tests check 101 SDK entries and 256 trials per codec. Separate fixtures exercise Vorbis interleaving, packet timing and frame conversion.

The network and Apple TLS checks each run 256 offline scenarios. The JIT tests exercise the service with a mock plugin. Controller and haptics tests simulate 256 Bluetooth sessions and 256 output sessions, including late callbacks. Core Haptics has another 576 mock sequences, 640 exception trials and 256 adapter trials. Crash tests simulate 256 sessions and six fatal signals. The NVN write tracker checks ring wraparound, alias handling, pool reuse and stalled writers.

To repeat the focused AddressSanitizer checks, install nightly Rust and LLVM 22. The movie and haptics fixtures link instrumented C and Rust code in the same process. Use LLVM Clang for those tests because Apple's Clang and the Rust nightly toolchain on this Mac require different sanitizer runtimes.

```sh
FEO_SANITIZER=address native/checks/probe.sh
FEO_SANITIZER=address native/checks/nvn_dirty.sh
CC="$(brew --prefix llvm@22)/bin/clang" SDKROOT="$(xcrun --sdk macosx --show-sdk-path)" FEO_SANITIZER=address native/checks/movie.sh
CC="$(brew --prefix llvm@22)/bin/clang" SDKROOT="$(xcrun --sdk macosx --show-sdk-path)" FEO_SANITIZER=address native/checks/haptics_apple.sh
```

The guarded stack tests exercise 512 calls across eight workers and check that a thread exiting on its own stack survives concurrent cleanup. The time tests compare 1,536 requests across UTC, New York and a fixed clock. The texture pool tests use 256 synthetic launches with 32 updates each, including a value split across protected pages.

The Metal replay map checks exercise 114,688 paired operations. The texture hash checks compare 2,120 ranges. On M4 Max the Metal comparisons matched 1,042 fragment depths through both clear paths and passed 1,298 pipeline checks across two encoder modes and both compiler paths. The border fixture checks the corrections in a synthetic shader. The memory map test covers 512 randomized inputs plus boundaries. The clock policy test compares 196,608 steps in 256 synthetic histories. These timing inputs do not measure GPU power.

## Updating the engine

Keep the existing patch queue and run `./tools/feo check` for queue or pin changes. Review the new tree and adapters before updating `native/engine-id`, the export pins in `installer/src/export.rs` and the component digests. Review ABI sizes and alignments at every interface. Rerun the comparison, host and package suites after the update.

The service mixer comparison uses 200 alternating timed pairs of 16 frames each. The differential tests cover 200 randomized mix graphs at each of 32 and 48 kHz and 200 cases each for PCM8, PCM16 and ADPCM. Each case runs for three successive frames and compares mix buffers, output and state. As in the pinned engine, delay, reverb and biquad effects on this path pass through the dry signal.

## Guest rewrite measurements

The ARM64 stack frame planner ran three sets of 256 alternating pairs after 16 warmup pairs per set. Each set used the synthetic images in `installer/tests/frame_plan.rs`. The ordered results matched for all 10,589 frames. The median total for scanning the same 308,508 bytes was 338.87 ms in Python and 77.44 ms with Rust, a 4.38× speedup. Timing includes the Python call into the Rust library and excludes generating inputs and comparing outputs. The rest of the rewriter runs separately.

On an M4 Max, 200 paired synthetic runs of the changed-word writer took 27.70 seconds in the pinned Python implementation and 7.05 seconds in the release Rust helper. These runs mixed sparse and dense changes across 32 KiB to 16 MiB inputs. The memory-order pass took 5.20 and 2.85 seconds for 200 inputs from 64 KiB to 2 MiB. For a single scan worker, 200 register scans from 4 to 256 KiB took 6.49 and 4.77 seconds. The scans still use the pinned Capstone library.

Small inputs pay for process startup. A 4 KiB register scan went from 2.50 to 10.08 ms. The initial Rust module loader also paid for passing decoded images through a pipe. A 16 MiB LZ4 fixture went from 10.18 to 35.02 ms. These are isolated build steps on synthetic files. Whole builds and game performance remain unmeasured.

The direct loader removes the subprocess and decodes into the rewriter's buffer. A separate M4 Max run used 200 fresh workers per implementation, timing the loader and bridge after common imports. For each input, the pinned Python, initial Rust subprocess and direct Rust loader produced the same result.

| Synthetic input | Python median | Rust subprocess median | Direct Rust median |
| --- | ---: | ---: | ---: |
| 64 KiB raw | 0.067 ms | 4.111 ms | 0.894 ms |
| 1 MiB LZ4 with SHA | 2.213 ms | 4.842 ms | 1.387 ms |
| 4 MiB raw | 1.258 ms | 5.162 ms | 1.393 ms |
| 4 MiB LZ4 | 2.659 ms | 5.085 ms | 1.214 ms |
| 16 MiB LZ4 | 6.417 ms | 8.399 ms | 2.152 ms |

The total across these five inputs, 40 trials each, was 529.2 ms for Python, 1,408.2 ms for the subprocess and 289.9 ms for direct Rust. Library startup still costs more on raw files. A second pass using the installed library while the other suites ran took 930.4 ms for Python and 554.2 ms for direct Rust. The decoded bytes and metadata matched across both runs.

The Rust shader batch planner and persistent translator pool took 2.78 seconds in 200 paired synthetic dispatch trials versus 3.49 seconds with the original scheduler. Each trial supplied 64 to 160 keys to a mock translator that read the job files. Fully cached batches were slightly slower. These timings exclude actual shader compilation.

## Existing build surveys

The installed M4 Max packer and the pinned Python driver surveyed the same synthetic indexes, alternating order for 50 pairs per size. Each trial included an ExeFS directory and a flat RomFS image. The count, manifest and staged file contents matched. Timings include launching the Rust helper and exclude fixture construction and output comparison.

| Files in image | Python median | Rust median |
| ---: | ---: | ---: |
| 8 | 1.20 ms | 9.33 ms |
| 128 | 4.48 ms | 9.30 ms |
| 512 | 15.37 ms | 9.26 ms |
| 1,024 | 30.67 ms | 9.23 ms |

All 200 paired surveys took 2.96 seconds in Python and 2.04 seconds through the Rust helper. Small directories still pay more for launching the helper than they save by streaming the index. A separate 200-pair test of the directory inventory helper on 128 synthetic headers took 9.75 ms median in Rust versus 2.89 ms in Python. The launcher does not use this diagnostic as a build path.

### Host services and graphics checks

Rust handles the operating environment service table, diagnostic counters, EXL patch lookup, frame limiting and NVN reflection. The installed linker check excludes all five former objects. Rust also scans dirty page generations and records snapshots. Rust controls NVN page protections and dispatches write faults. A traced read of a protected graphics page preserves the write trap for the next CPU store.

These isolated M4 Max measurements used 200 alternating pairs per operation. They exclude rendering and game startup.

| Synthetic operation | Pinned host | Rust |
| --- | ---: | ---: |
| Scan 4,096 clean page entries | 5.49 µs | 1.10 µs |
| Process a populated reflection record, excluding construction | 57.21 µs | 40.41 µs |
| Run 128 mixed frame limiter callbacks | 14.98 µs | 12.58 µs |

The tests compare 5,120 synthetic frames and 65,536 dirty queries. They also exercise concurrent publication, malformed reflection data, service dispatch and process handoff planning. These checks do not measure frames per second.

### Service lifetime checks

The audio renderer owns both ends of its notification event. The client receives a duplicate of the read handle. On normal close the Rust service joins the worker and releases its private handles. After shutdown the host has already cleared the table, so the service leaves the old handle numbers alone. The synthetic device test covers partial creation, ordinary close and teardown.

The offline WebKit test queues a new session, then delivers messages and completion callbacks from the previous page before the main queue can replace it. The Rust host checks the page generation while holding the session lock. All 256 simulated replacements kept the new session intact. The fixture uses mock WebKit objects.

### Native translator measurements

During the control-flow port, 8,192 synthetic graph constructions matched the pinned translator across 1,236,117 operations. Another 4,096 graphs with 199,879 blocks matched the structured statements, labels and jumps. The instruction comparison checked operand identity, use and assignment links and diagnostics for 75,264 Maxwell words and 1,048,576 Ampere words. These were development comparisons. The installed `ryu_spv_generator` test checks emitted SPIR-V and metadata against the pinned executable.

The Rust translator runs the complete job in one arm64 process. The comparison harness checks deterministic output on repeat runs and compares reflection bytes with the pin. An independent interpreter checks synthetic SPIR-V behavior across different result IDs, temporary storage and optimized expressions. The standalone serialization test checks 256 modules against the original generator’s digest.

For the [PR #20 baseline](https://github.com/mstits/FEONX2APPLE/pull/20), the M4 Max ran three sets of 200 alternating pairs after other builds finished. Each batch translated 12 shaders. Timings include process startup and exclude Metal compilation. Every SPIR-V and resource file matched.

| Set | Pinned median | Rust and Ryujinx median | Pinned total | Rust and Ryujinx total |
| --- | ---: | ---: | ---: | ---: |
| 1 | 11.110 ms | 11.241 ms | 2.230 s | 2.266 s |
| 2 | 11.178 ms | 11.201 ms | 2.242 s | 2.299 s |
| 3 | 11.499 ms | 11.646 ms | 2.378 s | 2.349 s |

Across 600 pairs the combined translator took 6.914 seconds, about 0.9% longer than the pinned translator's 6.850 seconds. Total times varied in both directions. That baseline predates the current geometry, texture and control-flow passes.

The fully Rust translator was measured again on M4 Max with the same pinned executable. The following 200-pair runs include process startup, input and output, and translation. They exclude Metal compilation. Each round compares the outputs.

| Shaders per batch | Pinned median | Rust median | Pinned total | Rust total |
| ---: | ---: | ---: | ---: | ---: |
| 12 | 9.549 ms | 3.677 ms | 1.944 s | 0.742 s |
| 192 | 53.405 ms | 32.619 ms | 10.799 s | 6.597 s |

After setup, repeat the translator comparison with other builds idle.

```sh
cargo test --locked --release -p feo-install --test ryu_translator measure_translator_batches -- --ignored --nocapture
```

For a comparison with an earlier release, point `FEO_BENCH_RUNTIME` at a trusted copy of that runtime directory. The benchmark checks the saved translator against its recorded digest and rejects the current installation as its own baseline. Set `FEO_BENCH_PER_CLASS=32` for 192 shaders per batch. The default is two per class, or 12 shaders. Each run discards two warmups, alternates launch order for 200 pairs and compares every SPIR-V and resource file. These settings apply only to the timing test.

The [Metal readback test](../installer/tests/ryu_metal.rs) runs 200 Maxwell and 200 Ampere compute programs through both the original and Rust translators. SPIRV-Cross produces Metal source for each output. The harness compares reflection bytes and dispatches both versions against a CPU calculation. On M4 Max, all 67,330 words matched with Metal API validation enabled, including 46,696 writes and 6,240 suppressed out-of-range writes.

The Rust shader worker also prepares Vulkan modules before translation. Across 640 synthetic inputs, both the ordinary and material paths matched the pinned Python worker. In 224 paired calls per path during concurrent builds, median time for ordinary modules dropped from 336.52 µs to 44.04 µs. Material modules dropped from 710.85 µs to 71.40 µs. These timings cover word preparation only. Repeat the comparison with `cargo test --locked --release -p feo-install --test shader_vk -- --ignored --nocapture`.

For the separate Vulkan fallback, 200 paired calls on M4 Max took a median 42.98 µs in C++ and 13.95 µs in Rust for validation, array stride repair and function name removal. This excludes SPIRV-Cross compilation. The comparison also checked 256 translated modules and 2,560 malformed inputs.

In separate tests of the Mac preparation stages, 200 paired synthetic trials of Maxwell vertex linking took 45.18 ms total in Python and 1.17 ms in Rust. Compute selection took 121.89 ms and 8.01 ms. Small compute inputs could be slower. These operations run outside the native translator.

### Profile lookup and geometry preparation

These comparisons used the pinned Python code and the installed Rust libraries on M4 Max, with other tests running on the same machine. Each group alternated the order of 200 synthetic input pairs and checked the results.

* Looking up a registered profile took 15.40 seconds total in Python and 2.44 seconds through the warm Rust library. Each catalog size had 50 pairs, with 8, 128, 512 or 1,024 synthetic profiles and 48 lines in each profile table. Calling the library in process avoids launching a command for small catalogs.
* Median geometry classification fell from 23.39 to 11.17 µs, excluding the external compiler. Rewriting a single-lane SPIR-V file with 64 to 4,096 synthetic copy instructions fell from 613.33 to 82.85 µs. Separately, 240 distinct modules passed validation and Metal source translation.
* Transform feedback used one to three streams. With 64 outputs per stream, median capture shader generation fell from 109.35 to 68.20 µs. With just one output it rose from 8.37 to 11.59 µs. Decoding active layouts alone was slower at every tested size. Disabled streams return early in the adapter.

The retry planner starts a process for batches requiring isolation. In a separate test with mock compiler callbacks, median failed-batch handling took about 10 ms longer. The normal successful first attempt does not launch that process. These measurements exclude real compiler retries and gameplay.

### AV1 and guest heap measurements

The AV1 comparison decoded the same synthetic stream through the pinned and Rust interfaces. Both dav1d and VideoToolbox produced matching frames over 256 sessions of 12 frames per backend. VideoToolbox recovered after 256 forced session invalidations.

On M4 Max, 224 alternating pairs per depth compared the conversion of synthetic 1920×1080 I420 frames to the required interleaved output. Median time fell from 186.88 to 23.21 µs for 8-bit input, 308.33 to 94.75 µs for 10-bit and 301.88 to 91.96 µs for 12-bit. These measurements exclude decoding and display.

The guest heap test checks 240 paired allocation trials, 240 rejected or absent fixups and 1,440 worker exits. For 2,304 allocation and free pairs, the pinned median was 57.71 µs and Rust took 59.54 µs.

## Metal memory range queries

Run `FEO_CPU=apple-m4 FEO_BENCH=1 native/checks/metal_ops.sh` to compare Rust with the pinned Metal renderer on the CPU. The fixture first checks 256 lifecycles against the reference. It then measures 256 tables in each insertion order. Each table contains 192 to 447 adjacent 128-byte ranges. The unmap operation drops all but nine touches. A coverage query checks a span across the chain of ranges.

| Insertion order | Pinned coverage | Rust coverage | Pinned bulk unmap | Rust bulk unmap |
| --- | ---: | ---: | ---: | ---: |
| Ascending | 35.31 µs | 0.19 µs | 8.96 µs | 0.042 µs |
| Descending | 38.79 µs | 0.33 µs | 9.21 µs | 0.042 µs |
| Shuffled | 49.98 µs | 36.27 µs | 8.71 µs | 0.042 µs |

These are medians from one M4 Max run during other compilation work. Insertion order changes how quickly a complete span can be found. The shuffled case cut coverage time by about 27%. The fixture measures CPU bookkeeping only. It cannot predict GPU time, shader compilation speed or game frame rate.

## Indirect draw planning

The Rust renderer tracks the spans used for indirect draws. The comparison first checks the original and adapted renderer over 256 synthetic lifetimes, including invalidation and lookup. Run the paired CPU measurement on M4 Max after building the installer.

```sh
cargo build --release --locked -p feo-install --bin feo-install
FEO_CPU=apple-m4 FEO_BENCH=1 native/checks/metal_mdx.sh
```

Each trial builds 1,024 tables with 512 shuffled ranges and performs 512 probes per table. The benchmark alternates execution order and checks hit counts. Over 200 pairs on M4 Max, median process CPU time was 30.786 ms for the pinned code and 11.839 ms for Rust. Rust was faster in all 200 pairs. This measures CPU bookkeeping under shared build load. The fixture submits no GPU work.

## Primitive restart scans

A restart index ends one strip and begins the next. The Rust host first checks a short prefix one index at a time. For longer runs, it compares groups of 16 indices. On Apple silicon the 8-bit and 16-bit paths use NEON to extract a mask, then count trailing zero bits to locate the first match. LLVM vectorizes the 32-bit path. The final scalar loop handles incomplete groups without a read beyond the slice.

The linked M4 Max host emitted `cmeq.16b` and `cmeq.8h` comparisons followed by `shrn.8b`, `rbit` and `clz`. Inspect the release binary after setup with the command below. Code generation may differ with another compiler.

```sh
host="$HOME/Library/Application Support/NX2AppleRust/runtime/dm/host/gen/dmhost"
xcrun llvm-objdump --disassemble-symbols=_nvn_expand_primitive "$host" | grep -E 'cmeq|shrn|rbit|clz'
```

Run the optional benchmark from a checkout containing the Rust baseline from PR #19. It reads the baseline object from local Git history and links both implementations into the same process.

```sh
FEO_CPU=apple-m4 FEO_BENCH=1 native/checks/primitive.sh
RUSTUP_TOOLCHAIN=1.100.0 FEO_CPU=apple-m4 FEO_BENCH=1 native/checks/primitive.sh
```

On M4 Max, all 14,336 timed pairs matched in output bytes and counts. Each of 32 cases per compiler used 8,192 indices, 12 warmups and 224 measured pairs with alternating order. The table shows the range of median paired ratios across geometry assembly, three index widths and Rust 1.95 and 1.100. A ratio above 1 means the newer code used less time.

| Restart markers | Previous Rust time divided by new Rust time |
| --- | ---: |
| Disabled | 0.99–1.03× |
| Every fourth index | 0.95–1.25× |
| Random, 1 in 64 | 1.48–2.49× |
| Every 127th index | 2.28–3.90× |

These are CPU measurements during a shared build. Dense geometry on Rust 1.100 regressed by about 5%. The benchmark does not measure game frame rate.

## M4 Max Metal and texture measurements

During the Vulkan port, a local M4 Max comparison used the same optimized SPIRV-Cross library for the pin, [PR #21](https://github.com/mstits/FEONX2APPLE/pull/21) and the new Rust preparation and descriptor code. Each of nine runs rotated call order over 256 inputs per class after four warmups. All three returned identical output. The following CPU medians include copying results and releasing the output. They exclude Metal compilation and rendering.

| Synthetic shader | PR #21 | Rust preparation and descriptor collection |
| --- | ---: | ---: |
| Compute | 4.50 µs | 3.12 µs |
| Two compute entry points | 8.83 µs | 7.25 µs |
| Dual-source fragment | 98.56 µs | 89.04 µs |

### Metal changes since PR #26

The installer can reproduce the [PR #26](https://github.com/mstits/FEONX2APPLE/pull/26) driver with `metal_driver_pr26`. The comparison programs exercise that version and the new one with the same synthetic inputs. Each count describes synthetic comparison scenarios.

| Comparison | Coverage on the M4 Max |
| --- | --- |
| [Submission](checks/metal_more_submit.sh) | 512 changes of submitter, visibility and counter batches, and delayed profile reports |
| [Sparse textures](checks/metal_more_texture.sh) | 1,280 traces with sparse tiles disabled and 1,280 enabled, including 2D, array and volume placements |
| [Shader resources](checks/metal_more_shader.sh) | 256 shader map reads and 2,048 registry states |
| [Pipeline warmup](checks/metal_more_pipeline.sh) | 768 sessions across foreground, background and automatic modes |
| [Resource bindings](checks/metal_more_binding.sh) | 1,024 cases of shadow validation, feedback, alias invalidation and mip selection |
| [Draw replay](checks/metal_more_replay.sh) | 24,576 rounds across ten draw routes |
| [Compute](checks/metal_more_compute.sh) | 2,048 checks of pipeline creation, render targets and queue ordering |
| [Presentation](checks/metal_more_present.sh) | 256 resets, captures and memory reports plus 1,024 crops |

The sparse texture and presentation tests accept `--metal` to exercise device objects. See the [hardware commands](../MIGRATION.md#where-to-continue). The translated compute test dispatched 400 distinct kernels on the M4 Max. Output and metadata matched for all 200 Maxwell and 200 Ampere programs.

### GPU profiler labels

When profiling is enabled, Metal can report a sampled frame after the submitter has started recording another one. [PR #26](https://github.com/mstits/FEONX2APPLE/pull/26) kept a working array and copied its labels into a new allocation at the end of each sample. [The Rust encoder](metal_m1_encode.rs) now hands the array to the completion handler. At 16,384 labels this eliminates a 1 MiB copy. The next frame uses the previous count as an allocation hint, rounded up to a power of two between 64 and 16,384 labels. If a larger initial allocation fails, the encoder retries with 64 labels.

The [comparison](checks/metal_more_submit.sh) checks 512 variations of thread ownership, visibility selection, deferred writes and sample completion. It records a replacement buffer before delivering the old callback and checks the previous frame’s contents. To repeat the timing run after setup on an M4 Max, use

```sh
FEO_CPU=apple-m4 FEO_BENCH=1 native/checks/metal_more_submit.sh
```

Each row gives the median CPU time per synthetic frame in microseconds. The harness alternates launch order across 20 pairs of processes. Each process warms up eight frames per size and takes ten measurements of repeated frames. Both versions must produce matching checksums. This timing includes allocation, writing synthetic labels, registering the callback and consuming the labels immediately. It excludes GPU queries, waiting for a fence, log output and presentation.

| Labels | PR #26 (µs) | Rust 1.95 (µs) | CPU time saved |
| ---: | ---: | ---: | ---: |
| 32 | 0.223 | 0.192 | 13.8% |
| 65 | 0.340 | 0.294 | 13.7% |
| 129 | 0.566 | 0.484 | 14.4% |
| 257 | 1.013 | 0.851 | 16.1% |
| 513 | 2.020 | 1.679 | 16.9% |
| 1,025 | 4.112 | 3.130 | 23.9% |
| 2,048 | 7.707 | 6.165 | 20.0% |
| 4,097 | 16.038 | 12.382 | 22.8% |
| 8,192 | 31.602 | 24.542 | 22.3% |
| 16,384 | 62.328 | 48.964 | 21.4% |

A separate run with Rust 1.100 reduced median CPU time by 12.4% to 24.1% across the same ten sizes.

The first version requested 2,048 labels for every new buffer. A 32-label sample took 258 ns against 223 ns for PR #26 during other builds. Using the previous sample size removed that extra cost in the repeated-size measurement. A frame that grows beyond the hint can still require a reallocation. These timings apply only to the optional GPU profiler.

### Metal render pass scan

The renderer checks shader eligibility once per program binding during depth lookahead. It also reuses attachment decisions when a draw only narrows the channel mask. A wider mask or a change to other relevant draw state forces a fresh decision. Runs of pool changes and viewport commands stay in the linear scan. Each record still counts against the command budget.

To compare the current renderer with the pinned engine and [PR #25](https://github.com/mstits/FEONX2APPLE/pull/25), run this after setup with that merge commit available locally.

```sh
FEO_CPU=apple-m4 FEO_BENCH=1 native/checks/metal_next_compute.sh
```

The harness compares 13,603 synthetic cases before timing. It links the earlier Rust scanner to its original pass wrappers and uses the same CPU fixtures for all three implementations. Each timing round checks the output checksum for every workload. The table shows median thread CPU time in nanoseconds per scan on an M4 Max over 200 rounds during other builds at [PR #26](https://github.com/mstits/FEONX2APPLE/pull/26). It excludes startup, GPU execution and presentation.

| Command pattern | Pinned engine | PR #25 | PR #26 | Reduction vs PR #25 |
| --- | ---: | ---: | ---: | ---: |
| Clipped draws | 1722.09 | 754.33 | 667.07 | 11.57% |
| Indexed draws | 1645.23 | 731.77 | 636.77 | 12.98% |
| Full draw records | 1648.67 | 757.42 | 644.57 | 14.90% |
| Channel mask changes | 3960.27 | 2044.10 | 957.61 | 53.15% |
| Color state changes | 3904.50 | 2204.22 | 1560.04 | 29.22% |
| Pool changes | 857.54 | 484.15 | 406.78 | 15.98% |
| Repeated draws | 1046.99 | 690.93 | 612.25 | 11.39% |
| Pool changes between draws | 2190.89 | 939.50 | 785.26 | 16.42% |
| Viewport changes | 2334.11 | 1455.20 | 1171.75 | 19.48% |
| Nested commands | 1929.49 | 1476.78 | 1403.21 | 4.98% |

The latest rerun checked the same 13,603 cases and measured all ten patterns again after the other suites finished. Median CPU time fell by 4.5% to 53.1% against PR #25. Clipped draws took 659.09 ns against 738.48 ns. These changes include the scanner improvements in PR #26.

The separate historical comparison below keeps the earlier pass wrappers fixed to isolate scanner changes. The median for 128 clipped draws previously rose from 1,259 ns in PR #21 to 1,397 ns in PR #22 during other builds.

Run on an idle M4 Max after setup with the PR #22 and #23 merge commits available in local Git history.

```sh
FEO_CPU=apple-m4 FEO_BENCH=1 native/checks/metal_pass.sh
```

The test checks 9,507 scenarios before timing. It rotates the pinned renderer, the scanners from PRs #21, #22 and #23, and the current implementation in balanced forward and reverse order. It reports unavailable baselines. Each of 200 rounds checks output checksums and measures thread CPU time for 25,000 clipped draw sets and 2,000 sets for each of nine other command patterns. Process startup and GPU work are outside the measurement.

### Commands and texture sampling

The Rust command reader walks linked NVN command lists. Scanning several commands per call reduces crossings between Objective-C and Rust. The texture sampler reads selected blocks directly from tiled images. It builds a 512-byte table of column offsets, processes eight samples per iteration and uses narrower strips for widely spaced samples.

The following M4 Max CPU measurements compare the integrated Rust implementations with the pinned renderer during other builds. The command and index tests use 200 alternating pairs. Timings vary with system load.

| Operation | Pinned median | Rust median |
| --- | ---: | ---: |
| Command lookahead, 64 scans | 285.62 µs | 260.23 µs |
| Single-step cursor, 64 scans | 47.33 µs | 49.56 µs |
| Index range scan | 0.700 ms | 0.327 ms |
| Cached index bounds | 0.944 ms | 0.766 ms |
| Sparse tile remap | 81.9 ns | 26.7 ns |
| Duplicate removal across 512 pages | 15.71 µs | 4.33 µs |
| Collect affected tiles | 38.19 µs | 7.63 µs |

The single-step cursor took about 5% longer. The bulk scan was faster in 199 of 200 pairs. Performance depends on how often replay can use the bulk path.

On Rust 1.95 and 1.100, the texture test ran 27 workloads with 256 alternating pairs for each of two baselines. It checked the result bytes and surrounding guard bytes. Sampling a 32×32 grid from a 512×512 RGBA8 texture was 1.64× faster than [PR #20](https://github.com/mstits/FEONX2APPLE/pull/20) for a repeated image and 1.37–1.41× faster for rotating images. A narrow 1×2048 input beat the previous Rust implementation but took about 16% longer than the pinned C path. These tests exclude GPU execution and presentation.

Run the optional comparisons at the repository root with PR #20 available in local Git history. Set `FEO_CPU=native` on other Apple silicon devices.

```sh
for name in bindings commands indices learning shader_map sparse; do
    FEO_BENCH=1 FEO_CPU=apple-m4 "native/checks/metal_$name.sh"
done
FEO_BENCH=1 FEO_CPU=apple-m4 native/checks/texture.sh
RUSTUP_TOOLCHAIN=1.100.0 FEO_BENCH=1 FEO_CPU=apple-m4 native/checks/texture.sh
```
