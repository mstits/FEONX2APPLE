"""Silent differential test for the Rust capture callback and ring."""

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
import integrate_capture
import integrate_audio
sys.path.insert(0, str(NATIVE / "checks"))
from audio import build_audio


def check(tmp):
    host = tmp / "dm/host"
    shutil.copytree(ENGINE / "dm/host", host, ignore=shutil.ignore_patterns("gen", "build", "dmhost", "*.dSYM"))
    shutil.copytree(ENGINE / "dm/sanitizers", tmp / "dm/sanitizers")
    tests = host / "tests"
    lib, cpu, clang = build_audio(tmp)
    def observations(*extra):
        subprocess.run(["clang", *clang, "-O2", "-mcpu=" + cpu, "-Wall", "-Werror", "-I", tests,
                        NATIVE / "checks/capture_trials.c", *extra, "-o", tmp / "trials"], check=True)
        return subprocess.check_output([tmp / "trials"], timeout=30)

    reference = observations()
    integrate_capture.apply(tmp)
    integrate_audio.apply(tmp)
    result = observations("-DFEO_CHECK", lib)
    if not reference or reference != result:
        first = next((i for i, (a, b) in enumerate(zip(reference, result)) if a != b), len(result))
        raise AssertionError(f"Capture mismatch at byte {first}")
    print("Capture bit-exact, 200 trials × 6 rates × 4 channel layouts with 3 streams")
    print("SPSC concurrent wraparound passed with 100000 ordered samples")
    run = subprocess.run(["make", "-j2", "B=capture-tests", "CLANG=clang " + shlex.join([*clang, str(lib)]),
                          "audio-input", "audio-in"], cwd=tests,
                         env={k: v for k, v in os.environ.items() if not k.startswith("DM_")},
                         stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
    if run.returncode:
        print(run.stdout)
        run.check_returncode()
    for line in run.stdout.splitlines():
        if line.endswith("PASS"):
            print(line)


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="feo-input-") as scratch:
        check(Path(scratch))
