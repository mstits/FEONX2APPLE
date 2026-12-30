//! Differential fixtures for NVN's renderer-owned replay tables and edge polling.
mod parity;
use core::{ffi::c_void, ptr};
use std::sync::Mutex;

type Value = *mut c_void;
type Release = Option<unsafe extern "C" fn(Value)>;
#[derive(Default)]
#[repr(C)]
struct Map {
    keys: *mut u8,
    vals: *mut Value,
    len: u32,
    cap: u32,
    count: u32,
}

parity::paired! {
    fn nvn_hm_hash(key: *const u8, len: u32) -> u64;
    fn nvn_hm_init(m: *mut Map, len: u32);
    fn nvn_hm_get(m: *const Map, key: *const u8) -> Value;
    fn nvn_hm_grow(m: *mut Map);
    fn nvn_hm_put(m: *mut Map, key: *const u8, value: Value) -> Value;
    fn nvn_hm_del(m: *mut Map, key: *const u8) -> Value;
    fn nvn_hm_clear(m: *mut Map, release: Release);
    fn nvn_ft_hash(p: *const u8, len: usize) -> u64;
}

unsafe extern "C" {
    fn free(p: Value);
}

impl Drop for Map {
    fn drop(&mut self) {
        unsafe {
            free(self.keys.cast());
            free(self.vals.cast());
        }
    }
}

// Compare the physical slot order as well as lookup results. Several Metal
// loops walk the occupied slots themselves and call free on both arrays.
fn compare(a: &Map, b: &Map) {
    assert_eq!((a.len, a.cap, a.count), (b.len, b.cap, b.count));
    let mut occupied = 0;
    for slot in 0..a.cap as usize {
        unsafe {
            let value = a.vals.add(slot).read();
            assert_eq!(value, b.vals.add(slot).read(), "slot {slot}");
            if !value.is_null() {
                occupied += 1;
                let len = a.len as usize;
                let bytes = |map: &Map| core::slice::from_raw_parts(map.keys.add(slot * len), len);
                assert_eq!(bytes(a), bytes(b));
            }
        }
    }
    assert_eq!(occupied, a.count);
}

static RELEASED: Mutex<Vec<usize>> = Mutex::new(Vec::new());

unsafe extern "C" fn record(value: Value) {
    RELEASED.lock().unwrap().push(value.addr());
}

fn clear(a: &mut Map, b: &mut Map) {
    let count = a.count;
    unsafe { native::nvn_hm_clear(a, Some(record)) };
    let order = std::mem::take(&mut *RELEASED.lock().unwrap());
    assert_eq!(order.len(), count as usize);
    unsafe { reference::nvn_hm_clear(b, Some(record)) };
    assert_eq!(order, std::mem::take(&mut *RELEASED.lock().unwrap()));
    compare(a, b);
}

fn replay(len: usize, rng: &mut parity::Rng) {
    let (mut a, mut b) = (Map::default(), Map::default());
    unsafe {
        native::nvn_hm_init(&mut a, len as u32);
        reference::nvn_hm_init(&mut b, len as u32);
    }
    compare(&a, &b);
    // Shift the keys by all eight byte offsets. End each allocation at
    // the last key byte so ASan also checks short, non-word-sized tails.
    let keys: Vec<_> = (0..384)
        .map(|i| {
            (0..len + i % 8)
                .map(|_| rng.word() as u8)
                .collect::<Vec<_>>()
        })
        .collect();
    for step in 0..8192 {
        let i = rng.word() as usize % keys.len();
        let key = keys[i][i % 8..].as_ptr();
        let value = ptr::without_provenance_mut(step + 1);
        unsafe {
            assert_eq!(
                native::nvn_hm_hash(key, a.len),
                reference::nvn_hm_hash(key, b.len)
            );
            match rng.word() % 8 {
                0..=3 => assert_eq!(
                    native::nvn_hm_put(&mut a, key, value),
                    reference::nvn_hm_put(&mut b, key, value)
                ),
                4..=6 => assert_eq!(
                    native::nvn_hm_del(&mut a, key),
                    reference::nvn_hm_del(&mut b, key)
                ),
                _ => {}
            }
            assert_eq!(native::nvn_hm_get(&a, key), reference::nvn_hm_get(&b, key));
            assert_eq!((a.cap, a.count), (b.cap, b.count));
            match step {
                2048 => {
                    native::nvn_hm_grow(&mut a);
                    reference::nvn_hm_grow(&mut b);
                }
                4096 => clear(&mut a, &mut b),
                6144 => {
                    native::nvn_hm_clear(&mut a, None);
                    reference::nvn_hm_clear(&mut b, None);
                }
                _ => {}
            }
        }
        if step % 64 == 0 {
            compare(&a, &b);
        }
    }
    compare(&a, &b);
    clear(&mut a, &mut b);
    clear(&mut a, &mut b);
}

fn main() {
    let mut rng = parity::Rng(0x406d_f3bb);
    let bytes: Vec<_> = (0..65536 + 8).map(|_| rng.word() as u8).collect();
    let mut count = 0;
    for len in (0..=256).chain([511, 512, 4095, 4096, 16383, 16384, 16385, 65536]) {
        for offset in 0..8 {
            let data = bytes[offset..offset + len].to_vec();
            let p = bytes[offset..].as_ptr();
            unsafe {
                let expected = reference::nvn_ft_hash(p, len);
                assert_eq!(native::nvn_ft_hash(p, len), expected);
                assert_eq!(native::nvn_ft_hash(data.as_ptr(), len), expected);
            }
            count += 1;
        }
    }
    unsafe {
        assert_eq!(
            native::nvn_ft_hash(ptr::null(), 0),
            reference::nvn_ft_hash(ptr::null(), 0)
        );
        assert_eq!(native::nvn_ft_hash(ptr::null(), 8), 0);
        assert_eq!(native::nvn_hm_hash(ptr::null(), 8), 0);
    }
    let widths = [0, 1, 3, 4, 7, 8, 9, 15, 16, 20, 24, 25, 64, 440];
    for len in widths {
        replay(len, &mut rng);
    }
    println!(
        "Matched {count} texture ranges and {} replay operations",
        widths.len() * 8192
    );
}
