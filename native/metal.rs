//! Compute-dispatch planning for the Metal 3 and Metal 4 texture paths.
//! Resolve geometry once and reject out-of-range requests before encoding.
use super::{Level, TexDesc};

#[repr(C)]
struct Params {
    src_off: usize,
    dst_off: usize,
    base: usize,
    pitch: usize,
    layer_stride: usize,
    dst_img_stride: usize,
    row_bytes: u32,
    rows: u32,
    slices: u32,
    th: u32,
    td: u32,
    gobs_x: u32,
    gob2: u32,
    layers: u32,
}
const _: () = assert!(size_of::<Params>() == 80);
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct Request {
    src_off: usize,
    src_available: usize,
    dst_off: usize,
    dst_available: usize,
    pitch: usize,
    image: usize,
    level: u32,
    first: u32,
    count: u32,
    sparse: i32,
}
const _: () = assert!(size_of::<Request>() == 64);

fn plan(d: &TexDesc, r: Request) -> Option<Params> {
    // SAFETY: the descriptor is borrowed only for the duration of this call.
    let l = unsafe { Level::get(d, r.level, r.first)? };
    let [width, height, depth] = l.size;
    let last = r.count.checked_sub(1)? as usize;
    if r.count > l.layers - r.first || (last != 0 && depth != 1) || r.pitch < width {
        return None;
    }
    let span = (height.checked_mul(depth)? - 1)
        .checked_mul(r.pitch)?
        .checked_add(width)?;
    if last != 0 && r.image < span {
        return None;
    }
    let end = r
        .dst_off
        .checked_add(last.checked_mul(r.image)?)?
        .checked_add(span)?;
    if end > r.dst_available {
        return None;
    }
    let bytes = l
        .base
        .checked_add(last.checked_mul(l.layer_stride)?)?
        .checked_add(l.occupied)?;
    let end = r.src_off.checked_add(bytes)?;
    let required = if r.sparse != 0 {
        if (r.src_off | l.base) & 15 != 0 || (last != 0 && l.layer_stride & 15 != 0) {
            return None;
        }
        // The kernel indexes a table of GPU addresses, relative to the first
        // virtual page. The first byte need not be page aligned.
        (end.div_ceil(4096) - r.src_off / 4096).checked_mul(8)?
    } else {
        end
    };
    if required > r.src_available {
        return None;
    }
    Some(Params {
        src_off: r.src_off,
        dst_off: r.dst_off,
        base: l.base,
        pitch: r.pitch,
        layer_stride: if last == 0 { 0 } else { l.layer_stride },
        dst_img_stride: r.image,
        row_bytes: width as u32,
        rows: height as u32,
        slices: depth as u32,
        th: l.grid.th,
        td: l.grid.td,
        gobs_x: (l.grid.line / l.grid.block) as u32,
        gob2: u32::from(l.grid.order2),
        layers: r.count,
    })
}

#[unsafe(no_mangle)]
unsafe extern "C" fn feo_metal_plan(
    d: *const TexDesc,
    request: *const Request,
    params: *mut Params,
) -> i32 {
    // SAFETY: the host passes C records with the sizes checked by both builds.
    let (Some(d), Some(r)) = (unsafe { d.as_ref() }, unsafe { request.as_ref() }) else {
        return -1;
    };
    if params.is_null() {
        return -1;
    }
    match plan(d, *r) {
        Some(p) => {
            unsafe { params.write(p) };
            0
        }
        None => -1,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dispatch_bounds() {
        for i in 0..200 {
            let d = TexDesc {
                target: 4,
                format: 1,
                width: 31 + i,
                height: 29,
                depth: 4,
                levels: 1,
                ..Default::default()
            };
            let pitch = d.width as usize + 3;
            let image = pitch * 29;
            let r = Request {
                pitch,
                image,
                first: 1,
                count: 3,
                src_available: 1 << 26,
                dst_available: image * 3 - 3,
                ..Default::default()
            };
            assert!(plan(&d, r).is_some());
            for bad in [
                Request { count: 4, ..r },
                Request { count: 0, ..r },
                Request { dst_off: 1, ..r },
                Request {
                    src_available: 1,
                    ..r
                },
                Request {
                    pitch: usize::MAX,
                    ..r
                },
                Request {
                    src_off: usize::MAX,
                    ..r
                },
                Request {
                    sparse: 1,
                    src_off: 1,
                    ..r
                },
                Request {
                    sparse: 1,
                    src_available: 0,
                    ..r
                },
            ] {
                assert!(plan(&d, bad).is_none())
            }
        }
    }
}

#[cfg(feo_host_msl)]
#[path = "gpu.rs"]
mod gpu;
