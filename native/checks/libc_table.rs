//! Check the actual linker sections and the pinned host's import lookup.
use std::{
    collections::BTreeMap,
    ffi::{CStr, CString, c_char, c_void},
    mem::transmute,
    slice,
};

#[repr(C)]
struct Entry {
    name: *const c_char,
    function: *const c_void,
}
unsafe extern "C" {
    fn entries(section: *const c_char, bytes: *mut usize) -> *const Entry;
    fn lookup(name: *const c_char) -> *const c_void;
}

fn table(section: &CStr) -> BTreeMap<&'static CStr, *const c_void> {
    let mut size = 0;
    let ptr = unsafe { entries(section.as_ptr(), &mut size) };
    assert!(!ptr.is_null() && ptr.is_aligned());
    assert_eq!(size, 63 * size_of::<Entry>());
    let mut map = BTreeMap::new();
    for item in unsafe { slice::from_raw_parts(ptr, 63) } {
        assert!(!item.name.is_null() && !item.function.is_null());
        let name = unsafe { CStr::from_ptr(item.name) };
        assert!(
            map.insert(name, item.function).is_none(),
            "duplicate {name:?}"
        );
    }
    map
}

fn main() {
    let reference = table(c"refhle");
    let actual = table(c"swhle");
    assert_eq!(actual, reference);
    for (&name, &function) in &reference {
        assert_eq!(unsafe { lookup(name.as_ptr()) }, function, "{name:?}");
    }
    assert_eq!(actual[c"mktime"], actual[c"timegm"]);
    assert_eq!(actual[c"localtime_r"], actual[c"gmtime_r"]);

    // Use the resolved pointers only after comparing them with the actual
    // libSystem addresses in the C table. Darwin struct tm fits in 64 bytes.
    type Tm = [u64; 8];
    let utc: unsafe extern "C" fn(*const i64, *mut Tm) -> *mut Tm =
        unsafe { transmute(actual[c"localtime_r"]) };
    let epoch: unsafe extern "C" fn(*mut Tm) -> i64 = unsafe { transmute(actual[c"mktime"]) };
    let round: unsafe extern "C" fn(f32) -> i64 = unsafe { transmute(actual[c"lroundf"]) };
    let nlen: unsafe extern "C" fn(*const c_char, usize) -> usize =
        unsafe { transmute(actual[c"strnlen"]) };
    for i in 0..256 {
        let name = CString::new(format!("missing_{}", "x".repeat(i))).unwrap();
        assert!(unsafe { lookup(name.as_ptr()) }.is_null());
        let limit = (i * 13) % 257;
        assert_eq!(
            unsafe { nlen(name.as_ptr(), limit) },
            name.as_bytes().len().min(limit)
        );
        let value = (i as f32 - 127.5) * 17.0;
        assert_eq!(unsafe { round(value) }, value.round() as i64);
        // Darwin timegm rejects dates before 1900.
        let time = (i as i64 - 104) * 20_213_401;
        let mut tm = [0; 8];
        let ptr = &raw mut tm;
        assert_eq!(unsafe { utc(&time, ptr) }, ptr);
        assert_eq!(unsafe { epoch(ptr) }, time);
    }
    println!(
        "All 63 libc import addresses matched, 256 resolver, text, math and UTC trials passed"
    );
}
