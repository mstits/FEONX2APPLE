# FEONX2APPLE for Mac

A Rust and AppKit launcher for Apple silicon. Build from an extracted game folder or start an existing nxnative Mac app. The launcher has no web view, updater, accounts, cloud sync, telemetry or embedded emulator. The separate [nxnative engine](https://github.com/seedds/nxnative) handles game execution, Metal rendering and CoreAudio output.

## Run locally

Use an Apple silicon Mac with macOS 14 or newer, current Rust, Xcode with the Metal toolchain, Python 3.14, glslang, zstd and XcodeGen. Some engine tools need a .NET SDK. Specific games and engine features can require newer system software.

```sh
git config core.hooksPath .githooks
./package.sh
./setup.sh
open dist/FEONX2APPLE.app
```

Packaging builds an ad hoc signed local app. Setup fetches the pinned engine, applies the existing patch queue and installs the build tools in a private virtual environment. Skip setup if you only launch existing Mac builds. Setup requires network access. The app never runs setup automatically.

## Build and play

1. Choose **Build from Folder**. Supply a trusted, already extracted game you own. The folder must contain `exefs/main`, `exefs/main.npdm` and `romfs/`, either directly or under `base/`. The launcher has no key import or encrypted package workflow.
2. Leave **Precompile Metal pipelines** enabled to ask the engine to build supported pipeline archives ahead of time. Turn it off to defer that work. Results depend on the game and GPU.
3. **Open Games** shows each build in its own timestamped folder with a private log. Cancelling signals the build process group, then forces remaining group members to exit after two seconds. Partial builds stay on disk for inspection.
4. Choose **Play** and select a trusted Mac app. Close any running copy before changing the Metal HUD or mute setting. macOS can reactivate an existing process with its original settings. **Refresh** reads the default CoreAudio output and GPU. The buffer time is the length of one audio buffer, not measured end-to-end latency.

The local data folder is `~/Library/Application Support/NX2AppleRust/`. Keep the engine, Python environment and cache private. The cache is reused between builds. Logs may contain local paths. Games and build artifacts can consume many gigabytes. The engine manages game saves separately.

## Trust and limitations

Builds execute third-party tools and may run game code. Use only trusted inputs, including nested files. The launcher checks the engine version marker, bundle entry point and code signature. The marker is a compatibility check. Ad hoc signatures detect changes but do not authenticate a publisher. The launcher and engine are unsandboxed. This build has no Developer ID signature or notarization.

This fork replaces the desktop front ends and removes the mobile shell. The external engine still includes shared platform code, Python tools and native C and Swift components. The Rust app requests the mac-app target exclusively. It does not implement every upstream feature. Keep upstream game data, keys and logs outside this repository.

## Check the build

```sh
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
python3 -m unittest discover tools/tests
./package.sh
dist/FEONX2APPLE.app/Contents/MacOS/nx2apple --smoke-test
```

After setup, run `cargo test --locked -- --include-ignored` on a Mac with Metal and a default audio output. This adds a GPU submission and an invalid input test against the installed engine. It does not exercise a commercial game.
