//! Install the native progress state machine in the pinned build driver.
//! Retain its watcher threads, RLock and Python console (including redirects).
use anyhow::{Context, Result, ensure};

const BINDINGS: &str = r#"    c = ctypes
    lib.feo_progress_open.argtypes, lib.feo_progress_open.restype = (), c.c_void_p
    lib.feo_progress_apply.argtypes = (c.c_void_p, c.c_char_p, c.c_int64, c.c_int64,
                                       c.c_double, c.c_double, c.c_char_p, c.c_int64, c.c_int64)
    lib.feo_progress_apply.restype = c.c_char_p
    lib.feo_progress_close.argtypes, lib.feo_progress_close.restype = (c.c_void_p,), None
"#;

const NATIVE: &str = r#"from weakref import finalize as _progress_finalize


class _ProgressStage:
    pstop = handle = None

    def __init__(self, lock, owner=None, token=None, name=''):
        self.lock, self.token, self.name = lock, token, name
        if owner:
            self.handle, self.apply = owner.handle, owner.apply
            _progress_finalize(self, owner.query, {'release': token}).atexit = False

    def query(self, request, prog=None, done=0, total=-1):
        with self.lock:
            if self.handle is None:
                lib = _driver_library()
                self.handle, self.apply = lib.feo_progress_open(), lib.feo_progress_apply
                _progress_finalize(self, lib.feo_progress_close, self.handle).atexit = False
            payload = None if request is None else json.dumps(request, allow_nan=False).encode()
            mode = prog.mode.encode() if prog else b''
            now, mono = time.time() if prog else 0., time.monotonic() if mode == b'json' else 0.
            if self.token is None: k, n = (prog.k, prog.n) if prog else (0, 0)
            else: mode, k, n = b'@' + mode, self.token, 0
            raw = self.apply(self.handle, mode, k, n, now, mono, payload, done, total)
            if raw is None: raise BuildError('Invalid progress request')
            return json.loads(raw) if raw else ()

    def __getattr__(self, key):
        if key not in ('step', 'done', 'total', 'unit', 'note', 'est'): raise AttributeError(key)
        return self.query({'read': key})


_metrics = _ProgressStage(threading.RLock())
def hms(s): return _metrics.query({'hms': int(s)})
def size_unit(v): return tuple(_metrics.query({'size_unit': v}))
def amount(v, unit=''): return _metrics.query({'amount': [v, unit]})


class Progress:
    ETA_WINDOW, POLL, JSON_INTERVAL = 60, 1.0, 0.5

    def __init__(self, mode='off'):
        self.mode, self.lock, self.cur, self.ticker, self.tstop = mode, threading.RLock(), None, None, None
        self._state = _ProgressStage(self.lock, token=0)

    def __getattr__(self, key):
        if key not in ('k', 'n', 'shown'): raise AttributeError(key)
        return self._state.query({'read': key})

    def plan(self, n): self._state.query({'plan': n})
    def add(self, n): self._state.query({'add': n})

    def stage(self, name, poll=None, step='', **kw):
        with self.lock:
            self.end()
            token, tick, rows = self._state.query({'begin': [name, step, kw]}, self)
            self.cur = _ProgressStage(self.lock, self._state, token, name)
            self._emit(rows)
            if tick and not self.ticker:
                self.tstop = threading.Event()
                self.ticker = threading.Thread(target=self._tick, args=(self.tstop,), daemon=True)
                self.ticker.start()
        if poll: self.watch(poll)

    def watch(self, poll):
        with self.lock:
            st = self.cur
            if not st: return
            if st.pstop: st.pstop.set()
            st.pstop = stop = threading.Event()
        if poll: threading.Thread(target=self._poll, args=(st, poll, stop), daemon=True).start()

    def set(self, done=None, total=None, step=None, unit=None, est=None, note=None):
        with self.lock:
            if not self.cur: return
            if (step is unit is est is note is None and type(done) is int and -(1<<63) <= done < 1<<63
                    and (total is None or type(total) is int and 0 <= total < 1<<63)):
                self._emit(self._state.query(None, self, done, -1 if total is None else total))
            else:
                update = dict(done=done, total=total, step=step, unit=unit, est=est, note=note)
                self._emit(self._state.query({'set': update}, self))

    def end(self, summary='', ok=True, warn=False):
        with self.lock:
            st, self.cur = self.cur, None
            if not st: return
            if st.pstop: st.pstop.set()
            self._emit(self._state.query({'end': [summary, ok, warn]}, self))

    def close(self, ok=True):
        with self.lock:
            self.end(ok=ok)
            if self.tstop: self.tstop.set()
            self.ticker = self.tstop = None

    def _count(self, st, unit=True): return st.query({'count': unit}, self)
    def _eta(self, st): return st.query('eta', self)
    def _fields(self, st): return tuple(st.query('fields', self))
    def _line(self, st, width): return st.query({'line': width}, self)

    def _emit(self, rows):
        for row in rows:
            if isinstance(row, dict): self._json(row)
            else: print(f'{row[0]}[{clock()}] {row[1]}', flush=True)

    def _json(self, obj):
        obj.setdefault('t', round(time.time(), 3))
        print(json.dumps(obj, ensure_ascii=False, allow_nan=False), flush=True)

    def event(self, ev, **fields):
        with self.lock:
            if self.mode == 'json': self._json({'ev': ev, **fields})

    def say(self, msg):
        with self.lock:
            if self.mode == 'json': self._json({'ev': 'say', 'msg': msg})
            else: self._out(str(msg))

    def _out(self, text):
        width = shutil.get_terminal_size((80, 24)).columns if self.mode == 'bar' and self.cur else 0
        print(self._state.query({'output': [text, width]}, self), end='', flush=True)

    def _draw(self): self._out(None)

    def _tick(self, stop):
        while not stop.wait(0.25 if self.mode == 'bar' and not in_ipython() else 1):
            with self.lock:
                if stop.is_set(): return
                if not self.cur: continue
                try:
                    if self.mode == 'bar': self._draw()
                    else: self._emit(self._state.query({'tick': BEAT}, self))
                except Exception: pass

    def _poll(self, st, poll, stop):
        while not stop.is_set():
            start, step = time.time(), st.step
            try: update = poll() or None
            except Exception: update = None
            with self.lock:
                if stop.is_set(): return
                wait, rows = st.query({'poll': [step, update, start, self.POLL]}, self)
                self._emit(rows)
            stop.wait(wait)


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    const FROM: &str = "def hms(s):";
    const TO: &str = "PROG = Progress()";
    const MARKER: &str = "# feo progress session ";
    ensure!(
        !driver.contains(MARKER)
            && driver.matches(FROM).count() == 1
            && driver.matches(TO).count() == 1,
        "Unexpected progress hooks"
    );
    let start = driver.find(FROM).context("Missing progress start")?;
    let stop = driver.find(TO).context("Missing progress boundary")?;
    ensure!(
        start < stop && driver[start..stop].contains("class Progress:"),
        "Invalid progress range"
    );
    const LIBRARY_END: &str = "    lib.feo_driver_formats.restype = ctypes.c_void_p\n";
    ensure!(
        driver.matches(LIBRARY_END).count() == 1,
        "Unexpected progress library hook"
    );
    let pos = driver
        .find(LIBRARY_END)
        .context("Missing progress library")?
        + LIBRARY_END.len();
    ensure!(pos > stop, "Unexpected progress library order");
    driver.insert_str(pos, BINDINGS);
    let stamp = crate::hash(include_bytes!("../../packer/src/driver_progress.rs"));
    driver.replace_range(start..stop, &format!("{MARKER}{stamp}\n{NATIVE}"));
    Ok(())
}
