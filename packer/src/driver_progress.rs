//! Build progress for the installed Mac driver. A session owns numbering,
//! redraw, sample history and polling decisions. Python keeps the callable,
//! watcher wakeups and redirected stdout, including replaceable clocks.
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    ffi::{CStr, c_char},
    panic::{AssertUnwindSafe, catch_unwind},
    ptr,
};

const WINDOW: f64 = 60.0;
const INTERVAL: f64 = 0.5;

fn hms(seconds: i64) -> String {
    let h = seconds.div_euclid(3600);
    let m = seconds.rem_euclid(3600) / 60;
    let s = seconds.rem_euclid(60);
    if h == 0 {
        format!("{m}:{s:02}")
    } else {
        format!("{h}:{m:02}:{s:02}")
    }
}

fn size_unit(bytes: i64) -> (&'static str, i64) {
    if bytes >= 1 << 30 {
        ("GB", 1 << 30)
    } else if bytes >= 1 << 20 {
        ("MB", 1 << 20)
    } else {
        ("KB", 1 << 10)
    }
}

fn grouped(value: i64) -> String {
    let mut text = value.to_string();
    let mut digits = text.len() - usize::from(value < 0);
    while digits > 3 {
        digits -= 3;
        text.insert(digits + usize::from(value < 0), ',');
    }
    text
}

fn joined(parts: &[&str], separator: &str) -> String {
    let mut out = String::new();
    for part in parts.iter().filter(|part| !part.is_empty()) {
        if !out.is_empty() {
            out.push_str(separator);
        }
        out.push_str(part);
    }
    out
}

#[derive(Default, Deserialize)]
struct Update {
    done: Option<i64>,
    total: Option<i64>,
    step: Option<String>,
    unit: Option<String>,
    est: Option<bool>,
    note: Option<String>,
}

#[derive(Clone, Default, PartialEq, Serialize)]
struct Step {
    step: String,
    total: Option<i64>,
    unit: String,
    est: bool,
    note: String,
}

#[derive(Default)]
struct Stage {
    name: String,
    step: Step,
    started: f64,
    beat: f64,
    samples: VecDeque<(f64, i64)>,
    sent: Option<(Step, Option<i64>, f64, bool)>,
}

#[derive(Clone, Copy)]
struct Clock<'a> {
    mode: &'a [u8],
    k: i64,
    n: i64,
    now: f64,
    monotonic: f64,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum Request {
    Start(String, String),
    Plan(i64),
    Add(i64),
    Read(String),
    Begin(String, String, Update),
    Release(i64),
    Output(Option<String>, usize),
    Poll(String, Option<serde_json::Value>, f64, f64),
    Set(Update),
    End(String, bool, bool),
    Tick(f64),
    Line(usize),
    Count(bool),
    Inspect,
    Fields,
    Eta,
    Hms(i64),
    SizeUnit(i64),
    Amount(i64, String),
}

#[derive(Serialize)]
#[serde(tag = "ev", rename_all = "snake_case")]
enum Event<'a> {
    Stage {
        k: i64,
        n: i64,
        name: &'a str,
        step: &'a str,
        t: f64,
    },
    Step {
        k: i64,
        name: &'a str,
        step: &'a str,
    },
    Progress {
        k: i64,
        name: &'a str,
        step: &'a str,
        done: Option<i64>,
        total: Option<i64>,
        unit: &'a str,
        est: bool,
        note: &'a str,
        frac: Option<f64>,
        eta: Option<f64>,
        elapsed: f64,
    },
    StageEnd {
        k: i64,
        name: &'a str,
        ok: bool,
        summary: &'a str,
        elapsed: f64,
        #[serde(skip_serializing_if = "Option::is_none")]
        warn: Option<bool>,
    },
    #[serde(untagged)]
    Line(String),
    #[serde(untagged)]
    Console([String; 2]),
}

// Match Python round(value, 3) on the exact binary input, including ties.
// Multiplying by 1000 first would round away some boundary cases.
fn milliseconds(value: f64) -> f64 {
    format!("{value:.3}").parse().unwrap_or(value)
}

fn count(done: i64, total: Option<i64>, unit: &str, estimate: bool, show_unit: bool) -> String {
    let total = total.filter(|&n| n != 0);
    let prefix = if estimate { "~" } else { "" };
    if unit == "B" {
        let (label, divisor) = size_unit(total.unwrap_or(done));
        let size = |v: i64| v as f64 / divisor as f64;
        return match total {
            Some(n) => format!("{:.1}/{prefix}{:.1} {label}", size(done), size(n)),
            None => format!("{:.1} {label}", size(done)),
        };
    }
    let mut result = grouped(done);
    if let Some(n) = total {
        result.push_str(&format!("/{prefix}{}", grouped(n)));
    }
    if (show_unit || total.is_none()) && !unit.is_empty() {
        result.push(' ');
        result.push_str(unit);
    }
    result
}

impl Stage {
    fn done(&self) -> Option<i64> {
        self.samples.back().map(|&(_, value)| value)
    }

    fn update(&mut self, input: Update, now: f64) -> bool {
        let mut changed = false;
        if let Some(step) = input.step
            && step != self.step.step
        {
            self.step = Step {
                step,
                ..Step::default()
            };
            self.beat = now;
            self.samples.clear();
            changed = true;
        }
        if let Some(unit) = input.unit {
            self.step.unit = unit;
        }
        if input.total.is_some() {
            self.step.total = input.total;
        }
        if let Some(est) = input.est {
            self.step.est = est;
        }
        if let Some(note) = input.note {
            self.step.note = note;
        }
        if let Some(done) = input.done
            && self.done() != Some(done)
        {
            self.samples.push_back((now, done));
            // Retain the sample just before the window, even on a slow step.
            while self.samples.len() > 2 && self.samples[1].0 < now - WINDOW {
                self.samples.pop_front();
            }
        }
        changed
    }

    fn eta(&self, now: f64) -> Option<f64> {
        let total = self.step.total.filter(|&v| v != 0)?;
        let &(t1, d1) = self.samples.front()?;
        let &(t2, d2) = self.samples.back()?;
        if t2 - t1 < 3.0 || d2 <= d1 {
            return None;
        }
        let left =
            (total as i128 - d2 as i128) as f64 * (t2 - t1) / (d2 as i128 - d1 as i128) as f64;
        let age = (now - t2).max(0.0);
        (age < WINDOW && age < left).then_some(left - age)
    }

    fn fraction(&self) -> Option<f64> {
        let total = self.step.total.filter(|&v| v != 0)?;
        Some((self.done()? as f64 / total as f64).min(0.99))
    }

    fn send(&mut self, clock: Clock, force: bool) -> bool {
        let done = self.done();
        let has_eta = self.eta(clock.now).is_some();
        if let Some((step, previous, last, had_eta)) = &self.sent
            && self.step == *step
        {
            // An expired ETA needs exactly one update unless the stage ends.
            if done == *previous && (force || !had_eta || has_eta) {
                return false;
            }
            if !force && clock.monotonic - last < INTERVAL {
                return false;
            }
        }
        self.sent = Some((self.step.clone(), done, clock.monotonic, has_eta));
        true
    }

    fn progress(&self, c: Clock) -> Event<'_> {
        Event::Progress {
            k: c.k,
            name: &self.name,
            step: &self.step.step,
            done: self.done(),
            total: self.step.total,
            unit: &self.step.unit,
            est: self.step.est,
            note: &self.step.note,
            frac: self.fraction(),
            eta: self.eta(c.now),
            elapsed: c.now - self.started,
        }
    }

    fn count(&self, units: bool) -> String {
        self.done().map_or_else(String::new, |done| {
            count(done, self.step.total, &self.step.unit, self.step.est, units)
        })
    }

    fn title(&self, c: Clock) -> String {
        format!("[{}/{}] {}", c.k, c.n, self.name)
    }

    fn head(&self, c: Clock) -> String {
        joined(&[&self.title(c), &self.step.step], " · ")
    }

    fn times(&self, now: f64) -> String {
        let mut times = hms((now - self.started) as i64);
        if let Some(eta) = self.eta(now) {
            times.push_str(" · ETA ");
            times.push_str(&hms(eta as i64));
        }
        times
    }

    fn percent(&self) -> String {
        self.fraction()
            .map_or_else(String::new, |f| format!("{:.0}%", f * 100.0))
    }

    fn line(&self, c: Clock, width: usize) -> String {
        let spin = "⠋⠙⠹⠸⠼⠴⠦⠧⠇⠏"
            .chars()
            .nth(((c.now * 8.0) as i64).rem_euclid(10) as usize)
            .unwrap();
        let head = format!("{spin} {}", self.head(c));
        let times = self.times(c.now);
        let count = self.count(true);
        let mut pct = self.percent();
        let mut rest = String::new();
        for note in [self.step.note.as_str(), ""] {
            rest = joined(&[&joined(&[&count, note], " · "), &times], "  ");
            let used = format!("{head}  {pct:>4}  {rest}").chars().count() + 3;
            let cells = width.saturating_sub(used).min(20);
            let Some(frac) = self.fraction() else { break };
            if cells < 8 {
                continue;
            }
            let amount = frac * cells as f64;
            let full = amount as usize;
            let part = ((amount.fract() * 8.0) as isize).rem_euclid(8) as usize;
            let mut bar = "█".repeat(full);
            if part > 0 {
                bar.push(" ▏▎▍▌▋▊▉".chars().nth(part).unwrap());
            }
            pct = format!("{bar:░<cells$} {pct:>4}");
            break;
        }
        let mut line = joined(&[&head, &pct, &rest], "  ");
        if line.chars().count() >= width && !matches!(self.step.unit.as_str(), "" | "B") {
            rest = joined(&[&self.count(false), &times], "  ");
            line = joined(&[&head, &pct, &rest], "  ");
        }
        let limit = if width == 0 {
            line.chars().count()
        } else {
            width
        };
        line.chars().take(limit.saturating_sub(1)).collect()
    }
}

#[derive(Default)]
struct Handle {
    stage: Stage,
    output: Vec<u8>,
    k: i64,
    n: i64,
    shown: usize,
    active: bool,
    generation: i64,
    retired: HashMap<i64, Stage>,
}

fn clear_line(shown: &mut usize) -> String {
    let width = std::mem::take(shown);
    if width == 0 {
        String::new()
    } else {
        format!("\r{}\r", " ".repeat(width))
    }
}

impl Handle {
    fn output_line(&mut self, c: Clock, message: Option<String>, width: usize) -> String {
        let mut text = String::new();
        if let Some(msg) = message {
            text = clear_line(&mut self.shown);
            text.push_str(&msg);
            text.push('\n');
            if c.mode != b"bar" || !self.active {
                return text;
            }
        }
        let line = self.stage.line(c, width);
        let len = line.chars().count();
        text.push('\r');
        text.push_str(&line);
        text.push_str(&" ".repeat(self.shown.saturating_sub(len)));
        self.shown = len;
        text
    }

    // The stage-only interface still accepts explicit counters. A session
    // instead owns its counters and uses the first slot as the stage ID.
    fn apply(&mut self, mut c: Clock, req: Request) -> serde_json::Result<()> {
        let out = &mut self.output;
        out.clear();
        let mut events = Vec::new();
        let slot = c.k;
        let managed = if let Some(mode) = c.mode.strip_prefix(b"@") {
            c.mode = mode;
            c.k = self.k;
            c.n = self.n;
            true
        } else {
            false
        };
        let json = c.mode == b"json";
        let mut delay = None;
        let mut initial = None;
        let finish = managed && matches!(req, Request::End(..));
        let req = match req {
            Request::Plan(n) => {
                self.k = 0;
                self.n = n;
                return Ok(());
            }
            Request::Add(n) => {
                self.n = self.n.wrapping_add(n);
                return Ok(());
            }
            Request::Release(id) => {
                self.retired.remove(&id);
                return Ok(());
            }
            Request::Begin(name, step, update) => {
                self.generation += 1;
                self.k = self.k.wrapping_add(1);
                self.active = true;
                self.stage = Stage::default();
                c.k = self.k;
                initial = Some(update);
                Request::Start(name, step)
            }
            Request::Output(message, width) => {
                let text = self.output_line(c, message, width);
                return serde_json::to_writer(&mut self.output, &text);
            }
            Request::Poll(step, update, start, interval) => {
                let wait = interval.max((c.now - start) * 5.);
                delay = Some(wait);
                // A worker can be replaced or enter a different step while
                // its callback is running. Never apply a stale counter.
                let Some(update) = update.filter(|u| {
                    self.active
                        && self.generation == slot
                        && (u.get("step").is_some() || self.stage.step.step == step)
                }) else {
                    return serde_json::to_writer(out, &(wait, events));
                };
                Request::Set(serde_json::from_value(update)?)
            }
            Request::Set(_) | Request::End(..) | Request::Tick(_) if managed && !self.active => {
                return Ok(());
            }
            other => other,
        };
        let begin = initial.is_some();
        let stage = if managed && slot != 0 && (!self.active || slot != self.generation) {
            self.retired
                .get_mut(&slot)
                .ok_or_else(|| serde::de::Error::custom("unknown stage"))?
        } else {
            &mut self.stage
        };
        match req {
            Request::Start(name, step) => {
                stage.name = name;
                stage.step.step = step;
                stage.started = c.now;
                stage.beat = c.now;
                if let Some(update) = initial {
                    stage.update(update, c.now);
                    if json {
                        stage.send(c, false);
                    }
                }
                if json {
                    events.push(Event::Stage {
                        k: c.k,
                        n: c.n,
                        name: &stage.name,
                        step: &stage.step.step,
                        t: c.now,
                    });
                    if begin {
                        events.push(stage.progress(c));
                    }
                } else if c.mode != b"bar" {
                    events.push(Event::Line(format!("{} …", stage.head(c))));
                }
            }
            Request::Plan(_)
            | Request::Add(_)
            | Request::Begin(..)
            | Request::Release(_)
            | Request::Output(..)
            | Request::Poll(..) => unreachable!(),
            Request::Set(input) => {
                let changed = stage.update(input, c.now);
                let send = json && stage.send(c, false);
                if changed && json {
                    events.push(Event::Step {
                        k: c.k,
                        name: &stage.name,
                        step: &stage.step.step,
                    });
                } else if changed && c.mode == b"lines" {
                    events.push(Event::Line(format!(
                        "{} · {} …",
                        stage.title(c),
                        stage.step.step
                    )));
                }
                if send {
                    events.push(stage.progress(c));
                }
            }
            Request::End(ref summary, ok, warn) => {
                let elapsed = c.now - stage.started;
                if json {
                    if stage.send(c, true) {
                        events.push(stage.progress(c));
                    }
                    events.push(Event::StageEnd {
                        k: c.k,
                        name: &stage.name,
                        ok,
                        summary,
                        elapsed,
                        warn: warn.then_some(true),
                    });
                } else {
                    let symbol = if warn {
                        "⚠"
                    } else if ok {
                        "✓"
                    } else {
                        "✗"
                    };
                    let line = format!("{symbol} {} ({})", stage.title(c), hms(elapsed as i64));
                    events.push(Event::Line(joined(&[&line, summary], ": ")));
                }
            }
            Request::Tick(beat) => {
                if json && stage.send(c, false) {
                    events.push(stage.progress(c));
                } else if c.mode == b"lines" && c.now - stage.beat >= beat {
                    stage.beat = c.now;
                    let info = joined(
                        &[
                            &stage.percent(),
                            &stage.count(true),
                            &stage.step.note,
                            &stage.times(c.now),
                        ],
                        ", ",
                    );
                    events.push(Event::Line(format!("{}: {info}", stage.head(c))));
                }
            }
            Request::Line(width) => return serde_json::to_writer(out, &stage.line(c, width)),
            Request::Count(units) => return serde_json::to_writer(out, &stage.count(units)),
            // Polling needs only the step name. Avoid serializing the
            // entire status, particularly a long note, on every wakeup.
            Request::Read(field) => {
                return match field.as_str() {
                    "k" => serde_json::to_writer(out, &self.k),
                    "n" => serde_json::to_writer(out, &self.n),
                    "shown" => serde_json::to_writer(out, &self.shown),
                    "step" => serde_json::to_writer(out, &stage.step.step),
                    "done" => serde_json::to_writer(out, &stage.done()),
                    "total" => serde_json::to_writer(out, &stage.step.total),
                    "unit" => serde_json::to_writer(out, &stage.step.unit),
                    "est" => serde_json::to_writer(out, &stage.step.est),
                    "note" => serde_json::to_writer(out, &stage.step.note),
                    _ => Err(serde::de::Error::custom("unknown progress field")),
                };
            }
            Request::Inspect => return serde_json::to_writer(out, &(&stage.step, stage.done())),
            Request::Eta => return serde_json::to_writer(out, &stage.eta(c.now)),
            Request::Fields => {
                return serde_json::to_writer(
                    out,
                    &(
                        stage.head(c),
                        stage.fraction(),
                        stage.count(true),
                        &stage.step.note,
                        stage.times(c.now),
                    ),
                );
            }
            Request::Hms(s) => return serde_json::to_writer(out, &hms(s)),
            Request::SizeUnit(v) => return serde_json::to_writer(out, &size_unit(v)),
            Request::Amount(v, unit) => {
                return serde_json::to_writer(out, &count(v, None, &unit, false, true));
            }
        }
        // The adapter supplies its overridable clock only when a line
        // is emitted. Send the erase prefix with the line, so printing it
        // never has to call back into the renderer.
        if managed {
            for event in &mut events {
                match event {
                    Event::Line(line) => {
                        *event =
                            Event::Console([clear_line(&mut self.shown), std::mem::take(line)]);
                    }
                    Event::Stage { t, .. }
                    | Event::Progress { elapsed: t, .. }
                    | Event::StageEnd { elapsed: t, .. } => *t = milliseconds(*t),
                    _ => {}
                }
            }
        }
        if begin {
            serde_json::to_writer(out, &(self.generation, c.mode != b"off", events))?;
        } else if let Some(delay) = delay {
            serde_json::to_writer(out, &(delay, events))?;
        } else if !events.is_empty() {
            serde_json::to_writer(out, &events)?;
        }
        if finish {
            self.active = false;
            self.retired
                .insert(self.generation, std::mem::take(&mut self.stage));
        }
        Ok(())
    }
}

#[unsafe(no_mangle)]
extern "C" fn feo_progress_open() -> *mut Handle {
    Box::into_raw(Box::default())
}

/// # Safety
/// The handle is live and exclusively locked. Mode and a non-null request
/// must be terminated byte strings. The reply is borrowed until the next
/// call on this handle. ctypes copies it before releasing the stage lock.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_progress_apply(
    handle: *mut Handle,
    mode: *const c_char,
    k: i64,
    n: i64,
    now: f64,
    monotonic: f64,
    request: *const c_char,
    done: i64,
    total: i64,
) -> *const c_char {
    if handle.is_null() || mode.is_null() || !now.is_finite() || !monotonic.is_finite() {
        return ptr::null();
    }
    catch_unwind(AssertUnwindSafe(|| {
        let handle = unsafe { &mut *handle };
        let mode = unsafe { CStr::from_ptr(mode) }.to_bytes();
        let c = Clock {
            mode,
            k,
            n,
            now,
            monotonic,
        };
        // Count updates skip request encoding. The direct path reserves -1
        // for an unchanged total. Other updates use the structured request.
        let req = if request.is_null() {
            Request::Set(Update {
                done: Some(done),
                total: (total >= 0).then_some(total),
                ..Update::default()
            })
        } else {
            serde_json::from_slice(unsafe { CStr::from_ptr(request) }.to_bytes()).ok()?
        };
        handle.apply(c, req).ok()?;
        handle.output.push(0);
        Some(handle.output.as_ptr().cast())
    }))
    .ok()
    .flatten()
    .unwrap_or(ptr::null())
}

/// # Safety
/// Pass a handle from feo_progress_open once after its final use.
#[unsafe(no_mangle)]
unsafe extern "C" fn feo_progress_close(handle: *mut Handle) {
    if !handle.is_null() {
        drop(unsafe { Box::from_raw(handle) });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minute_window_keeps_the_last_sample_before_the_cutoff() {
        let mut stage = Stage::default();
        stage.step.total = Some(1000);
        for t in 0..224 {
            let update = Update {
                done: Some(t),
                ..Update::default()
            };
            stage.update(update, t as f64);
            let first = (t - 61).max(0);
            assert_eq!(stage.samples.front(), Some(&(first as f64, first)));
            assert_eq!(stage.eta(t as f64), (t >= 3).then_some((1000 - t) as f64));
        }
        assert_eq!(stage.eta(282.), Some(718.));
        assert_eq!(stage.eta(283.), None);
        stage.update(
            Update {
                step: Some("new".into()),
                ..Update::default()
            },
            284.,
        );
        assert!(stage.samples.is_empty());
        assert_eq!(stage.step.total, None);
    }

    #[test]
    fn buffered_count_is_flushed_before_the_stage_ends() {
        let handle = feo_progress_open();
        let call = |request: *const c_char, done| {
            // The sole owner copies the reply before issuing another call.
            let out = unsafe {
                feo_progress_apply(handle, c"json".as_ptr(), 1, 2, 9., 1., request, done, -1)
            };
            (!out.is_null()).then(|| unsafe { CStr::from_ptr(out) }.to_owned())
        };
        assert!(call(c"bad request".as_ptr(), 0).is_none());
        assert!(call(c"{\"start\":[\"test\",\"\"]}".as_ptr(), 0).is_some());
        assert!(call(ptr::null(), 0).unwrap().to_bytes().len() > 1);
        for i in 1..=224 {
            assert!(call(ptr::null(), i).unwrap().to_bytes().is_empty());
        }
        let result = call(c"{\"end\":[\"done\",true,true]}".as_ptr(), 0).unwrap();
        unsafe { feo_progress_close(handle) };
        let rows: serde_json::Value = serde_json::from_slice(result.to_bytes()).unwrap();
        assert_eq!(rows[0]["done"], 224);
        assert_eq!(rows[1]["ev"], "stage_end");
        assert_eq!(rows[1]["warn"], true);
    }
    fn event(state: &mut Handle, c: Clock<'_>, req: Request) -> serde_json::Value {
        state.apply(c, req).unwrap();
        if state.output.is_empty() {
            serde_json::Value::Null
        } else {
            serde_json::from_slice(&state.output).unwrap()
        }
    }

    #[test]
    fn stage_views_outlive_their_poll_and_never_change_a_later_stage() {
        use serde_json::json;
        let mut state = Handle::default();
        let mut c = Clock {
            mode: b"@json",
            k: 0,
            n: 0,
            now: 50.,
            monotonic: 100.,
        };
        for i in 0..256i64 {
            let stage = format!("phase {i}");
            event(&mut state, c, Request::Plan(i % 19));
            event(&mut state, c, Request::Add(i % 7));
            let first = event(
                &mut state,
                c,
                Request::Begin(
                    stage.clone(),
                    "work".into(),
                    Update {
                        done: Some(i),
                        total: Some(1000 + i),
                        ..Update::default()
                    },
                ),
            );
            let slot = first[0].as_i64().unwrap();
            assert_eq!(first[1], true);
            assert_eq!(first[2][0]["name"], stage);
            assert_eq!(first[2][0]["k"], 1);
            assert_eq!(first[2][0]["n"], i % 19 + i % 7);
            assert_eq!(first[2][1]["done"], i);
            c.now += 0.25;
            event(
                &mut state,
                c,
                Request::Set(Update {
                    step: Some("next".into()),
                    done: Some(2 * i),
                    ..Update::default()
                }),
            );
            let view = Clock { k: slot, ..c };
            let duration = (i % 12) as f64 / 4.;
            let result = event(
                &mut state,
                view,
                Request::Poll(
                    "work".into(),
                    Some(json!({"done":-1})),
                    c.now - duration,
                    1.,
                ),
            );
            assert_eq!(result, json!([1f64.max(duration * 5.), []]));
            assert_eq!(state.stage.done(), Some(2 * i));
            // A poll explicitly naming the step may update a changed stage.
            event(
                &mut state,
                view,
                Request::Poll(
                    "work".into(),
                    Some(json!({"step":"named","done":i})),
                    c.now,
                    1.,
                ),
            );
            assert_eq!(state.stage.done(), Some(i));
            let last = event(
                &mut state,
                c,
                Request::End("complete".into(), true, i % 3 == 0),
            );
            assert_eq!(last[0]["ev"], "stage_end");
            assert_eq!(last[0]["warn"].as_bool(), (i % 3 == 0).then_some(true));
            event(
                &mut state,
                c,
                Request::Begin("new".into(), "fresh".into(), Update::default()),
            );
            let stale = event(
                &mut state,
                view,
                Request::Poll(
                    "named".into(),
                    Some(json!({"step":"late","done":-2})),
                    c.now,
                    1.,
                ),
            );
            assert_eq!(stale, json!([1., []]));
            assert!(state.stage.done().is_none());
            let inspect = event(&mut state, view, Request::Inspect);
            assert_eq!(inspect[0]["step"], "named");
            assert_eq!(inspect[1], i);
            event(&mut state, c, Request::Release(slot));
            assert!(state.retired.is_empty());
            event(&mut state, c, Request::End(String::new(), true, false));
            event(&mut state, c, Request::Release(slot + 1));
            assert!(state.retired.is_empty());
            c.now += 1.;
            c.monotonic += 1.;
        }
    }

    #[test]
    fn redraw_preserves_terminal_width_and_erases_the_last_frame_once() {
        let mut state = Handle::default();
        let c = Clock {
            mode: b"@bar",
            k: 0,
            n: 0,
            now: 1.,
            monotonic: 0.,
        };
        for width in 1..=256 {
            let open = event(
                &mut state,
                c,
                Request::Begin("試験 🧪".into(), "scan".into(), Update::default()),
            );
            assert_eq!(open[2], serde_json::json!([]));
            let line = state.stage.line(
                Clock {
                    k: width as i64,
                    ..c
                },
                width,
            );
            let draw = event(&mut state, c, Request::Output(None, width));
            assert_eq!(draw, format!("\r{line}"));
            let n = line.chars().count();
            assert_eq!(state.shown, n);
            let msg = event(&mut state, c, Request::Output(Some("status".into()), width));
            let clear = if n == 0 {
                String::new()
            } else {
                format!("\r{}\r", " ".repeat(n))
            };
            assert_eq!(msg, format!("{clear}status\n\r{line}"));
            let end = event(&mut state, c, Request::End("".into(), true, false));
            assert_eq!(end[0][0], clear);
            assert_eq!(state.shown, 0);
            assert_eq!(
                event(&mut state, c, Request::Output(Some("after".into()), width)),
                "after\n"
            );
            event(&mut state, c, Request::Release(width as i64));
        }
    }
}
