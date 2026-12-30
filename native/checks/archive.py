#!/usr/bin/env python3
"""Compare the Rust host to the pinned trimmer on synthetic Metal caches."""
import ctypes
import importlib.util
import os
from pathlib import Path
import random
from statistics import median
import subprocess
import struct
import sys
from tempfile import TemporaryDirectory
from time import perf_counter_ns

ROOT = Path(__file__).resolve().parents[2]
DM = ROOT / 'engine/dm'
CPU = os.environ.get('FEO_CPU', 'native')
sys.dont_write_bytecode = True
spec = importlib.util.spec_from_file_location('offline', DM / 'tools/tests/test_pso_offline.py')
offline = importlib.util.module_from_spec(spec)
spec.loader.exec_module(offline)
fixture = offline.ArchiveTrim


def load(path):
    lib = ctypes.CDLL(str(path))
    lib.arch_trim.argtypes = (ctypes.c_char_p, ctypes.c_char_p)
    lib.arch_trim.restype = ctypes.c_char_p
    return lib


def run(work):
    c, rs = work / 'reference.dylib', work / 'rust.dylib'
    subprocess.run(['clang', '-O2', '-mcpu=' + CPU, '-dynamiclib',
                    DM / 'gfx/nvn/nvn_arch_trim.c', '-o', c], check=True)
    subprocess.run(['rustc', '--edition=2024', '--crate-type=cdylib', '-O',
                    '-Cpanic=abort', '-Ctarget-cpu=' + CPU, ROOT / 'native/archive.rs', '-o', rs], check=True)
    ref, rust = load(c), load(rs)
    for name in ('test_arch_trim_strips_air_and_wrapper', 'test_arch_trim_refuses_unexpected_layouts'):
        case = fixture(name)
        case._lib = lambda: rust
        case.debug()

    src = work / 'synthetic.mtl4a'
    dst = work / 'trim.tmp'
    src_bytes, dst_bytes = os.fsencode(src), os.fsencode(dst)
    rng = random.Random(8012)
    timings = [[], []]

    def compact(lib, expect_ok):
        start = perf_counter_ns()
        why = lib.arch_trim(src_bytes, dst_bytes)
        elapsed = perf_counter_ns() - start
        if expect_ok:
            assert why is None, why
            result = dst.read_bytes()
            dst.unlink()
            return elapsed, result
        assert why and not dst.exists(), why
        return why

    for i in range(200):
        libs = [fixture._mtlb29(air_bytes=rng.randbytes(rng.randrange(16, 16384)),
                                tail=rng.randbytes(rng.randrange(128)),
                                fn_extra=offline.tag(b'LAYR', b'\x01') if i % 3 else b'')
                for _ in range(1 + i % 8)]
        data = fixture._archive(libs, wrapped=bool(i % 2))
        # Scramble only the metadata rows. Source libraries stay physically
        # ordered, and the emitted table must retain its original row order.
        if len(libs)>1:
            offset = struct.unpack_from('>I',data,16)[0] if i % 2 else 0
            note = offset + data[offset:].index(b'AIR_METALLIB')
            pair = offset + struct.unpack_from('<Q',data,note+16)[0]
            table = offset + struct.unpack_from('<Q',data,pair)[0]
            rows = [data[t:t+40] for t in range(table, table+40*len(libs),40)]
            rng.shuffle(rows)
            data = data[:table]+b''.join(rows)+data[table+40*len(libs):]
        src.write_bytes(data)
        results = []
        for index in (i % 2, 1 - i % 2):
            ns, out = compact((ref, rust)[index], True)
            timings[index].append(ns)
            results.append(out)
        assert results[0] == results[1] and src.read_bytes() == data
        # Every final library or wrapped slice must fit within the input.
        src.write_bytes(data[:rng.randrange(1, len(data))])
        compact(ref, False)
        compact(rust, False)
        # The copy may already be partially written when a late record fails.
        broken = bytearray(data)
        at = broken.index(b'MDSZ') + 6
        struct.pack_into('<Q',broken,at,(1<<64)-1)
        src.write_bytes(broken)
        compact(ref, False)
        compact(rust, False)

    # A failed open must never overwrite, follow or remove an existing path.
    src.write_bytes(data)
    assert rust.arch_trim(src_bytes, src_bytes)
    dst.symlink_to(src)
    assert rust.arch_trim(src_bytes, dst_bytes) and dst.is_symlink()
    dst.unlink()
    dst.write_bytes(b'preserve')
    assert rust.arch_trim(src_bytes, dst_bytes)
    assert dst.read_bytes() == b'preserve' and src.read_bytes() == data
    dst.unlink()
    assert rust.arch_trim(None, dst_bytes) and rust.arch_trim(src_bytes, None)
    pipe = work / 'pipe'
    os.mkfifo(pipe)
    assert rust.arch_trim(os.fsencode(pipe),dst_bytes) and not dst.exists()
    link = work / 'link'
    link.symlink_to(src)
    assert rust.arch_trim(os.fsencode(link),dst_bytes) and not dst.exists()
    # Every 64-bit field of a Metal library is bounded before use.
    valid = fixture._archive([fixture._mtlb29()])
    start = valid.index(b'MTLB')
    for i in range(9):
        bad = bytearray(valid)
        struct.pack_into('<Q',bad,start+16+i*8,2**64-1)
        src.write_bytes(bad)
        compact(rust,False)
    print('Metal cache checks passed: upstream fixtures, 200 paired trims, '
          '200 rejected truncations, 200 rejected records, output collision and null paths')
    print('Median end-to-end trim including file creation (microseconds): '
          f'C {median(timings[0])/1000:.2f}, Rust {median(timings[1])/1000:.2f}')


if __name__ == '__main__':
    with TemporaryDirectory() as tmp:
        run(Path(tmp))
