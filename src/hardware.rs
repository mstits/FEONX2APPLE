use objc2_metal::{MTLCreateSystemDefaultDevice, MTLDevice};
mod controllers;

#[repr(C)]
struct Address {
    selector: u32,
    scope: u32,
    element: u32,
}
#[link(name = "CoreAudio", kind = "framework")]
unsafe extern "C" {
    fn AudioObjectGetPropertyData(
        object: u32,
        address: *const Address,
        qualifier_size: u32,
        qualifier: *const std::ffi::c_void,
        size: *mut u32,
        data: *mut std::ffi::c_void,
    ) -> i32;
}
fn read<const N: usize>(object: u32, selector: &[u8; 4]) -> Option<[u8; N]> {
    let address = Address {
        selector: u32::from_be_bytes(*selector),
        scope: u32::from_be_bytes(*b"glob"),
        element: 0,
    };
    let mut bytes = [0; N];
    let mut size = N as u32;
    // CoreAudio writes at most size bytes synchronously. Copy through aligned storage.
    let mut storage = 0u64;
    if N > 8 {
        return None;
    }
    let status = unsafe {
        AudioObjectGetPropertyData(
            object,
            &address,
            0,
            std::ptr::null(),
            &mut size,
            (&raw mut storage).cast(),
        )
    };
    if status != 0 || size as usize != N {
        return None;
    }
    bytes.copy_from_slice(&storage.to_ne_bytes()[..N]);
    Some(bytes)
}
fn audio() -> Option<String> {
    let device = u32::from_ne_bytes(read(1, b"dOut")?);
    if device == 0 {
        return None;
    }
    let hz = f64::from_ne_bytes(read(device, b"nsrt")?);
    let frames = u32::from_ne_bytes(read(device, b"fsiz")?);
    if !hz.is_finite() || hz <= 0.0 || frames == 0 {
        return None;
    }
    Some(format!(
        "{hz:.0} Hz   ·   {frames} frames   ·   {:.1} ms per buffer",
        frames as f64 * 1000.0 / hz
    ))
}
pub fn summary() -> String {
    let gpu = MTLCreateSystemDefaultDevice()
        .map(|d| d.name().to_string())
        .unwrap_or_else(|| "Unavailable".into());
    format!(
        "Metal     {gpu}      ·      {}\nCoreAudio     {}\nControllers     {}",
        crate::jobs::runtime_label(),
        audio().unwrap_or_else(|| "Default output unavailable".into()),
        controllers::status()
    )
}
#[cfg(test)]
#[test]
#[ignore = "requires a Mac with a GPU and default audio output"]
fn device_smoke() {
    use objc2_metal::{MTLCommandBuffer, MTLCommandBufferStatus, MTLCommandQueue};
    let device = MTLCreateSystemDefaultDevice().unwrap();
    let q = device.newCommandQueue().unwrap();
    for _ in 0..200 {
        let b = q.commandBuffer().unwrap();
        b.commit();
        b.waitUntilCompleted();
        assert_eq!(b.status(), MTLCommandBufferStatus::Completed);
        assert!(audio().is_some());
    }
    println!("{}", summary());
}
