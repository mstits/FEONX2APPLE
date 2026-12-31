// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Core Haptics channels. Only the rumble queue owns engines and players.
//! Handler blocks retain a weak session and post a generation token to it.
use super::*;
use std::sync::Weak;

const PULSE: f64 = 0.5;
const LEAD: f64 = 0.15;
const LOOP: f64 = 30.0;
const BASE: Level = Level {
    intensity: 1.0,
    sharpness: 0.5,
};

unsafe extern "C" {
    static GCHapticsLocalityDefault: Id;
    static GCHapticsLocalityLeftHandle: Id;
    static GCHapticsLocalityRightHandle: Id;
    static GCHapticsLocalityHandles: Id;
    static NSUnderlyingErrorKey: Id;
    static NSDebugDescriptionErrorKey: Id;

    fn feo_ch_create(haptics: Id, locality: Id, ex: *mut Id) -> Id;
    fn feo_ch_config(engine: Id, ex: *mut Id);
    fn feo_ch_handlers(engine: Id, reset: *const ResetBlock, ex: *mut Id);
    fn feo_ch_start(engine: Id, error: *mut Id, ex: *mut Id) -> bool;
    fn feo_ch_stop(engine: Id, ex: *mut Id);
    fn feo_ch_time(engine: Id, ex: *mut Id) -> f64;
    fn feo_ch_controls(intensity: f32, sharpness: *const f32, ex: *mut Id) -> Id;
    fn feo_ch_event(duration: f64, intensity: f32, sharpness: f32, ex: *mut Id) -> Id;
    fn feo_ch_pattern(event: Id, controls: Id, error: *mut Id, ex: *mut Id) -> Id;
    fn feo_ch_advanced(engine: Id, pattern: Id, error: *mut Id, ex: *mut Id) -> Id;
    fn feo_ch_plain(engine: Id, pattern: Id, error: *mut Id, ex: *mut Id) -> Id;
    fn feo_ch_loop(player: Id, ex: *mut Id);
    fn feo_ch_unmute(player: Id, ex: *mut Id);
    fn feo_ch_play(player: Id, time: f64, error: *mut Id, ex: *mut Id) -> bool;
    fn feo_ch_cut(player: Id, ex: *mut Id);
    fn feo_ch_send(player: Id, controls: Id, error: *mut Id, ex: *mut Id) -> bool;
}

// A stopped engine may raise on any player call. The typed bridge catches
// exceptions before they cross Rust frames. Results and diagnostic NSStrings
// are +0 in the rumble queue's current autorelease pool.
macro_rules! guarded {
    ($function:ident($($arg:expr),*)) => {{
        let mut exception = NIL;
        let value = unsafe { $function($($arg,)* &mut exception) };
        if exception.is_null() { Ok(value) } else { Err(Failure::Exception(exception)) }
    }};
}

enum Failure {
    Exception(Id),
    Engine(Id, &'static str),
    Player(Id, &'static str),
    Merge,
}
type Outcome<T = ()> = Result<T, Failure>;

fn token() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}
fn seconds() -> f64 {
    now_ns() as f64 / 1e9
}

struct Reset {
    ctx: Weak<Session>,
    player: usize,
    generation: u64,
}

#[repr(C)]
struct ResetBlock {
    isa: *const c_void,
    flags: i32,
    reserved: i32,
    invoke: unsafe extern "C" fn(*const ResetBlock),
    descriptor: *const Descriptor,
    reset: *const c_void,
}
#[repr(C)]
struct Descriptor {
    reserved: usize,
    size: usize,
    copy: unsafe extern "C" fn(*mut ResetBlock, *const ResetBlock),
    dispose: unsafe extern "C" fn(*const ResetBlock),
}

// One Arc per block copy. The engine can invoke handlers on arbitrary queues,
// including synchronously while starting, or after the controller has changed.
unsafe extern "C" fn copy_reset(dst: *mut ResetBlock, src: *const ResetBlock) {
    unsafe {
        (*dst).reset = (*src).reset;
        Arc::increment_strong_count((*dst).reset.cast::<Reset>());
    }
}
unsafe extern "C" fn drop_reset(block: *const ResetBlock) {
    unsafe { Arc::decrement_strong_count((*block).reset.cast::<Reset>()) };
}
unsafe extern "C" fn reset(block: *const ResetBlock) {
    let reset = unsafe { &*(*block).reset.cast::<Reset>() };
    let (p, generation) = (reset.player, reset.generation);
    if let Some(ctx) = reset.ctx.upgrade() {
        ctx.post(move |ctx, out| {
            if let Route::Core(channels) = &mut out.routes[p]
                && let Some(c) = channels
                    .items
                    .iter_mut()
                    .find(|c| c.generation == generation)
            {
                c.stop(ctx, p);
                dm_haptics_clear(p as i32);
            }
        });
    }
}

enum Layout {
    Default,
    Handles { merge: Option<bool> },
    JoyCons,
    Merged { fallback: bool },
}

pub(super) struct Channels {
    haptics: Owned,
    layout: Layout,
    items: Vec<Channel>,
}

struct Channel {
    target: &'static str,
    locality: Owned,
    engine: Owned,
    pattern: Owned,
    previous: Owned,
    generation: u64,
    silence: u64,
    renewal: u64,
    retry_after: f64,
    failures: u32,
    simple: bool,
    pulse_end: f64,
    level: Level,
}

fn label(value: Id, fallback: &str) -> String {
    if value.is_null() {
        fallback.to_owned()
    } else {
        text(value)
    }
}

fn domain_code(error: Id) -> (String, isize) {
    unsafe {
        (
            label(send!(error, c"domain"; Id), "no error"),
            send!(error, c"code"; isize),
        )
    }
}
fn report(error: Id, target: &str, stage: &str) {
    unsafe {
        let (domain, code) = domain_code(error);
        let desc = label(
            send!(error, c"localizedDescription"; Id),
            "engine unavailable",
        );
        eprintln!("[RED] haptics: {target} {stage}: {desc} ({domain} {code})");
        let info = send!(error, c"userInfo"; Id);
        let underlying = send!(info, c"objectForKey:", Id => NSUnderlyingErrorKey; Id);
        if !underlying.is_null() {
            let (domain, code) = domain_code(underlying);
            let info = send!(underlying, c"userInfo"; Id);
            let debug = send!(info, c"objectForKey:", Id => NSDebugDescriptionErrorKey; Id);
            let desc = text(if debug.is_null() {
                send!(underlying, c"localizedDescription"; Id)
            } else {
                debug
            });
            eprintln!("[RED] haptics: underlying {domain} {code}: {desc}");
        }
    }
}

pub(super) unsafe fn configure(p: usize, controller: Id) -> Option<Channels> {
    unsafe {
        let h = send!(controller, c"haptics"; Id);
        let set = send!(h, c"supportedLocalities"; Id);
        let has = |key| send!(set, c"containsObject:", Id => key; bool);
        let (left, right) = (GCHapticsLocalityLeftHandle, GCHapticsLocalityRightHandle);
        let (joy_l, joy_r) = (ns(c"JoyCon (L)"), ns(c"JoyCon (R)"));
        let (layout, items) = if has(left) && has(right) {
            let category = send!(controller, c"productCategory"; Id);
            let dual = send!(category, c"isEqualToString:", Id => GCProductCategoryDualSense; bool);
            let merge = (!dual).then(|| has(GCHapticsLocalityHandles));
            (
                Layout::Handles { merge },
                vec![
                    Channel::new(left, "controller left handle"),
                    Channel::new(right, "controller right handle"),
                ],
            )
        } else if has(joy_l) && has(joy_r) {
            (
                Layout::JoyCons,
                vec![
                    Channel::new(joy_l, "controller left Joy-Con"),
                    Channel::new(joy_r, "controller right Joy-Con"),
                ],
            )
        } else if send!(set, c"count"; usize) != 0 {
            (
                Layout::Default,
                vec![Channel::new(GCHapticsLocalityDefault, "controller default")],
            )
        } else {
            (Layout::Default, Vec::new())
        };
        let vendor = label(send!(controller, c"vendorName"; Id), "unknown");
        let all = send!(set, c"allObjects"; Id);
        let sorted = send!(all, c"sortedArrayUsingSelector:", Id => sel_registerName(c"compare:".as_ptr()); Id);
        let names = label(
            send!(sorted, c"componentsJoinedByString:", Id => ns(c", "); Id),
            "none",
        );
        eprintln!(
            "haptics: player {} controller {vendor}, localities {names}, {} channels",
            p + 1,
            items.len()
        );
        (!items.is_empty()).then(|| Channels {
            haptics: Owned(objc_retain(h)),
            layout,
            items,
        })
    }
}

impl Channels {
    pub(super) fn stop(&mut self, ctx: &Arc<Session>, p: usize) {
        for c in &mut self.items {
            c.stop(ctx, p);
        }
    }

    pub(super) fn apply(&mut self, ctx: &Arc<Session>, s: Snapshot) {
        let p = s.player as usize;
        let split = self.items.len() == 2;
        let merge = matches!(self.layout, Layout::Handles { merge: Some(_) });
        for (i, c) in self.items.iter_mut().enumerate() {
            if s.epoch != dm_haptics_epoch(s.player) {
                break;
            }
            let motors = if split {
                &s.motors[i..=i]
            } else {
                &s.motors[..]
            };
            let mut level =
                unsafe { dm_haptics_level(motors.as_ptr(), motors.len() as i32, ctx.gain) };
            level.intensity = ctx.level(level.intensity);
            let Err(err) = c.apply(ctx, p, self.haptics.0, level, merge) else {
                continue;
            };
            // Replace the route only after releasing the mutable channel borrow.
            // A new epoch prevents replay of the second half of this snapshot.
            let replacement = match err {
                Failure::Merge => {
                    dm_haptics_clear(s.player);
                    let group = matches!(self.layout, Layout::Handles { merge: Some(true) });
                    let both = unsafe {
                        if group {
                            GCHapticsLocalityHandles
                        } else {
                            GCHapticsLocalityDefault
                        }
                    };
                    self.layout = Layout::Merged { fallback: group };
                    let mut mixed = Channel::new(both, "controller handles");
                    mixed.simple = true;
                    mixed
                }
                err => {
                    let engine = matches!(err, Failure::Engine(..));
                    let raised = c.fail(ctx, p, err, "apply");
                    if !engine
                        || raised
                        || !matches!(
                            self.layout,
                            Layout::Handles { .. } | Layout::Merged { fallback: true }
                        )
                    {
                        break;
                    }
                    let mut default =
                        Channel::new(unsafe { GCHapticsLocalityDefault }, "controller default");
                    default.retry_after = c.retry_after;
                    default.simple = matches!(self.layout, Layout::Merged { .. });
                    self.layout = Layout::Default;
                    default
                }
            };
            self.stop(ctx, p);
            self.items.clear();
            self.items.push(replacement);
            dm_haptics_route(s.player, 1);
            if matches!(self.layout, Layout::Default) {
                eprintln!(
                    "haptics: player {} retrying with the default controller locality",
                    p + 1
                );
            } else {
                let name = label(self.items[0].locality.0, "default");
                eprintln!(
                    "haptics: player {} plays both motors on one engine ({name})",
                    p + 1
                );
            }
            break;
        }
    }
}

// The stop timer must keep the engine alive across a disconnect, but no
// engine calls are allowed off the rumble queue.
struct Tail(Owned);
unsafe impl Send for Tail {}
impl Tail {
    fn id(&self) -> Id {
        self.0.0
    }
}

impl Channel {
    fn new(locality: Id, target: &'static str) -> Self {
        Self {
            target,
            locality: Owned(unsafe { objc_retain(locality) }),
            engine: Owned(NIL),
            pattern: Owned(NIL),
            previous: Owned(NIL),
            generation: 0,
            silence: 0,
            renewal: 0,
            retry_after: 0.0,
            failures: 0,
            simple: false,
            pulse_end: 0.0,
            level: Level::default(),
        }
    }
    fn controls(&self) -> Outcome<Id> {
        let offset = self.level.sharpness - BASE.sharpness;
        guarded!(feo_ch_controls(self.level.intensity, &offset))
    }

    fn make_pattern(&self, error: &mut Id) -> Outcome<Id> {
        let duration = if self.simple { PULSE } else { LOOP };
        let event = guarded!(feo_ch_event(duration, BASE.intensity, BASE.sharpness))?;
        // Plain players cannot mute a full-strength first sample. Looping
        // players get controls separately so they don't replay on each lap.
        let initial = if self.simple { self.controls()? } else { NIL };
        guarded!(feo_ch_pattern(event, initial, error))
    }

    fn invalidate(&mut self) -> Outcome {
        self.generation = 0;
        self.silence = 0;
        self.renewal = 0;
        guarded!(feo_ch_handlers(self.engine.0, null()))
    }

    fn halt(&mut self, ctx: &Arc<Session>, p: usize) -> Outcome {
        self.invalidate()?;
        if self.simple {
            // Cutting a plain pulse mid-event can leave Xbox motors running.
            // Silence both players, then stop just after the last pulse ends.
            let zero = guarded!(feo_ch_controls(0.0, null()))?;
            guarded!(feo_ch_send(self.previous.0, zero, null_mut()))?;
            guarded!(feo_ch_send(self.pattern.0, zero, null_mut()))?;
            self.pattern = Owned(NIL);
            self.previous = Owned(NIL);
            self.level = Level::default();
            if !self.engine.0.is_null() {
                let left = self.pulse_end - guarded!(feo_ch_time(self.engine.0))?;
                if left > 0.0 {
                    let tail = Tail(Owned(unsafe { objc_retain(self.engine.0) }));
                    ctx.after(((left + 0.05) * 1e9) as u64, move |ctx, out| {
                        let channel = match &mut out.routes[p] {
                            Route::Core(channels) => {
                                channels.items.iter_mut().find(|c| c.engine.0 == tail.id())
                            }
                            _ => None,
                        };
                        if channel.as_ref().is_some_and(|c| !c.pattern.0.is_null()) {
                            return;
                        }
                        if let Err(err) = guarded!(feo_ch_stop(tail.id()))
                            && let Some(c) = channel
                        {
                            c.fail(ctx, p, err, "stop engine");
                        }
                    });
                    return Ok(());
                }
            }
        } else {
            guarded!(feo_ch_cut(self.pattern.0))?;
            self.pattern = Owned(NIL);
        }
        guarded!(feo_ch_stop(self.engine.0))
    }
    fn stop(&mut self, ctx: &Arc<Session>, p: usize) {
        if let Err(err) = self.halt(ctx, p) {
            self.fail(ctx, p, err, "stop");
        }
    }
    // Return true if the engine raised. In that case never call its players
    // again, including the usual silence-and-stop path.
    fn fail(&mut self, ctx: &Arc<Session>, p: usize, err: Failure, stage: &str) -> bool {
        let result = match err {
            Failure::Player(e, step) | Failure::Engine(e, step) => {
                if ctx.report() {
                    report(e, self.target, step);
                }
                self.halt(ctx, p)
            }
            other => Err(other),
        };
        if let Err(Failure::Exception(x)) = result {
            if ctx.report() {
                eprintln!(
                    "[RED] haptics: {} {stage} on a stopped engine ({})",
                    self.target,
                    text(x)
                );
            }
            let _ = self.invalidate();
            self.pattern = Owned(NIL);
            self.previous = Owned(NIL);
            self.level = Level::default();
        }
        self.engine = Owned(NIL);
        self.failures = (self.failures + 1).min(4);
        self.retry_after = seconds() + f64::from(1u32 << (self.failures - 1));
        dm_haptics_clear(p as i32);
        result.is_err()
    }
    fn start(&mut self, ctx: &Arc<Session>, p: usize, haptics: Id) -> Outcome {
        if self.engine.0.is_null() {
            let engine = guarded!(feo_ch_create(haptics, self.locality.0))?;
            if engine.is_null() {
                return Err(Failure::Engine(NIL, "create engine"));
            }
            self.engine = Owned(unsafe { objc_retain(engine) });
            guarded!(feo_ch_config(engine))?;
        }
        static DESCRIPTOR: Descriptor = Descriptor {
            reserved: 0,
            size: size_of::<ResetBlock>(),
            copy: copy_reset,
            dispose: drop_reset,
        };
        self.generation = token();
        let handler = Arc::new(Reset {
            ctx: Arc::downgrade(ctx),
            player: p,
            generation: self.generation,
        });
        let block = ResetBlock {
            isa: (&raw const _NSConcreteStackBlock).cast(),
            flags: 1 << 25, // BLOCK_HAS_COPY_DISPOSE
            reserved: 0,
            invoke: reset,
            descriptor: &DESCRIPTOR,
            reset: Arc::into_raw(handler).cast(),
        };
        let installed = guarded!(feo_ch_handlers(self.engine.0, &block));
        // Discard the stack block's count even when setting a handler raised.
        unsafe { drop_reset(&block) };
        installed?;
        let mut error = NIL;
        if !guarded!(feo_ch_start(self.engine.0, &mut error))? {
            return Err(Failure::Engine(error, "start engine"));
        }
        Ok(())
    }

    fn pulse(&mut self, ctx: &Arc<Session>, p: usize, stage: &'static str) -> Outcome {
        let mut error = NIL;
        let pattern = self.make_pattern(&mut error)?;
        let next = guarded!(feo_ch_plain(self.engine.0, pattern, &mut error))?;
        let at = guarded!(feo_ch_time(self.engine.0))?.max(self.pulse_end);
        if next.is_null() || !guarded!(feo_ch_play(next, at, &mut error))? {
            return Err(Failure::Player(error, stage));
        }
        self.previous = std::mem::replace(&mut self.pattern, Owned(unsafe { objc_retain(next) }));
        self.pulse_end = at + PULSE;
        let wait = self.pulse_end - LEAD - guarded!(feo_ch_time(self.engine.0))?;
        let renewal = token();
        self.renewal = renewal;
        ctx.after((wait.max(0.0) * 1e9) as u64, move |ctx, out| {
            if let Route::Core(channels) = &mut out.routes[p]
                && let Some(c) = channels.items.iter_mut().find(|c| c.renewal == renewal)
                && c.level.intensity != 0.0
                && let Err(err) = c.pulse(ctx, p, "pulse")
            {
                c.fail(ctx, p, err, "pulse");
            }
        });
        Ok(())
    }

    fn apply(
        &mut self,
        ctx: &Arc<Session>,
        p: usize,
        haptics: Id,
        level: Level,
        merge: bool,
    ) -> Outcome {
        self.silence = 0;
        self.level = level;
        let mut error = NIL;
        if self.pattern.0.is_null() {
            if level.intensity == 0.0 {
                return Ok(());
            }
            if seconds() < self.retry_after {
                // Permit an identical fresh effect when the backoff expires.
                dm_haptics_clear(p as i32);
                return Ok(());
            }
            self.start(ctx, p, haptics)?;
            if !self.simple {
                let pattern = self.make_pattern(&mut error)?;
                if pattern.is_null() {
                    return Err(Failure::Player(error, "create player"));
                }
                let advanced = guarded!(feo_ch_advanced(self.engine.0, pattern, &mut error))?;
                if !advanced.is_null() {
                    guarded!(feo_ch_loop(advanced))?;
                    self.pattern = Owned(unsafe { objc_retain(advanced) });
                    if !guarded!(feo_ch_play(advanced, 0.0, &mut error))? {
                        return Err(Failure::Player(error, "start player"));
                    }
                } else {
                    // Refusing an advanced player also breaks the connection.
                    // Plain players must be created on a fresh engine.
                    let (domain, code) = domain_code(error);
                    eprintln!(
                        "haptics: player {} {} has no advanced players ({domain} {code}): plain players",
                        p + 1,
                        self.target
                    );
                    error = NIL;
                    self.halt(ctx, p)?;
                    self.engine = Owned(NIL);
                    if merge {
                        return Err(Failure::Merge);
                    }
                    self.simple = true;
                    self.start(ctx, p, haptics)?;
                }
            }
            if self.simple {
                self.pulse_end = 0.0;
                self.pulse(ctx, p, "start pulse")?;
            }
        } else if self.simple
            && level.intensity > 0.0
            && self.pulse_end <= guarded!(feo_ch_time(self.engine.0))?
        {
            self.pulse(ctx, p, "start pulse")?;
        }
        let controls = self.controls()?;
        guarded!(feo_ch_send(self.previous.0, controls, null_mut()))?;
        if !guarded!(feo_ch_send(self.pattern.0, controls, &mut error))? {
            return Err(Failure::Player(error, "send parameters"));
        }
        self.failures = 0;
        if !self.simple {
            guarded!(feo_ch_unmute(self.pattern.0))?;
        }
        if level.intensity == 0.0 {
            let silence = token();
            self.silence = silence;
            ctx.after(SECOND, move |ctx, out| {
                if let Route::Core(channels) = &mut out.routes[p]
                    && let Some(c) = channels.items.iter_mut().find(|c| c.silence == silence)
                {
                    c.stop(ctx, p);
                }
            });
        }
        Ok(())
    }
}
