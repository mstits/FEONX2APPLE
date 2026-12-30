//! Drive the same CF channel names, units and synthetic residencies into
//! both implementations and compare the resulting TSV rows byte for byte.
#[path = "../sysprof.rs"]
mod native;
use std::{
    env,
    ffi::{CStr, CString, c_char, c_void},
    fs,
    path::{Path, PathBuf},
    ptr::{self, null},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
type Obj = *const c_void;
type Text = *const c_char;
#[repr(C)]
struct Out {
    file: *mut c_void,
    time: f64,
    seen: u32,
}

unsafe extern "C" {
    fn load_freqs();
    fn role_name(r: i32) -> Text;
    fn read_delta(data: Obj, secs: f64, out: *mut Out);
    static mut g_freq: [f64; 32];
    static mut g_nfreq: i32;
    static mut ir_name: unsafe extern "C" fn(Obj) -> Obj;
    static mut ir_unit: unsafe extern "C" fn(Obj) -> Obj;
    static mut ir_format: unsafe extern "C" fn(Obj) -> i32;
    static mut ir_nstates: unsafe extern "C" fn(Obj) -> i32;
    static mut ir_state_name: unsafe extern "C" fn(Obj, i32) -> Obj;
    static mut ir_residency: unsafe extern "C" fn(Obj, i32) -> i64;
    static mut ir_value: unsafe extern "C" fn(Obj, i32) -> i64;
    static kCFTypeDictionaryKeyCallBacks: u8;
    fn CFStringCreateWithCString(alloc: Obj, bytes: Text, enc: u32) -> Obj;
    fn CFRelease(o: Obj);
    fn CFDataCreate(alloc: Obj, bytes: *const u8, n: isize) -> Obj;
    fn CFArrayCreateMutable(alloc: Obj, n: isize, cb: Obj) -> Obj;
    fn CFArrayAppendValue(a: Obj, obj: Obj);
    fn CFDictionaryCreateMutable(alloc: Obj, n: isize, keys: Obj, vals: Obj) -> Obj;
    fn CFDictionarySetValue(d: *mut c_void, key: Obj, value: Obj);
    fn fopen(path: Text, mode: Text) -> *mut c_void;
    fn fclose(f: *mut c_void) -> i32;
}

#[unsafe(no_mangle)]
static g_t0_ns: u64 = 0;
#[unsafe(no_mangle)]
extern "C" fn now_ns() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

static TABLE: Mutex<Vec<u8>> = Mutex::new(vec![]);
static READY: AtomicBool = AtomicBool::new(false);
#[unsafe(no_mangle)]
extern "C" fn ref_IOServiceNameMatching(_: Text) -> Obj {
    null()
}
#[unsafe(no_mangle)]
unsafe extern "C" fn ref_IOServiceGetMatchingServices(_: u32, _: Obj, out: *mut u32) -> i32 {
    READY.store(true, Ordering::Relaxed);
    unsafe {
        *out = 1;
    }
    0
}
#[unsafe(no_mangle)]
extern "C" fn ref_IOObjectRelease(_: u32) -> i32 {
    0
}
#[unsafe(no_mangle)]
extern "C" fn ref_IOIteratorNext(_: u32) -> u32 {
    u32::from(READY.swap(false, Ordering::Relaxed))
}
#[unsafe(no_mangle)]
extern "C" fn ref_IORegistryEntryCreateCFProperty(_: u32, _: Obj, _: Obj, _: u32) -> Obj {
    let table = TABLE.lock().unwrap();
    unsafe { CFDataCreate(null(), table.as_ptr(), table.len() as isize) }
}
#[unsafe(no_mangle)]
extern "C" fn ref_IORegistryEntryCreateCFProperties(_: u32, _: *mut Obj, _: Obj, _: u32) -> i32 {
    1
}

struct StringRef(Obj);
impl StringRef {
    fn new(text: &str) -> Self {
        let c = CString::new(text).unwrap();
        Self(unsafe { CFStringCreateWithCString(null(), c.as_ptr(), 0x0800_0100) })
    }
}
impl Drop for StringRef {
    fn drop(&mut self) {
        unsafe { CFRelease(self.0) }
    }
}
struct Channel {
    name: StringRef,
    unit: StringRef,
    format: i32,
    value: i64,
    states: Vec<(StringRef, i64)>,
}
unsafe extern "C" fn name(p: Obj) -> Obj {
    unsafe { (*p.cast::<Channel>()).name.0 }
}
unsafe extern "C" fn unit(p: Obj) -> Obj {
    unsafe { (*p.cast::<Channel>()).unit.0 }
}
unsafe extern "C" fn format(p: Obj) -> i32 {
    unsafe { (*p.cast::<Channel>()).format }
}
unsafe extern "C" fn count(p: Obj) -> i32 {
    unsafe { (*p.cast::<Channel>()).states.len() as i32 }
}
unsafe extern "C" fn value(p: Obj, _: i32) -> i64 {
    unsafe { (*p.cast::<Channel>()).value }
}
unsafe extern "C" fn state(p: Obj, k: i32) -> Obj {
    unsafe { (&*p.cast::<Channel>()).states[k as usize].0.0 }
}
unsafe extern "C" fn residency(p: Obj, k: i32) -> i64 {
    unsafe { (&*p.cast::<Channel>()).states[k as usize].1 }
}

fn compare(file: &Path, i: usize) {
    let n = 1 + i % 15;
    let mut table = vec![0; 8];
    for k in 0..n + usize::from(i.is_multiple_of(7)) {
        let mut freq = 350 + ((17 + k * 417 + i * 27) % 1700) as u32;
        if i.is_multiple_of(23) {
            freq = 0;
        }
        table.extend((freq * if i % 2 == 1 { 1000u32 } else { 1_000_000 }).to_le_bytes());
        table.extend([0; 4]);
    }
    let rates = native::frequencies(&table);
    *TABLE.lock().unwrap() = table;
    unsafe {
        g_nfreq = 0;
        load_freqs();
        let raw = ptr::addr_of!(g_freq).read();
        assert_eq!(rates, &raw[..g_nfreq as usize]);
        ir_name = name;
        ir_unit = unit;
        ir_format = format;
        ir_nstates = count;
        ir_value = value;
        ir_state_name = state;
        ir_residency = residency;
    }
    let channels: Vec<_> = [
        "GPUPH",
        "BSTGPUPH",
        "GPU_CLTM",
        "GPUDVDH",
        "GPU Energy",
        "unknown",
    ]
    .into_iter()
    .enumerate()
    .map(|(j, label)| {
        let mut states = vec![];
        for k in 0..n + 3 {
            let state = match (j, k) {
                (0 | 1, 0) => "OFF",
                (0 | 1, 1) => "IDLE",
                (0 | 1, 2) => "DOWN",
                (2, 0) => "NO_CLTM",
                (3, 0) => "100%",
                _ => "ACTIVE",
            };
            let r = if i.is_multiple_of(29) || (i.is_multiple_of(9) && k >= 3) {
                0
            } else {
                ((i * 57 + k * 331 + 41) % 17001) as i64
            };
            states.push((StringRef::new(state), r));
        }
        Channel {
            name: StringRef::new(label),
            unit: StringRef::new(["nJ", "uJ", "mJ", "unused"][i % 4]),
            format: i32::from(!i.is_multiple_of(11)),
            value: 137001 + (i * 107) as i64,
            states,
        }
    })
    .collect();
    let secs = if i.is_multiple_of(17) {
        0.0
    } else {
        0.1 + i as f64 / 10003.0
    };
    let key = StringRef::new("IOReportChannels");
    let path = CString::new(file.as_os_str().as_encoded_bytes()).unwrap();
    let mut out = Out {
        file: unsafe { fopen(path.as_ptr(), c"w".as_ptr()) },
        time: i as f64 / 4.0,
        seen: 0,
    };
    assert!(!out.file.is_null());
    unsafe {
        let list = CFArrayCreateMutable(null(), 0, null());
        for channel in &channels {
            CFArrayAppendValue(list, ptr::from_ref(channel).cast());
        }
        let dict = CFDictionaryCreateMutable(
            null(),
            0,
            ptr::addr_of!(kCFTypeDictionaryKeyCallBacks).cast(),
            null(),
        );
        CFDictionarySetValue(dict.cast_mut(), key.0, list);
        read_delta(dict, secs, &mut out);
        CFRelease(dict);
        CFRelease(list);
        assert_eq!(fclose(out.file), 0);
    }
    let api = native::Readings {
        name,
        unit,
        format,
        count,
        state,
        residency,
        value,
    };
    let mut metrics = native::Metrics::default();
    metrics.rates = rates;
    let mut actual = String::new();
    let seen = unsafe {
        metrics.read(
            &api,
            channels.iter().map(|c| ptr::from_ref(c).cast()),
            secs,
            |label, v| {
                use std::fmt::Write;
                writeln!(&mut actual, "{:.3}\t{label}\t{v:.3}", out.time).unwrap();
            },
        )
    };
    assert_eq!(seen, out.seen, "round {i}");
    assert_eq!(actual, fs::read_to_string(file).unwrap(), "round {i}");
}

fn smoke() {
    let path = PathBuf::from(env::var_os("DM_SYSPROF").unwrap());
    native::dm_sysprof_start();
    native::dm_sysprof_start();
    for _ in 0..100 {
        std::thread::sleep(Duration::from_millis(50));
        let Ok(text) = fs::read_to_string(&path) else {
            continue;
        };
        if text.matches("\tlow_power\t").count() >= 3 {
            assert!(text.starts_with("t_s\tmetric\tvalue\n"));
            assert!(text.matches("\tdt_ms\t").count() >= 3);
            assert!(text.matches("\tthermal\t").count() >= 3);
            for line in text.lines().skip(1) {
                let cols: Vec<_> = line.split('\t').collect();
                assert_eq!(cols.len(), 3);
                assert!(cols[0].parse::<f64>().unwrap().is_finite());
                assert!(cols[2].parse::<f64>().unwrap().is_finite());
            }
            println!(
                "Profiler smoke passed, GPU sample present: {}",
                text.contains("\tgpu_on\t")
            );
            return;
        }
    }
    panic!("Sampler did not publish three complete intervals");
}

fn main() {
    let arg = env::args().nth(1).unwrap();
    if arg == "--sample" {
        return smoke();
    }
    native::dm_sysprof_start(); // disabled, with an empty environment.
    let path = Path::new(&arg).join("reference.tsv");
    for role in -5..20 {
        assert_eq!(
            native::role_name(role).as_bytes(),
            unsafe { CStr::from_ptr(role_name(role)) }.to_bytes()
        );
    }
    for i in 0..200 {
        compare(&path, i);
    }
    println!(
        "System profiling: 200 matching GPU frequency and metric tables plus 25 process roles"
    );
}
