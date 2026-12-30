"""Compare synthetic controller and keyboard sequences without physical devices."""

import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys
import tempfile

NATIVE = Path(__file__).resolve().parents[1]
ENGINE = NATIVE.parent / "engine"
sys.path.insert(0, str(NATIVE))
import integrate_mapping


def check(tmp):
    cpu = os.environ.get("FEO_CPU", "native")
    host = tmp / "dm/host"
    shutil.copytree(ENGINE / "dm/host", host, ignore=shutil.ignore_patterns("gen", "build", "dmhost", "*.dSYM"))
    shutil.copytree(ENGINE / "dm/sanitizers", tmp / "dm/sanitizers")
    tests = host / "tests"
    lib = tmp / "libmapping.a"
    subprocess.run(["rustc", "--edition=2024", "--crate-type=staticlib", "-Dwarnings", "-O",
                    "-Cpanic=abort", "-Ctarget-cpu=" + cpu, NATIVE / "mapping.rs", "-o", lib], check=True)

    def trials(*extra):
        subprocess.run(["clang", "-Wall", "-Werror", "-O2", "-mcpu=" + cpu, "-I", host,
                        NATIVE / "checks/mapping_trials.c", *extra, "-o", tmp / "run"], check=True)
        return subprocess.check_output([tmp / "run"], stderr=subprocess.DEVNULL)

    reference = trials()
    integrate_mapping.apply(tmp)
    if trials() != reference:
        raise AssertionError("Standalone C map behavior changed")
    results = trials("-DFEO_HOST", lib)
    if not reference or results != reference:
        first = next((i for i, (a, b) in enumerate(zip(reference, results)) if a != b), len(results))
        raise AssertionError(f"Mapping mismatch at byte {first}")
    print("200 map sequences, 51200 key transitions and gamepad masks matched the C host")
    cases = ["check/" + name for name in ("t_input_map", "t_pad_apple", "t_kbd_hid_mac")]
    subprocess.run(["make", "-sj3", "B=check", "CLANG=clang -DFEO_HOST " + shlex.quote(str(lib)),
                    *cases], cwd=tests, check=True)
    for case in cases:
        proc = subprocess.run([tests / case], stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        if proc.returncode:
            print(proc.stdout)
            proc.check_returncode()
        print(case, "passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="feo-map-") as work:
        check(Path(work))
