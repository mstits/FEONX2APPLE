"""Run the silent host audio suite and 200 deterministic trials per audio path."""

from pathlib import Path
import os
import shlex
import shutil
import subprocess
import sys
import tempfile

NATIVE = Path(__file__).resolve().parents[1]
ENGINE = NATIVE.parent / "engine"
sys.path.insert(0, str(NATIVE))
import integrate_audio as dsp


def reference(host: Path):
    """Compile the pinned upstream arithmetic unchanged, outside the checkout."""
    renderer = (host / "hle_audren.c").read_text()
    device = (host / "hle_audio.c").read_text()
    fir = renderer[renderer.index("enum { RS_T = 16 };"):renderer.index("static int capture(")]
    mix = renderer[renderer.index("            // Channel order front-left"):renderer.index("            atomic_fetch_add(&a->frames")]
    fold = device[device.index("        for (uint64_t i = 0; i < n; i++) {\n            const int16_t *p = scratch"):]
    fold = fold[:fold.index("        frames -= n;")]
    return """
#include <stdint.h>
#include <math.h>
#include <string.h>
enum { FRAME_MAX = 1024, DM_AUDIO_SINK_CHANNELS = 8 };
typedef struct { int32_t up_buf[8*(15+1024)]; uint32_t up_pos; } ar_t;
""" + dsp.DEVICE_ABI + dsp.SINK_ABI.split("// The layout tests")[0] + fir + """
__attribute__((noinline))
static uint32_t reference_mix(ar_t *a, const int32_t *const *ch, uint32_t k,
        uint32_t samples, uint32_t rate, int16_t *dst, uint32_t *nonzero) {
""" + mix + """
    *nonzero = !!loud;
    return nout;
}
__attribute__((noinline))
static void reference_fold(const int16_t *scratch, int16_t *out, size_t n) {
    enum { CF = 32768, CC = 23167, CL = 8224, CB = 23167 };
""" + fold + """
}
"""


def build_audio(tmp):
    """Optional cross-language sanitizers need Rust nightly and matching LLVM clang on PATH."""
    cpu = os.environ.get("FEO_CPU", "native")
    sanitizer = os.environ.get("FEO_SANITIZER", "")
    if sanitizer not in ("", "address", "thread"):
        raise ValueError("FEO_SANITIZER should be address or thread")
    clang = ["-fsanitize=" + sanitizer, "-g"] if sanitizer else []
    (tmp / "lib.rs").write_text("mod capture; mod audio;\n")
    for name in ("audio.rs", "capture.rs"):
        shutil.copyfile(NATIVE / name, tmp / name)
    if sanitizer == "thread":
        # A TSan binary must link a TSan-instrumented standard library.
        target = "aarch64-apple-darwin"
        (tmp / "Cargo.toml").write_text("""[package]
name="audio_check"
edition="2024"
version="0.1.0"
[lib]
path="lib.rs"
crate-type=["staticlib"]
[profile.dev]
panic="abort"
opt-level=1
""")
        subprocess.run(["cargo", "+nightly", "build", "-q", "-Zbuild-std=std,panic_abort", "--target", target],
                       cwd=tmp, check=True, env=dict(os.environ, CARGO_TARGET_DIR=str(tmp / "target"),
                                                   RUSTFLAGS="-Zsanitizer=thread"))
        return tmp / "target" / target / "debug/libaudio_check.a", cpu, clang
    rust = ["+nightly", "-Zsanitizer=address"] if sanitizer else []
    lib = tmp / "audio.a"
    subprocess.run(["rustc", *rust, "--crate-type=staticlib", "--edition=2024", "-Cpanic=abort", "-Ctarget-cpu=" + cpu,
                    "-Copt-level=3", "-Dwarnings", tmp / "lib.rs", "-o", lib], check=True)
    return lib, cpu, clang


def check(tmp: Path):
    host = tmp / "dm/host"
    shutil.copytree(ENGINE / "dm/host", host, ignore=shutil.ignore_patterns("gen", "build", "dmhost", "*.dSYM"))
    shutil.copytree(ENGINE / "dm/sanitizers", tmp / "dm/sanitizers")
    reference_c = reference(host)
    # A whitespace-only upstream change invalidates the pin. Fail before
    # either of the two compilation units is modified.
    candidate = host / "hle_audren.c"
    trusted = candidate.read_bytes()
    original_device = (host / "hle_audio.c").read_bytes()
    candidate.write_bytes(trusted + b" ")
    try:
        dsp.apply(tmp)
    except ValueError:
        if (host / "hle_audio.c").read_bytes() != original_device:
            raise AssertionError("Partial integration after pin mismatch")
    else:
        raise AssertionError("Modified renderer accepted")
    candidate.write_bytes(trusted)
    dsp.apply(tmp)
    lib, cpu, clang = build_audio(tmp)
    (tmp / "reference.h").write_text(reference_c)
    subprocess.run(["clang", *clang, "-O2", "-mcpu=" + cpu, "-Wall", "-Werror", "-I", tmp, NATIVE / "checks/audio_trials.c",
                    lib, "-o", tmp / "trials"], check=True)
    subprocess.run([tmp / "trials"], check=True)
    # t_audio_device mocks the AudioUnit and device property API. Avoid
    # t_audio and t_audio_live, which open an actual output route.
    run = subprocess.run(["make", "-j4", "B=audio-tests", "CLANG=clang " + shlex.join([*clang, str(lib)]),
                          "audren-layout", "audren-work", "audio-device", "run-audio-aux"],
                         cwd=host / "tests", env={k: v for k, v in os.environ.items() if not k.startswith("DM_")},
                         stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if run.returncode:
        print(run.stdout)
        run.check_returncode()
    for line in run.stdout.splitlines():
        if line.startswith(("audio callback statistics:", "SPSC:", "audren stereo:")):
            print(line)
    print("Audio renderer, mocked CoreAudio device and silent stream tests passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="feo-audio-") as scratch:
        check(Path(scratch))
