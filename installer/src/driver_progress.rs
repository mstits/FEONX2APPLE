//! Install the native progress state machine in the pinned build driver.
//! Retain its watcher threads, RLock and Python console (including redirects).
use anyhow::{Context, Result, ensure};

const NATIVE: &str = r#"from functools import cache as _progress_cache
from weakref import finalize as _progress_finalize


@_progress_cache
def _progress_library():
    c = ctypes
    lib = c.CDLL(str(_FEO_PACK.with_name('libfeo_module.dylib')))
    lib.feo_progress_open.argtypes, lib.feo_progress_open.restype = (), c.c_void_p
    lib.feo_progress_apply.argtypes = (c.c_void_p, c.c_char_p, c.c_int64, c.c_int64,
                                       c.c_double, c.c_double, c.c_char_p, c.c_int64, c.c_int64)
    lib.feo_progress_apply.restype = c.c_char_p
    lib.feo_progress_close.argtypes, lib.feo_progress_close.restype = (c.c_void_p,), None
    return lib


class _ProgressStage:
    pstop = None

    def __init__(self, lock):
        lib = _progress_library()
        self.lock, self.apply, self.handle = lock, lib.feo_progress_apply, lib.feo_progress_open()
        # Never free a live watcher from an interpreter shutdown callback.
        _progress_finalize(self, lib.feo_progress_close, self.handle).atexit = False

    def query(self, request, prog=None, done=0, total=-1):
        with self.lock:
            payload = None if request is None else json.dumps(request, allow_nan=False).encode()
            mode, k, n = (prog.mode.encode(), prog.k, prog.n) if prog else (b'', 0, 0)
            now, mono = time.time() if prog else 0., time.monotonic() if mode == b'json' else 0.
            raw = self.apply(self.handle, mode, k, n, now, mono, payload, done, total)
            if raw is None: raise BuildError('Invalid progress request')
            return json.loads(raw) if raw else ()

    def __getattr__(self, key):
        if key not in ('step', 'done', 'total', 'unit', 'note', 'est'): raise AttributeError(key)
        values, done = self.query('inspect')
        return done if key == 'done' else values[key]


@_progress_cache
def _metrics(): return _ProgressStage(threading.RLock())


def hms(s): return _metrics().query({'hms': int(s)})
def size_unit(v): return tuple(_metrics().query({'size_unit': v}))
def amount(v, unit=''): return _metrics().query({'amount': [v, unit]})


class Progress:
    ETA_WINDOW, POLL, JSON_INTERVAL = 60, 1.0, 0.5

    def _emit(self, st, request, done=0, total=-1):
        for row in st.query(request, self, done, total):
            if isinstance(row, str): self._out(f'[{clock()}] {row}')
            else:
                for key in ('elapsed', 't'):
                    if key in row: row[key] = round(row[key], 3)
                self._json(row)

"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        ("def hms(s):", "    def __init__(self, mode='off'):", NATIVE),
        (
            "            self.k += 1; now = time.time()",
            "            self.set(**kw)",
            r#"            self.k += 1
            self.cur = _ProgressStage(self.lock)
            self.cur.name = name
            self._emit(self.cur, {'start': [name, step]})
"#,
        ),
        (
            "    def set(self, done=None, total=None, step=None, unit=None, est=None, note=None):",
            "    def _json(self, obj):",
            r#"    def set(self, done=None, total=None, step=None, unit=None, est=None, note=None):
        with self.lock:
            if not self.cur: return
            if (step is unit is est is note is None and type(done) is int and -(1<<63) <= done < 1<<63
                    and (total is None or type(total) is int and 0 <= total < 1<<63)):
                self._emit(self.cur, None, done, -1 if total is None else total)
            else:
                self._emit(self.cur, {'set': dict(done=done, total=total, step=step, unit=unit, est=est, note=note)})

"#,
        ),
        (
            "            if self.mode == 'json':\n                self._json_progress(st, force=True)",
            "    def event(self, ev, **fields):",
            "            self._emit(st, {'end': [summary, ok, warn]})\n\n",
        ),
        (
            "    def _count(self, st, unit=True):",
            "    def _out(self, text):",
            r#"    def _count(self, st, unit=True): return st.query({'count': unit}, self)
    def _eta(self, st): return st.query('eta', self)
    def _fields(self, st): return tuple(st.query('fields', self))
    def _line(self, st, width): return st.query({'line': width}, self)

"#,
        ),
        (
            "                    elif self.mode == 'json': self._json_progress(st)",
            "                except Exception: pass",
            "                    else: self._emit(st, {'tick': BEAT})\n",
        ),
    ] {
        ensure!(
            driver.matches(start).count() == 1,
            "Unexpected progress hook {start}"
        );
        let at = driver.find(start).context("Missing progress hook")?;
        let to = at
            + driver[at..]
                .find(end)
                .context("Missing progress boundary")?;
        driver.replace_range(at..to, replacement);
    }
    Ok(())
}
