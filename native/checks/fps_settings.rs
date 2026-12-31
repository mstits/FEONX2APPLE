use std::ffi::c_char;

include!(env!("FEO_FB_SOURCE"));

#[repr(C)]
struct Module {
    base: usize,
    size: usize,
    text_end: usize,
    ro_off: usize,
    data_off: usize,
    file_image_len: usize,
    back_off: usize,
    native_fps_blocked: i32,
}

unsafe extern "C" {
    static mach_task_self_: u32;
    fn vm_read_overwrite(task: u32, addr: usize, bytes: usize, dest: usize, got: *mut usize)
    -> i32;
    fn dm_log(fmt: *const c_char, ...);
    fn prepare(trial: u32, expected: *mut usize) -> *const Module;
    fn compare_log();
}

fn read<const N: usize>(addr: usize) -> Option<[u8; N]> {
    let mut out = [0; N];
    read_into(addr, &mut out).then_some(out)
}
fn read_into(addr: usize, out: &mut [u8]) -> bool {
    let mut got = 0;
    let ok = unsafe {
        vm_read_overwrite(
            mach_task_self_,
            addr,
            out.len(),
            out.as_mut_ptr() as usize,
            &mut got,
        )
    };
    ok == 0 && got == out.len()
}
static mut MODULE: *const Module = std::ptr::null();
fn mains() -> impl DoubleEndedIterator<Item = *const Module> {
    std::iter::once(unsafe { MODULE })
}

fn main() {
    let mut total = 0;
    for i in 0..512 {
        let mut want = [0usize; 16];
        unsafe {
            MODULE = prepare(i, want.as_mut_ptr());
        }
        let got = fb::find();
        let mut state = [0usize; 16];
        state[..8].copy_from_slice(&[
            got.n as usize,
            got.base,
            got.ti,
            got.registry,
            got.reg_ptr,
            got.ncache,
            got.off_rate as usize,
            got.off_max as usize,
        ]);
        state[8..].copy_from_slice(&got.cache);
        assert_eq!(state, want, "trial {i}");
        unsafe {
            compare_log();
        }
        total += got.n;
    }
    println!(
        "512 settings scans, {total} active and {} rejected matched the pinned detector and logs",
        512 - total
    );
}
