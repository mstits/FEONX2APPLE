//! Keep the pinned driver's Package objects and inspection API. Selection,
//! packing and verification never need the Python directory or file lists.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, body) in [
        (
            "import argparse, hashlib, io, mmap, os, shutil, struct, sys",
            "from pathlib import Path",
            "import argparse, json, mmap, shutil, struct, subprocess, sys, tempfile\nfrom contextlib import contextmanager\nfrom functools import cached_property\n",
        ),
        (
            "class Package:",
            "def image(v):",
            r#"class Package:
    def __init__(self, nup, index, rec):
        self.nup, self.index = nup, index
        vars(self).update(rec)
        self._meta_reported = self.partial = False
        self.under = None

    def meta(self, *, say=None):
        with self.nup._stream('meta', self.index) as data:
            header = data.readline()
            if header:
                records, warnings = json.loads(header)
                result = {t: data.read(size) for t, size in records}
        if not header or any(len(result[t]) != size for t, size in records):
            raise Error('Incomplete NUP metadata response')
        if say is not None and not self._meta_reported:
            for message in warnings: say(f'{self.name}: {message}')
            self._meta_reported = True
        return result


"#,
        ),
        ("def _valid_child_name(", "class Nup:", ""),
        (
            "    def _read(self):",
            "    def close(self):",
            r#"    def _read(self):
        summary, packages = _feo_run('nup-index', self.path, [])
        sha, uuid, self.blob, self.ndirs, self._count, self._bytes = summary
        self.toc_sha, self.uuid = bytes.fromhex(sha), bytes.fromhex(uuid)
        self.packages = [Package(self, i, rec) for i, rec in enumerate(packages)]

    def _query(self, kind, *args):
        return _feo_run('nup-index', self.path, [self.toc_sha.hex(), kind, *map(str, args)])

    @cached_property
    def dirs(self):
        return [(bytes.fromhex(n), f, c) for n, f, c in self._query('dirs')]

    @cached_property
    def files(self):
        return [(bytes.fromhex(n), s, bytes.fromhex(h), o, l, c) for n, s, h, o, l, c in self._query('files')]

    @cached_property
    def slots(self):
        return tuple(self._query('slots'))

"#,
        ),
        (
            "    def tree_bytes(self, d):",
            "class Game:",
            r#"    def tree_bytes(self, d):
        return self._query('tree', d)

    READ_CHUNK = 4 << 20
    DECODE_CHUNK = 1 << 20

    @contextmanager
    def _stream(self, mode, *args):
        cmd = [Path(__file__).resolve().parents[1] / 'dm/mac/feo-pack', 'nup-index', self.path,
               self.toc_sha.hex(), mode, *map(str, args)]
        with tempfile.TemporaryFile() as errors:
            try: proc = subprocess.Popen(cmd, stdout=subprocess.PIPE, stderr=errors)
            except OSError as e: raise Error(str(e)) from e
            with proc:
                yield proc.stdout
                if proc.wait():
                    errors.seek(0)
                    raise Error(errors.read().decode(errors='replace').strip().removeprefix('Error: ') or 'NUP read failed')

    def copy(self, i, out):
        total = 0
        with self._stream('copy', i) as stream:
            while chunk := stream.read(self.DECODE_CHUNK):
                out.write(chunk)
                total += len(chunk)
        return total

    def read(self, i):
        with self._stream('copy', i) as stream: return stream.read()

    def head(self, i, n=32):
        with self._stream('head', i, n) as stream: return stream.read()


"#,
        ),
        (
            "def require_code(k):",
            "def exefs(k, dst, expected=None):",
            r#"def require_code(k):
    if k._npdm is None: raise Error(f'{k.name}: no exefs/main and exefs/main.npdm')
    return k._npdm


"#,
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Unexpected NUP hook {start}"
        );
        let from = script.find(start).unwrap();
        let to = from
            + script[from..]
                .find(end)
                .context("Missing NUP hook boundary")?;
        script.replace_range(from..to, body);
    }
    for (old, new) in [
        (
            "from decomp import lz4_block, zstd_mod",
            "from decomp import zstd_mod",
        ),
        (
            "# Compressed files need the corresponding module: compression.zstd (Python 3.14+) or backports.zstd for zstd, lz4 for LZ4B.",
            "# feo-pack reads and verifies all NUP codecs. zstd remains available to tools that write synthetic containers.",
        ),
        (
            "if mode in ('nup-scan', 'nup-control', 'nup-label'):",
            "if mode in ('nup-index', 'nup-scan', 'nup-control', 'nup-label'):",
        ),
        (
            "{len(c.files):,} files, {sum(f[1] for f in c.files)",
            "{c._count:,} files, {c._bytes",
        ),
        (
            "total = sum(len(c.files) for c in n.nups)",
            "total = sum(c._count for c in n.nups)",
        ),
    ] {
        ensure!(
            script.matches(old).count() == 1,
            "Unexpected NUP anchor {old}"
        );
        *script = script.replacen(old, new, 1);
    }
    Ok(())
}
