# Apple silicon porting checklist

The target is a Rust application and game host on Apple silicon macOS. The AppKit launcher is written in Rust. There is no Swift UI dependency. Keep the engine checkout separate and leave the patch queue intact. The installer prepares a disposable, pinned export.

## Measure what remains

The latest M4 Max inventory contains 44 C, 12 Objective-C, one C++ and four assembly objects. The 57 C-family units include partially ported files. Metal shaders and third-party codecs remain separate dependencies.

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

Rust handles guest thread initialization, the SDK worker lifecycle, gate stacks and SDK stack allocation. The staged 32-bit teardown resets the worker stack pool before another session. Rust also owns the account registry and guest account services, friends and offline service handlers, module diagnostics and the libc import table. The keyboard, profile database, local album and offline web session handlers are Rust. They use the existing Mac front end. The descriptor sampler starts at host entry only when `DM_FD_LOG` requests it. Haptics routing is Rust. The physical haptics backend, front end and much of the thread scheduler remain in the upstream host.

Use `native/force.rs` and `native/checks/stack_alloc.sh` for callbacks in the Mach-O `__DATA,swforce` section. Include tables in `REGISTRATIONS` so the linker retains them. Direct libc imports use `__DATA,swhle` and 16-byte entries. Check ordinary and guarded stacks. The service dispatcher reads a different section, `__DATA,swsf`. The installer and package test verify its four Rust registrations and the private audio entry form a contiguous array. The package test also checks the byte size of each of the three sections against the pinned inventory.

Rust supplies the shader translation-chain ID from the pinned header and handles the guest GLSLC callbacks. The Metal adapter redirects five pinned headers to Rust for pipeline formats, D16 clears, sampler borders, GPU clock policy and GPU memory maps. Header changes do not remove a linked object. The standalone C prewarm parser still uses inline format helpers. Most of `nvn_mtl.m`, the GL and Vulkan front ends and the SPIR-V adapter remain.

## Game preparation

The Rust packer validates NUP tables, resolves programs and update chains, stages control data, decodes selected files, builds and verifies filesystem images, writes survey manifests and stages add-ons. Full verification streams all records and reports damaged entries. Version extraction rechecks the selected program ID before touching the destination, even for a cache hit. It invalidates the previous extraction key under the output lock before publishing code. The folder scanner resolves flat, layered and two-program folders, including add-on ownership. For extracted folders, `dump-stage` validates the program ID, reuses identical modules and publishes changed code and metadata under a directory lock. It rejects output that overlaps a source RomFS, including a sibling program or underlying layer. The extracted-folder survey publishes a new directory after staging the executable files, NROs, control data and manifest. The prewarm merger preserves first-use order across plain and gzip lists. It warns and skips damaged inputs, including lists over 128 MiB stored or expanded.

Run these checks after setup.

```sh
cargo test --locked -p feo-pack
cargo test --locked --release -p feo-install --test selection -- --ignored --nocapture
native/checks/driver.sh
```

The selection test compares 316 synthetic layouts against the pinned Python implementation. It also checks a standalone sibling without control data and verifies compressed and raw packages with the Python Zstandard decoder disabled. This replaces the old Python-only missing-decoder expectation. The installed driver checks cover NUP, extracted folders and derived profiles.

The Python driver still coordinates the build, chooses the version and profile, reads some package metadata, packs RomFS images for folder inputs, rewrites guest modules and manages shader conversion and caches. The folder image writer and layer merge in `pack_dump.py` are next candidates for the Rust packer. Preserve automatic reuse and the image sidecars used for sibling programs and add-ons. Keep interoperability checks when replacing each step. Remove Python only after a normal Mac build can finish without importing or spawning it.

Synthetic packaging and a GPU round trip do not establish title compatibility. Keep package contents, personal settings, hardware logs and save data out of Git.
