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

## Host and Metal comparisons

The service checks cover all 41 account handlers, 51 friends handlers, 98 offline handlers and 63 libc entries. The friends checks include 400 contention trials that require wait and resume notifications around contested SDK event creation. Other fixtures exercise the Mach-O dispatcher, offline Bluetooth, HID and infrared requests, SDK worker lifetimes, error dialogs, stack guards, touch and gesture histories. Synthetic callbacks cover these paths without pairing a device or launching a game.

The keyboard checks cover 1,024 simulated input scenarios and 8,448 encoding cases. The offline web checks exercise simultaneous starts, session teardown and callback ordering with a simulated viewer. The profile fixtures use temporary databases. Album checks encode synthetic pixel arrays and compare the decoded output across image sizes and orientations. No screen capture, network session or personal file is required.

The guarded stack tests exercise 512 calls across eight workers and check that a thread exiting on its own stack survives concurrent cleanup. The time tests compare 1,536 requests across UTC, New York and a fixed clock. The texture pool tests use 256 synthetic launches with 32 updates each, including a value split across protected pages.

The Metal replay map checks exercise 114,688 paired operations. The texture hash checks compare 2,120 ranges. On M4 Max the Metal comparisons matched 1,042 fragment depths through both clear paths and passed 1,298 pipeline checks across two encoder modes and both compiler paths. The border fixture checks the corrections in a synthetic shader. The memory map test covers 512 randomized inputs plus boundaries. The clock policy test compares 196,608 steps in 256 synthetic histories. These timing inputs do not measure GPU power.

## Updating the engine

Keep the existing patch queue and run `./tools/feo check` for queue or pin changes. Review the new tree and adapters before updating `native/engine-id`, the export pins in `installer/src/export.rs` and the component digests. Review ABI sizes and alignments at every interface. Rerun the comparison, host and package suites after the update.

The service mixer comparison uses 200 alternating timed pairs of 16 frames each. The differential tests cover 200 randomized mix graphs at each of 32 and 48 kHz and 200 cases each for PCM8, PCM16 and ADPCM. Each case runs for three successive frames and compares mix buffers, output and state. As in the pinned engine, delay, reverb and biquad effects on this path pass through the dry signal.
