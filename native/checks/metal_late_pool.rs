// Both implementations see identical synthetic registrations, fences,
// texture bytes and memory-pressure changes. Compare uploaded bytes and
// observable ARC, buffer reuse, query, residency and probe events in order.
use super::*;
use std::{cell::RefCell, mem::zeroed};

#[repr(C)]
struct Api {
    init: unsafe extern "C" fn(*mut Registration, i32),
    probe: unsafe extern "C" fn(u64, u64, u64, u32, u32),
    stamp: unsafe extern "C" fn(u32, i32, i32, *const u32, usize),
    bump: unsafe extern "C" fn(i32, i32),
    query: unsafe extern "C" fn(i32),
    stand: unsafe extern "C" fn(*const Registration, i32),
    limit: unsafe extern "C" fn(i32, i32, u64, u64, u64, u64),
    length: unsafe extern "C" fn(i32, i32) -> i32,
    patch_ids: unsafe extern "C" fn(*const i32, i32, i32, i32, i32),
    begin: unsafe extern "C" fn(i32),
    mark: unsafe extern "C" fn(i32, i32),
    add: unsafe extern "C" fn(i32, *mut IdList, i32),
    keep: unsafe extern "C" fn(i32, *mut IdList, *const IdList),
    build: unsafe extern "C" fn(i32, i32, i32),
    log: unsafe extern "C" fn(i32, u32, u64, u32),
    spare: unsafe extern "C" fn(i32, usize, u64, u64, usize),
    replay: unsafe extern "C" fn(i32, i32, i32, u64, i32, u32),
    logs: *mut Log,
    marks: *mut Marks,
}

unsafe extern "C" {
    static reference: Api;
    static installed: Api;
    fn objc_autoreleasePoolPush() -> *mut c_void;
    fn objc_autoreleasePoolPop(p: *mut c_void);
}
#[unsafe(export_name = "dm_log")]
extern "C" fn log_failure(_: *const c_char) {
    std::process::abort()
}
#[unsafe(export_name = "nvn_sparse_pool")]
extern "C" fn sparse(p: Arg) -> i32 {
    (!p.is_null()).into()
}
#[unsafe(export_name = "nvn_sparse_copy")]
unsafe extern "C" fn gather(p: Arg, dst: *mut u8, address: u64, bytes: u64) -> u64 {
    if unsafe { *p.cast::<u8>() } != 0 {
        return bytes;
    }
    unsafe { ptr::copy_nonoverlapping(address as *const u8, dst, bytes as usize) };
    0
}

#[derive(PartialEq)]
enum Event {
    Value(u32, [u64; 4]),
    Bytes(u32, Vec<u8>),
}
impl Event {
    fn tag(&self) -> u32 {
        match self {
            Self::Value(t, _) | Self::Bytes(t, _) => *t,
        }
    }
}
thread_local! {
    static EVENTS: RefCell<Vec<Event>>=const{RefCell::new(Vec::new())};
}
#[unsafe(no_mangle)]
extern "C" fn observe(tag: u32, a: u64, b: u64, c: u64, d: u64) {
    EVENTS.with_borrow_mut(|v| v.push(Event::Value(tag, [a, b, c, d])));
}
#[unsafe(no_mangle)]
unsafe extern "C" fn observe_bytes(tag: u32, data: *const u8, n: usize) {
    let contents = unsafe { slice::from_raw_parts(data, n) };
    EVENTS.with_borrow_mut(|v| v.push(Event::Bytes(tag, contents.to_vec())));
}

fn ids(api: &Api, i: i32) {
    let k = i % 6;
    unsafe {
        let marks = api.marks.add(k as usize);
        if i % 37 == 0 {
            (*marks).epoch = u32::MAX
        }
        (api.begin)(k);
        let mut old: IdList = zeroed();
        let mut new: IdList = zeroed();
        let mut input = Vec::new();
        let n = if i % 83 == 0 { 32770 } else { 75 + i * 5 };
        for j in 0..n {
            let id = if n > 32768 {
                j
            } else {
                (j * 531 + i) % 1717 - 32
            };
            input.push(id);
            (api.add)(k, &mut old, id);
            (api.add)(k, &mut old, id);
        }
        (api.begin)(k);
        for &id in input.iter().step_by(17) {
            (api.mark)(k, id)
        }
        (api.add)(k, &mut new, 4711 + i * 421);
        (api.keep)(k, &mut new, &old);
        observe(
            27,
            (*marks).cap as u64,
            (*marks).epoch.into(),
            new.n as u64,
            new.cap as u64,
        );
        for l in [&old, &new] {
            if l.n > 0 {
                observe_bytes(28, l.ids.cast(), l.n as usize * 4)
            }
            free(l.ids.cast());
        }
        (api.patch_ids)(input.as_ptr(), n, i % 19, 2000 - i, i % 2);
        for bound in [0, 1, 4096, 65536, 1048576] {
            let need = bound + i % 29 - 14;
            let cap = if i % 2 == 0 { 0 } else { bound + i * 4 };
            observe(29, (api.length)(need, cap) as u64, 0, 0, 0);
        }
    }
}

fn tables(api: &Api, i: u32) {
    let k = (i % 40) as i32;
    let count = 2 + i * 17 % 963;
    let lead = (i % 2) as i32;
    unsafe {
        (api.build)(k, count as i32, lead);
        let log = api.logs.add(k as usize);
        let cap = (*log).cap;
        let n = cap * 2 + i % cap;
        for j in 0..n {
            (api.log)(
                k,
                (j * 17) % (count + 1),
                u64::from(j) * 99817 + u64::from(i),
                j * 37,
            );
        }
        (api.log)(-1, 0, 0, 0);
        (api.log)(40, 0, 0, 0);
        observe(
            30,
            cap.into(),
            (*log).end,
            (*log).build,
            (*log).leads.is_null().into(),
        );
        observe_bytes(31, (*log).indices.cast(), cap as usize * 4);
        observe_bytes(32, (*log).values.cast(), cap as usize * 8);
        if lead != 0 {
            observe_bytes(33, (*log).leads.cast(), cap as usize * 4)
        }
        let bytes = 65536;
        let limit = (3 + i as usize % 8) * bytes;
        for j in 0..5 {
            let slot = if j == 0 {
                -1
            } else if j == 1 {
                (k + 1) % 40
            } else {
                k
            };
            let len = if j == 2 { bytes * 2 } else { bytes };
            let fence = if i.is_multiple_of(4) {
                1000
            } else {
                10 + j as u64
            };
            let pos = if i % 4 == 1 { n - cap - 1 } else { n - cap + j };
            (api.spare)(slot, len, fence, u64::from(pos), limit);
        }
        if i.is_multiple_of(9) {
            (api.build)(k, count as i32, lead)
        }
        (api.replay)(k, count as i32, lead, 500, 0, i);
        // Force allocation failure after trimming every spare.
        (api.spare)(k, bytes, 1, 0, 1024);
        (api.replay)(k, count as i32, lead, 500, -1, i);
        (api.replay)(k, count as i32, lead, 500, 0, i);
    }
}

fn registrations(i: u32) -> Vec<Registration> {
    let n = if i.is_multiple_of(23) {
        4301
    } else {
        257 + i % 41
    };
    (0..n)
        .map(|j| {
            let mut r: Registration = unsafe { zeroed() };
            let z = 11 * i + 31 * j;
            r.ok = (!z.is_multiple_of(29)).into();
            r.gone = z.is_multiple_of(17).into();
            r.retired = (z % 5 < 4).into();
            r.has_view = (!z.is_multiple_of(3)).into();
            if z.is_multiple_of(13) {
                r.view = ptr::dangling::<u8>().cast()
            }
            r.texture.serial = u64::from(z);
            r.texture.layout.layers = z % 93;
            r.texture.layout.size = if j % 5 == 0 {
                0
            } else {
                u64::from(z % 5000) * 8192
            };
            r.texture.d = TexDesc {
                target: (z % 11) as i32,
                flags: (z & 8) as i32,
                width: z % 12345,
                height: z % 3984,
                depth: z % 432,
                levels: z % 13,
                samples: 1 << (z % 5),
                ..TexDesc::default()
            };
            r.descriptor.flags = (z * 13 % 16) as u8;
            r.descriptor.target = (j % 11) as u8;
            r.descriptor.level = (z % 5) as u8;
            r.descriptor.levels = (z % 7) as u8;
            r.descriptor.layer = (z % 8) as u16;
            r.descriptor.layers = (z % 13) as u16;
            r
        })
        .collect()
}

fn stand(api: &Api, i: u32) {
    let mut r: Registration = unsafe { zeroed() };
    r.texture.d = TexDesc {
        target: [1, 4, 4, 7, 1, 4, 2][i as usize % 7],
        width: i * 73 % 240 + 1,
        height: i * 41 % 157 + 1,
        depth: i % 10 + 1,
        levels: if i.is_multiple_of(3) {
            1
        } else {
            1 + (i / 3) % 8
        },
        format: [1, 6, 12, 0x2e, 0x19, 0x41, 0x44, 0x79, 0x86, 0][i as usize % 10],
        gob_order: (i % 2) as u16,
        ..TexDesc::default()
    };
    if i.is_multiple_of(4) {
        r.has_view = 1;
        r.descriptor.flags = if i.is_multiple_of(8) { 2 } else { 10 };
        r.descriptor.layer = (i % 4) as u16;
        r.descriptor.layers = (i % 7) as u16;
        r.descriptor.target = (i % 11) as u8;
    }
    unsafe { crate::layout::nvn_tex_layout(&r.texture.d, &mut r.texture.layout) };
    let bytes: Vec<u8> = (0..r.texture.layout.size as usize)
        .map(|j| (j * 127 + i as usize) as u8)
        .collect();
    r.texture.mem = bytes.as_ptr();
    let unmapped = u8::from(i.is_multiple_of(7));
    if !i.is_multiple_of(3) {
        r.texture.pool = ptr::from_ref(&unmapped).cast()
    }
    unsafe { (api.stand)(&r, (!i.is_multiple_of(5)).into()) };
}

fn trial(api: &Api, i: u32) -> Vec<Event> {
    let pool = unsafe { objc_autoreleasePoolPush() };
    let mut regs = registrations(i);
    let n = regs.len();
    unsafe {
        (api.init)(regs.as_mut_ptr(), n as i32);
        // Queue more frames than ring entries before allowing completions.
        let first = u64::from(i) * 32 + 1;
        for j in 0..23u64 {
            let flags = if j < 18 {
                1 | 128 | 256
            } else {
                (i * 497 + j as u32 * 733) % 8192
            };
            (api.probe)(first + j, first - 1, first + j, i * 100 + j as u32, flags);
        }
        (api.probe)(first + 25, first + 20, first + 25, i * 100 + 26, 1025);
        (api.probe)(first + 27, first + 27, first + 27, i * 100 + 29, 3585);
        let words = 1 + n / 32;
        let data: Vec<_> = (0..words * 21)
            .map(|j| (j as u32).wrapping_mul(2876556677).rotate_left(i))
            .collect();
        for (clear, touch) in [(0, 1), (1, 0), (1, 1), (-1, 1), (-1, 0)] {
            (api.stamp)(i + 111, clear, touch, data.as_ptr(), words);
            for r in &regs {
                observe(34, r.used.into(), 0, 0, 0);
            }
        }
        for j in 0..4 {
            let want = u64::from(i % 60) * 655360;
            (api.limit)(
                i as i32 % 30 - 5,
                n as i32,
                first,
                want,
                j * 655360,
                j * 11934567,
            );
        }
        let base = (i % 11) as i32;
        (api.query)(base);
        (api.query)(base);
        (api.bump)(1, 1);
        (api.query)(base);
        for j in 12..128 {
            regs[j as usize].texture.d.width += 7;
            (api.bump)(j, 0);
        }
        (api.query)(base);
        (api.bump)(-1, 2);
        (api.query)(base);
        (api.query)(base + 1);
        if i.is_multiple_of(37) {
            for j in 0..32768 {
                (api.bump)(j, 1)
            }
            (api.query)(base + 1);
        }
        stand(api, i);
        ids(api, i as i32);
        tables(api, i);
        objc_autoreleasePoolPop(pool);
    }
    EVENTS.take()
}

pub(super) fn run() {
    let mut total = 0usize;
    let mut transfers = 0;
    let mut seen = [0usize; 43];
    for i in 0..512 {
        let expected = trial(unsafe { &reference }, i);
        let actual = trial(unsafe { &installed }, i);
        assert_eq!(expected.len(), actual.len(), "round {i} length");
        for (j, (a, b)) in expected.iter().zip(&actual).enumerate() {
            if a != b {
                if let (Event::Value(tag, left), Event::Value(_, right)) = (a, b) {
                    panic!("round {i} event {j} tag {tag} {left:?} vs {right:?}")
                }
                panic!(
                    "round {i} event {j}, differing byte traces {} vs {}",
                    a.tag(),
                    b.tag()
                )
            }
            seen[a.tag() as usize] += 1;
            if let Event::Value(18, [1, ..]) = a {
                transfers += 1
            }
        }
        total += expected.len();
    }
    assert!(
        seen.iter().all(|&n| n > 0) && transfers >= 200,
        "coverage {seen:?} uploads {transfers}"
    );
    println!(
        "Metal pool logs, spares, IDs, queries, stand-ins, residency and pressure matched 512 paired rounds, {total} events and {transfers} transfers"
    );
}
