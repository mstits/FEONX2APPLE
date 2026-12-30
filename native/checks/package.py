"""Package a synthetic Mac app with the installed host. Never launch the app."""
import argparse
from hashlib import sha256
import os
from pathlib import Path
import plistlib
import re
import shutil
import subprocess
import tempfile


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def check(base: Path, work: Path, trials: int):
    # Resolve once so an atomic runtime update cannot mix different installations.
    runtime = (base / "runtime").resolve(strict=True)
    host = runtime / "dm/host/gen/dmhost"
    archive_name = (runtime / ".feo-library").read_text().strip()
    require(re.fullmatch(r"feo-[0-9a-f]{24}\.a", archive_name), "Invalid library marker")
    lib = runtime / "dm/host" / archive_name
    require(f"feo-{sha256(lib.read_bytes()).hexdigest()[:24]}.a" == archive_name,
            "Rust archive differs from installation marker")
    for directory in ("home", "tmp", "romfs", "modules", "profile", "fonts"):
        (work / directory).mkdir()
    env = dict(HOME=str(work / "home"), TMPDIR=str(work / "tmp"), LANG="en_US.UTF-8",
               PATH="/usr/bin:/bin:/usr/sbin:/sbin")

    def run(*command, expect_success=True):
        proc = subprocess.run(command, cwd=work, env=env, stdin=subprocess.DEVNULL,
                              stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                              text=True, timeout=180)
        if (proc.returncode == 0) != expect_success:
            raise RuntimeError(f"{Path(command[0]).name} returned {proc.returncode}: {proc.stdout[-2000:]}")
        return proc.stdout

    def symbols(path):
        return set(re.findall(r"\bT _([A-Za-z0-9_]+)$", run("/usr/bin/nm", "-gU", path), re.M))

    # Keep the real host, but exclude any profile beside it. The test module
    # and marker are deliberately inert. No real code or game inputs are loaded.
    shutil.copy(host, work / "dmhost")
    (work / "modules/main.patched.bin").write_bytes(b"FEONX synthetic module")
    (work / "modules/main.fixups.tsv").write_text("# empty\n")
    (work / "romfs/fixture.txt").write_text("FEONX synthetic data\n")
    app = work / "Synthetic Host.app"
    pack = [base / "python/bin/python3", "-IB", runtime / "dm/mac/pack_app.py", app,
            "--host", work / "dmhost", "--patched", work / "modules", "--romfs", work / "romfs",
            "--msl", "", "--tables", work / "profile", "--font", work / "fonts",
            "--title-id", "0100000000000000", "--name", "Synthetic Host",
            "--bundle-id", "org.example.feonx.smoke", "--prewarm-upload-url", "",
            "--marker", "fixture.txt", "--sign", "-"]
    run(*pack)
    contents = app / "Contents"
    info = plistlib.loads((contents / "Info.plist").read_bytes())
    require(info["CFBundleExecutable"] == "nxnative" and info["CFBundlePackageType"] == "APPL"
            and info["CFBundleIdentifier"] == "org.example.feonx.smoke", "Wrong app metadata")
    packed = contents / "MacOS/dmhost"
    for executable in (contents / "MacOS/nxnative", packed):
        require(executable.is_file() and not executable.is_symlink() and os.access(executable, os.X_OK),
                f"Expected executable {executable.name}")
        run("/usr/bin/lipo", "-verify_arch", "arm64", executable)
        require("Signature=adhoc" in run("/usr/bin/codesign", "-dv", executable),
                f"Expected an ad hoc signature for {executable.name}")
    verify = ["/usr/bin/codesign", "--verify", "--strict", "--deep", app]
    run(*verify)
    require(run("/usr/bin/dwarfdump", "--uuid", packed).split()[1] ==
            run("/usr/bin/dwarfdump", "--uuid", host).split()[1], "Wrong host UUID")
    frameworks = run("/usr/bin/otool", "-L", packed)
    for name in ("Metal", "CoreAudio"):
        require(f"/{name}.framework/" in frameworks, f"Missing {name} linkage")
    kernels = {"feo_audio_fold", "feo_audio_sink", "feo_index", "feo_trailer",
               "motion_update", "front_mac_pick_screen", "nvn_tex_layout", "nvn_deswizzle",
               "nvn_fmt_to_mtl", "rb_swap_rows", "rgb3_expand_rows", "rgb3_pack_rows",
               "arch_trim", "feo_metal_plan", "feo_capture_process", "feo_profile",
               "key_state_event", "nvn_link_drain_next", "nvn_geo_assemble", "nvn_expand_primitive"}
    # Apple's nm cannot necessarily decode the Rust standard library's LLVM
    # bitcode. Inspect just the native object emitted for our own crate.
    members = run("/usr/bin/ar", "t", lib).splitlines()
    exported = set()
    for member in members:
        if re.fullmatch(r"libfeo[.a-zA-Z0-9_-]*\.rcgu\.o", member):
            run("/usr/bin/ar", "x", lib, member)
            exported.update(symbols(work / member))
    missing = kernels - (symbols(packed) & exported)
    require(not missing, f"Missing Rust kernels: {sorted(missing)}")
    require("reused (inputs unchanged)" in run(*pack), "Identical inputs failed to reuse bundle")
    print(f"Ad hoc arm64 bundle, {len(kernels)} linked kernels, Metal, CoreAudio and warm reuse passed", flush=True)

    # Verify both the main seal and nested data seal against distinct one-byte
    # mutations. Always restore the fixture and recheck the complete signature.
    paths = [contents / "Resources/dm/main.patched.bin",
             contents / "PlugIns/GameData.bundle/Contents/Resources/romfs/fixture.txt"]
    for i in range(trials):
        path = paths[i % len(paths)]
        original = path.read_bytes()
        changed = bytearray(original)
        changed[(i // 2) % len(original)] ^= 1 + (i // 2) % 255
        try:
            path.write_bytes(changed)
            run(*verify, expect_success=False)
        finally:
            path.write_bytes(original)
        run(*verify)
    print(f"Rejected {trials} modified bundles and accepted {trials} restored bundles")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--base", type=Path, default=Path.home() / "Library/Application Support/NX2AppleRust")
    parser.add_argument("--trials", type=int, default=200)
    args = parser.parse_args()
    require(args.trials > 0, "Specify one or more trials")
    with tempfile.TemporaryDirectory(prefix="feo-pack-") as folder:
        check(args.base.resolve(), Path(folder).resolve(), args.trials)
