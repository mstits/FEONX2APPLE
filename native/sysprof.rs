//! Optional 100 ms process and GPU profile for Apple silicon. All polling,
//! symbol loading and file operations stay on the profiler thread. Derived
//! from nxnative sysprof.m (see LICENSE and NOTICE).
use core::{
    ffi::{CStr, c_char, c_void},
    ptr::{self, null},
    sync::atomic::{AtomicBool, Ordering},
};
use std::{
    ffi::CString,
    fs::File,
    io::{self, BufWriter, Write},
    path::Path,
    thread,
    time::Duration,
};

type Obj = *const c_void;
type Id = *mut c_void;
type Text = *const c_char;
const UTF8: u32 = 0x0800_0100;

unsafe extern "C" {
    fn now_ns() -> u64;
    static mut g_t0_ns: u64;
    fn dm_log(format: Text, ...);
    fn dlopen(path: Text, mode: i32) -> Id;
    fn dlsym(handle: Id, name: Text) -> Id;
    fn pthread_set_qos_class_self_np(class: u32, relative: i32) -> i32;
    static mach_task_self_: u32;
    fn task_policy_get(
        task: u32,
        flavor: i32,
        policy: *mut i32,
        count: *mut u32,
        default: *mut i32,
    ) -> i32;
}

#[link(name = "IOKit", kind = "framework")]
unsafe extern "C" {
    fn IOServiceNameMatching(name: Text) -> Obj;
    fn IOServiceGetMatchingServices(port: u32, dict: Obj, iter: *mut u32) -> i32;
    fn IOIteratorNext(iter: u32) -> u32;
    fn IORegistryEntryCreateCFProperty(entry: u32, key: Obj, alloc: Obj, options: u32) -> Obj;
    fn IORegistryEntryCreateCFProperties(
        entry: u32,
        out: *mut Obj,
        alloc: Obj,
        options: u32,
    ) -> i32;
    fn IOObjectRelease(obj: u32) -> i32;
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFTypeArrayCallBacks: u8;
    fn CFDictionaryGetValue(d: Obj, k: Obj) -> Obj;
    fn CFDictionarySetValue(d: Id, k: Obj, v: Obj);
    fn CFDictionaryGetCount(d: Obj) -> isize;
    fn CFDictionaryGetKeysAndValues(d: Obj, keys: *mut Obj, values: *mut Obj);
    fn CFArrayCreateMutable(alloc: Obj, cap: isize, callbacks: Obj) -> Obj;
    fn CFArrayAppendValue(array: Obj, value: Obj);
    fn CFArrayGetCount(array: Obj) -> isize;
    fn CFArrayGetTypeID() -> usize;
    fn CFArrayGetValueAtIndex(array: Obj, index: isize) -> Obj;
    fn CFStringGetCString(s: Obj, buf: *mut c_char, cap: isize, encoding: u32) -> u8;
    fn CFStringCreateWithCString(alloc: Obj, s: Text, encoding: u32) -> Obj;
    fn CFGetTypeID(o: Obj) -> usize;
    fn CFDataGetTypeID() -> usize;
    fn CFDataGetLength(data: Obj) -> isize;
    fn CFDataGetBytePtr(data: Obj) -> *const u8;
    fn CFRelease(o: Obj);
}

#[link(name = "objc")]
unsafe extern "C" {
    fn objc_getClass(name: Text) -> Id;
    fn sel_registerName(name: Text) -> Id;
    fn objc_msgSend();
    fn objc_autoreleasePoolPush() -> Id;
    fn objc_autoreleasePoolPop(pool: Id);
}

fn log(message: &str) {
    if let Ok(text) = CString::new(message) {
        unsafe { dm_log(c"[dm] [sysprof] %s".as_ptr(), text.as_ptr()) };
    }
}

struct Pool(Id);
impl Pool {
    fn enter() -> Self {
        Self(unsafe { objc_autoreleasePoolPush() })
    }
}
impl Drop for Pool {
    fn drop(&mut self) {
        unsafe { objc_autoreleasePoolPop(self.0) }
    }
}

// +1 CoreFoundation results have a single owner. Values obtained through
// Get functions are borrowed from their container and never wrapped here.
struct Owned(Obj);
impl Drop for Owned {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { CFRelease(self.0) }
        }
    }
}
impl Owned {
    fn string(s: &CStr) -> Self {
        Self(unsafe { CFStringCreateWithCString(null(), s.as_ptr(), UTF8) })
    }
}

fn label(obj: Obj, buf: &mut [u8; 64]) -> &str {
    if obj.is_null() || unsafe { CFStringGetCString(obj, buf.as_mut_ptr().cast(), 64, UTF8) } == 0 {
        return "";
    }
    CStr::from_bytes_until_nul(buf)
        .ok()
        .and_then(|s| s.to_str().ok())
        .unwrap_or("")
}

struct Service(u32);
impl Drop for Service {
    fn drop(&mut self) {
        unsafe {
            IOObjectRelease(self.0);
        }
    }
}

pub(crate) fn frequencies(bytes: &[u8]) -> Vec<f64> {
    // pmgr reports Hz on newer chips and kHz on older ones. Keep voltage
    // order, including repeated clocks and non-monotonic bins.
    for divisor in [1e6, 1e3] {
        let mut rates = Vec::new();
        for pair in bytes.as_chunks::<8>().0 {
            let word = u32::from_le_bytes(pair[..4].try_into().unwrap());
            if word == 0 {
                continue;
            }
            let mhz = f64::from(word) / divisor;
            if !(50.0..=3000.0).contains(&mhz) {
                rates.clear();
                break;
            }
            rates.push(mhz);
            if rates.len() == 32 {
                break;
            }
        }
        if !rates.is_empty() {
            return rates;
        }
    }
    Vec::new()
}

fn load_frequencies() -> Vec<f64> {
    let mut names = vec![];
    // SAFETY: each IOKit object is scoped to the call. The matching routine
    // consumes its dictionary. CFData's bytes live through the conversion.
    unsafe {
        let mut it = 0;
        let matching = IOServiceNameMatching(c"pmgr".as_ptr());
        if matching.is_null() || IOServiceGetMatchingServices(0, matching, &mut it) != 0 {
            return vec![];
        }
        let iter = Service(it);
        let key = Owned::string(c"voltage-states9");
        loop {
            let service = IOIteratorNext(iter.0);
            if service == 0 {
                break;
            }
            let service = Service(service);
            let data = Owned(IORegistryEntryCreateCFProperty(service.0, key.0, null(), 0));
            if !data.0.is_null() && CFGetTypeID(data.0) == CFDataGetTypeID() {
                let bytes = CFDataGetBytePtr(data.0);
                let len = CFDataGetLength(data.0);
                if len > 0 && !bytes.is_null() {
                    let table = frequencies(core::slice::from_raw_parts(bytes, len as usize));
                    if !table.is_empty() {
                        return table;
                    }
                }
            }
            let mut props = null();
            if IORegistryEntryCreateCFProperties(service.0, &mut props, null(), 0) == 0
                && !props.is_null()
            {
                let props = Owned(props);
                let n = CFDictionaryGetCount(props.0) as usize;
                let mut keys = vec![null(); n];
                let mut values = vec![null(); n];
                CFDictionaryGetKeysAndValues(props.0, keys.as_mut_ptr(), values.as_mut_ptr());
                for (key, value) in keys.into_iter().zip(values) {
                    let mut buf = [0; 64];
                    let name = label(key, &mut buf);
                    if name.starts_with("voltage-states") {
                        let size = if CFGetTypeID(value) == CFDataGetTypeID() {
                            CFDataGetLength(value)
                        } else {
                            0
                        };
                        names.push(format!("{name} ({size} bytes)"));
                    }
                }
            }
        }
    }
    log(&format!(
        "GPU clock unavailable. pmgr voltage tables: {}",
        names.join(", ")
    ));
    vec![]
}

const CHANNELS: [(&str, &CStr, Option<&CStr>); 5] = [
    ("GPUPH", c"GPU Stats", Some(c"GPU Performance States")),
    (
        "BSTGPUPH",
        c"GPU Stats",
        Some(c"GPU Boost Controller Performance States"),
    ),
    (
        "GPU_CLTM",
        c"GPU Stats",
        Some(c"CLTM-induced GPU Performance States"),
    ),
    ("GPUDVDH", c"GPU Stats", Some(c"DVD Request States")),
    ("GPU Energy", c"Energy Model", None),
];

pub(crate) struct Readings {
    pub(crate) name: unsafe extern "C" fn(Obj) -> Obj,
    pub(crate) unit: unsafe extern "C" fn(Obj) -> Obj,
    pub(crate) format: unsafe extern "C" fn(Obj) -> i32,
    pub(crate) count: unsafe extern "C" fn(Obj) -> i32,
    pub(crate) state: unsafe extern "C" fn(Obj, i32) -> Obj,
    pub(crate) residency: unsafe extern "C" fn(Obj, i32) -> i64,
    pub(crate) value: unsafe extern "C" fn(Obj, i32) -> i64,
}

struct Api {
    readings: Readings,
    channels: unsafe extern "C" fn(Obj, Obj, u64, u64, u64) -> Obj,
    merge: unsafe extern "C" fn(Obj, Obj, Obj),
    subscribe: unsafe extern "C" fn(Obj, Obj, *mut Obj, u64, Obj) -> Obj,
    samples: unsafe extern "C" fn(Obj, Obj, Obj) -> Obj,
    delta: unsafe extern "C" fn(Obj, Obj, Obj) -> Obj,
}

impl Api {
    fn load() -> Option<Self> {
        // IOReport is optional and has no public SDK interface. Keep the
        // handle open for the sampler lifetime. Missing exports disable GPU
        // metrics without disabling process measurements.
        let handle = unsafe { dlopen(c"/usr/lib/libIOReport.dylib".as_ptr(), 1) };
        if handle.is_null() {
            return None;
        }
        macro_rules! load {
            ($name:literal) => {{
                let symbol = unsafe { dlsym(handle, $name.as_ptr()) };
                if symbol.is_null() {
                    return None;
                }
                // SAFETY: each name maps to the corresponding typed field.
                unsafe { core::mem::transmute_copy(&symbol) }
            }};
        }
        Some(Self {
            readings: Readings {
                name: load!(c"IOReportChannelGetChannelName"),
                unit: load!(c"IOReportChannelGetUnitLabel"),
                format: load!(c"IOReportChannelGetFormat"),
                count: load!(c"IOReportStateGetCount"),
                state: load!(c"IOReportStateGetNameForIndex"),
                residency: load!(c"IOReportStateGetResidency"),
                value: load!(c"IOReportSimpleGetIntegerValue"),
            },
            channels: load!(c"IOReportCopyChannelsInGroup"),
            merge: load!(c"IOReportMergeChannels"),
            subscribe: load!(c"IOReportCreateSubscription"),
            samples: load!(c"IOReportCreateSamples"),
            delta: load!(c"IOReportCreateSamplesDelta"),
        })
    }
}

fn members(dict: Obj, key: Obj) -> impl Iterator<Item = Obj> {
    let array = unsafe { CFDictionaryGetValue(dict, key) };
    let count = if array.is_null() || unsafe { CFGetTypeID(array) != CFArrayGetTypeID() } {
        0
    } else {
        unsafe { CFArrayGetCount(array) }
    };
    (0..count).map(move |index| unsafe { CFArrayGetValueAtIndex(array, index) })
}

struct Subscription {
    api: Api,
    sub: Obj,
    channels: Owned,
    previous: Owned,
    key: Owned,
    first: Option<u32>,
}

fn channel_names(mask: u32) -> String {
    CHANNELS
        .iter()
        .enumerate()
        .filter_map(|(i, ch)| (mask & (1 << i) != 0).then_some(ch.0))
        .collect::<Vec<_>>()
        .join(", ")
}

impl Subscription {
    fn start(api: Api) -> Option<Self> {
        let key = Owned::string(c"IOReportChannels");
        let mut have = 0;
        let mut all = Owned(null());
        // SAFETY: channel values remain borrowed until inserted in a
        // retaining CFArray. The merged dictionaries retain that array.
        unsafe {
            for (i, (name, group, sub)) in CHANNELS.into_iter().enumerate() {
                let group = Owned::string(group);
                let sub = sub.map(Owned::string);
                let data = Owned((api.channels)(
                    group.0,
                    sub.as_ref().map_or(null(), |s| s.0),
                    0,
                    0,
                    0,
                ));
                if data.0.is_null() {
                    continue;
                }
                let keep = Owned(CFArrayCreateMutable(
                    null(),
                    0,
                    ptr::addr_of!(kCFTypeArrayCallBacks).cast(),
                ));
                for item in members(data.0, key.0) {
                    if label((api.readings.name)(item), &mut [0; 64]) == name {
                        CFArrayAppendValue(keep.0, item);
                    }
                }
                if CFArrayGetCount(keep.0) > 0 {
                    have |= 1 << i;
                    CFDictionarySetValue(data.0.cast_mut(), key.0, keep.0);
                    if all.0.is_null() {
                        all = data;
                    } else {
                        (api.merge)(all.0, data.0, null());
                    }
                }
            }
            if all.0.is_null() {
                return None;
            }
            let mut channels = null();
            let sub = (api.subscribe)(null(), all.0, &mut channels, 0, null());
            let channels = Owned(channels);
            if sub.is_null() || channels.0.is_null() {
                return None;
            }
            let missing = channel_names(!have);
            if !missing.is_empty() {
                log(&format!("Unavailable IOReport channels: {missing}"));
            }
            let previous = Owned((api.samples)(sub, channels.0, null()));
            Some(Self {
                api,
                sub,
                channels,
                previous,
                key,
                first: Some(have),
            })
        }
    }
    fn sample(&self) -> Owned {
        Owned(unsafe { (self.api.samples)(self.sub, self.channels.0, null()) })
    }
    fn collect(
        &mut self,
        current: Owned,
        span: f64,
        metrics: &mut Metrics,
        row: impl FnMut(&str, f64),
    ) {
        let old = core::mem::replace(&mut self.previous, current);
        if old.0.is_null() || self.previous.0.is_null() {
            return;
        }
        let delta = Owned(unsafe { (self.api.delta)(old.0, self.previous.0, null()) });
        if delta.0.is_null() {
            return;
        }
        let seen =
            unsafe { metrics.read(&self.api.readings, members(delta.0, self.key.0), span, row) };
        if let Some(mask) = self.first.take()
            && mask & !seen != 0
        {
            log(&format!(
                "No first sample for {}",
                channel_names(mask & !seen)
            ));
        }
    }
}

#[derive(Default)]
pub(crate) struct Metrics {
    pub(crate) rates: Vec<f64>,
    warned_scale: bool,
    warned_count: bool,
}

impl Metrics {
    // SAFETY: each item must remain valid for these IOReport accessors
    // until its residency values have been consumed.
    pub(crate) unsafe fn read(
        &mut self,
        api: &Readings,
        channels: impl Iterator<Item = Obj>,
        seconds: f64,
        mut row: impl FnMut(&str, f64),
    ) -> u32 {
        let mut seen = 0;
        for c in channels {
            let mut buf = [0; 64];
            let name = label(unsafe { (api.name)(c) }, &mut buf);
            let Some(ch) = CHANNELS.iter().position(|e| e.0 == name) else {
                continue;
            };
            if ch == 4 {
                if unsafe { (api.format)(c) } != 1 {
                    continue;
                }
                let unit = label(unsafe { (api.unit)(c) }, &mut buf);
                let scale = match unit {
                    "nJ" => 1e-9,
                    "uJ" => 1e-6,
                    "mJ" => 1e-3,
                    _ => {
                        if !self.warned_scale {
                            log(&format!("Ignoring unknown GPU energy unit {unit}"));
                            self.warned_scale = true;
                        }
                        continue;
                    }
                };
                if seconds > 0.0 {
                    row(
                        "gpu_w",
                        unsafe { (api.value)(c, 0) } as f64 * scale / seconds,
                    );
                    seen |= 1 << ch;
                }
                continue;
            }
            let mut total = 0.0;
            let mut on = 0.0;
            let mut limited = 0.0;
            let mut power = 0.0;
            let mut mhz = 0.0;
            let mut powered = 0;
            for k in 0..unsafe { (api.count)(c) } {
                let r = unsafe { (api.residency)(c, k) } as f64;
                let state = label(unsafe { (api.state)(c, k) }, &mut buf);
                total += r;
                if ch <= 1 {
                    if matches!(state, "OFF" | "IDLE" | "DOWN") {
                        continue;
                    }
                    powered += 1;
                    on += r;
                    power += r * powered as f64;
                    if ch == 0
                        && let Some(rate) = self.rates.get(powered - 1)
                    {
                        mhz += r * rate;
                    }
                } else if state != if ch == 2 { "NO_CLTM" } else { "100%" } {
                    limited += r;
                }
            }
            if total <= 0.0 {
                continue;
            }
            seen |= 1 << ch;
            match ch {
                0 => {
                    row("gpu_on", 100.0 * on / total);
                    if on > 0.0 {
                        row("gpu_pstate", power / on);
                        if powered == self.rates.len() {
                            row("gpu_mhz", mhz / on);
                        }
                    }
                    if powered != self.rates.len() && !self.rates.is_empty() && !self.warned_count {
                        self.warned_count = true;
                        log(&format!(
                            "Ignoring frequency table with {} entries for {powered} powered states",
                            self.rates.len()
                        ));
                    }
                }
                1 => {
                    if on > 0.0 {
                        row("gpu_boost", power / on);
                    }
                }
                2 => row("gpu_cltm", 100.0 * limited / total),
                _ => row("gpu_droop", 100.0 * limited / total),
            }
        }
        seen
    }
}

fn role() -> i32 {
    let mut role = 0;
    let mut count = 1;
    let mut default = 0;
    // TASK_CATEGORY_POLICY has one task_role_t integer.
    if unsafe { task_policy_get(mach_task_self_, 1, &mut role, &mut count, &mut default) } == 0 {
        role
    } else {
        -1
    }
}

pub(crate) fn role_name(n: i32) -> &'static str {
    [
        "unspecified",
        "foreground app",
        "background app",
        "control app",
        "graphics server",
        "throttled app",
        "non-UI app",
        "default app",
        "darwin background app",
    ]
    .get(n as usize)
    .copied()
    .unwrap_or("unknown")
}

fn process_info() -> (isize, bool) {
    // SAFETY: arm64 objc_msgSend needs a typed signature for each selector.
    unsafe {
        let info: unsafe extern "C" fn(Id, Id) -> Id =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let thermal: unsafe extern "C" fn(Id, Id) -> isize =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let low_power: unsafe extern "C" fn(Id, Id) -> bool =
            core::mem::transmute(objc_msgSend as unsafe extern "C" fn());
        let pi = info(
            objc_getClass(c"NSProcessInfo".as_ptr()),
            sel_registerName(c"processInfo".as_ptr()),
        );
        (
            thermal(pi, sel_registerName(c"thermalState".as_ptr())),
            low_power(pi, sel_registerName(c"isLowPowerModeEnabled".as_ptr())),
        )
    }
}

fn sample(path: &Path) -> io::Result<()> {
    // QOS_CLASS_USER_INITIATED avoids timer coalescing at utility QoS.
    unsafe {
        pthread_set_qos_class_self_np(0x19, 0);
    }
    let mut file = BufWriter::new(File::create(path)?);
    writeln!(file, "t_s\tmetric\tvalue")?;
    file.flush()?;
    let pool = Pool::enter();
    let mut metrics = Metrics::default();
    let mut sub = Api::load().and_then(|api| {
        metrics.rates = load_frequencies();
        Subscription::start(api)
    });
    if sub.is_none() {
        log("No IOReport subscription. Writing process metrics only.");
    }
    let mut last_role = role();
    let rates = metrics
        .rates
        .iter()
        .map(|v| format!("{v:.0}"))
        .collect::<Vec<_>>()
        .join(" ");
    log(&format!(
        "Sampling every 100 ms into {}, GPU frequencies {} MHz, process role {}",
        path.display(),
        if rates.is_empty() { "unknown" } else { &rates },
        role_name(last_role)
    ));
    drop(pool);
    let mut previous = unsafe { now_ns() };
    let mut next = previous;
    let mut rows = String::with_capacity(640);
    let start = unsafe { g_t0_ns };
    loop {
        use core::fmt::Write as _;
        let _pool = Pool::enter();
        next = next.saturating_add(100_000_000);
        let now = unsafe { now_ns() };
        if next > now {
            thread::sleep(Duration::from_nanos(next - now));
        } else {
            next = now;
        }
        let current = sub.as_ref().map(Subscription::sample);
        let time = unsafe { now_ns() };
        let elapsed = time.saturating_sub(start) as f64 / 1e9;
        let span = time.saturating_sub(previous) as f64;
        previous = time;
        rows.clear();
        let mut row = |name: &str, value: f64| {
            let _ = writeln!(&mut rows, "{elapsed:.3}\t{name}\t{value:.3}");
        };
        row("dt_ms", span / 1e6);
        if let (Some(gpu), Some(current)) = (&mut sub, current) {
            gpu.collect(current, span / 1e9, &mut metrics, &mut row);
        }
        let role = role();
        if role >= 0 {
            row("role", f64::from(role));
        }
        let (thermal, low) = process_info();
        row("thermal", thermal as f64);
        row("low_power", f64::from(low));
        if role != last_role {
            log(&format!(
                "Process role {} -> {}",
                role_name(last_role),
                role_name(role)
            ));
            last_role = role;
        }
        file.write_all(rows.as_bytes())?;
        file.flush()?;
    }
}

#[unsafe(no_mangle)]
pub(crate) extern "C" fn dm_sysprof_start() {
    static ONCE: AtomicBool = AtomicBool::new(false);
    if ONCE.swap(true, Ordering::AcqRel) {
        return;
    }
    let Some(path) = std::env::var_os("DM_SYSPROF").filter(|p| !p.is_empty()) else {
        return;
    };
    let result = thread::Builder::new()
        .name("dm-sysprof".into())
        .spawn(move || {
            if let Err(e) = sample(Path::new(&path)) {
                log(&format!("Sampler stopped: {e}"));
            }
        });
    if let Err(e) = result {
        log(&format!("Could not start sampler: {e}"));
    }
}
