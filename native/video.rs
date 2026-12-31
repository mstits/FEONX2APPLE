//! CPU-side I420 conversion for the Mac movie and video decoder hosts.
//! Use native NEON integer arithmetic to retain the pinned 16.16 color rules.
use core::{arch::aarch64::*, ptr};

#[repr(C)]
pub struct Picture {
    pub(crate) planes: [*const u8; 3],
    pub(crate) stride: [i32; 3],
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) full: i32,
    pub(crate) bt709: i32,
}
const _: () = assert!(size_of::<Picture>() == 56);

impl Picture {
    fn crop(&self, w: i32, h: i32) -> Option<(usize, usize)> {
        if w <= 0 || h <= 0 {
            return None;
        }
        let x = self.width.min(w as u32);
        let y = self.height.min(h as u32);
        if x == 0 || y == 0 {
            return Some((0, 0));
        }
        for j in 0..3 {
            let width = if j == 0 { x } else { x.div_ceil(2) };
            if self.planes[j].is_null() || self.stride[j].unsigned_abs() < width {
                return None;
            }
        }
        Some((x as usize, y as usize))
    }
    #[inline(always)]
    unsafe fn row(&self, plane: usize, y: usize) -> *const u8 {
        unsafe { self.planes[plane].offset(self.stride[plane] as isize * y as isize) }
    }
}

/// # Safety
/// The decoder supplies readable Y, U and V planes including signed strides.
/// dst and uv are disjoint, writable w*h and floor(w*h/2) byte regions, also
/// disjoint from the source. They may be allocated separately.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_video_nv12(
    src: *const Picture,
    dst: *mut u8,
    uv: *mut u8,
    w: i32,
    h: i32,
) {
    let Some(p) = (unsafe { src.as_ref() }) else {
        return;
    };
    let Some((cw, ch)) = p.crop(w, h) else { return };
    if dst.is_null() || uv.is_null() {
        return;
    }
    let (w, h) = (w as usize, h as usize);
    unsafe {
        if cw == w && p.stride[0] == w as i32 {
            ptr::copy_nonoverlapping(p.planes[0], dst, w * ch);
        } else {
            for y in 0..ch {
                let row = dst.add(y * w);
                ptr::copy_nonoverlapping(p.row(0, y), row, cw);
                if cw < w {
                    ptr::write_bytes(row.add(cw), 16, w - cw);
                }
            }
        }
        ptr::write_bytes(dst.add(ch * w), 16, (h - ch) * w);
        // Only complete UV pairs fit. For odd shapes neutralize every trailing
        // byte, including the fractional last chroma row in the host layout.
        let pairs = cw.div_ceil(2).min(w / 2);
        let rows = ch.div_ceil(2).min(h / 2);
        for y in 0..rows {
            let u = p.row(1, y);
            let v = p.row(2, y);
            let out = uv.add(y * w);
            let mut x = 0;
            // Interleave two independent vectors per iteration to overlap
            // chroma loads and stores on Apple silicon.
            while x + 32 <= pairs {
                for i in (0..32).step_by(16) {
                    let a = vld1q_u8(u.add(x + i));
                    let b = vld1q_u8(v.add(x + i));
                    vst2q_u8(out.add(2 * (x + i)), uint8x16x2_t(a, b));
                }
                x += 32;
            }
            if x + 16 <= pairs {
                vst2q_u8(
                    out.add(2 * x),
                    uint8x16x2_t(vld1q_u8(u.add(x)), vld1q_u8(v.add(x))),
                );
                x += 16;
            }
            while x < pairs {
                out.add(2 * x).write(u.add(x).read());
                out.add(2 * x + 1).write(v.add(x).read());
                x += 1;
            }
            if pairs * 2 < w {
                ptr::write_bytes(out.add(pairs * 2), 128, w - pairs * 2);
            }
        }
        ptr::write_bytes(uv.add(rows * w), 128, w * h / 2 - rows * w);
    }
}

#[derive(Clone, Copy)]
struct Matrix {
    y: i32,
    bias: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}
impl Matrix {
    fn new(p: &Picture) -> Self {
        let y = if p.full != 0 {
            65536
        } else {
            (255.0 / 219.0 * 65536.) as i32
        };
        let scale = if p.full != 0 {
            65536.
        } else {
            255.0 / 224.0 * 65536.
        };
        let [rv, gu, gv, bu] = if p.bt709 != 0 {
            [1.5748, 0.1873, 0.4681, 1.8556]
        } else {
            [1.402, 0.3441, 0.7141, 1.772]
        };
        Self {
            y,
            bias: 32768 - if p.full != 0 { 0 } else { 16 * y },
            rv: (rv * scale) as i32,
            gu: (gu * scale) as i32,
            gv: (gv * scale) as i32,
            bu: (bu * scale) as i32,
        }
    }
    // Each chroma value covers two adjacent luma samples. Compute chroma
    // terms once, then interleave even and odd results directly into RGBA.
    #[inline(always)]
    unsafe fn block(self, py: *const u8, pu: *const u8, pv: *const u8, out: *mut u8) {
        unsafe {
            let extend = |bytes| vreinterpretq_s16_u16(vmovl_u8(bytes));
            let chroma = |bytes| vsubq_s16(extend(bytes), vdupq_n_s16(128));
            let u = chroma(vld1_u8(pu));
            let v = chroma(vld1_u8(pv));
            let yy = vld2_u8(py);
            let even = extend(yy.0);
            let odd = extend(yy.1);
            let quad = |a, b, u, v| {
                let light = |l| vmlaq_n_s32(vdupq_n_s32(self.bias), l, self.y);
                let (a, b) = (light(a), light(b));
                let pack = |delta| {
                    let x = vshrn_n_s32::<16>(vaddq_s32(a, delta));
                    let y = vshrn_n_s32::<16>(vaddq_s32(b, delta));
                    vqmovun_s16(vcombine_s16(vzip1_s16(x, y), vzip2_s16(x, y)))
                };
                [
                    pack(vmulq_n_s32(v, self.rv)),
                    pack(vmlaq_n_s32(vmulq_n_s32(u, -self.gu), v, -self.gv)),
                    pack(vmulq_n_s32(u, self.bu)),
                ]
            };
            let lo = |x| vmovl_s16(vget_low_s16(x));
            let hi = |x| vmovl_high_s16(x);
            let a = quad(lo(even), lo(odd), lo(u), lo(v));
            let b = quad(hi(even), hi(odd), hi(u), hi(v));
            vst4q_u8(
                out,
                uint8x16x4_t(
                    vcombine_u8(a[0], b[0]),
                    vcombine_u8(a[1], b[1]),
                    vcombine_u8(a[2], b[2]),
                    vdupq_n_u8(255),
                ),
            );
        }
    }
}

/// # Safety
/// The input planes must be readable up to the cropped dimensions. Each
/// destination row must have 4*w writable bytes, disjoint from source data.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_video_rgba(
    src: *const Picture,
    dst: *mut u8,
    w: i32,
    h: i32,
    stride: usize,
) {
    let Some(p) = (unsafe { src.as_ref() }) else {
        return;
    };
    let Some((cw, ch)) = p.crop(w, h) else { return };
    let (w, h) = (w as usize, h as usize);
    if dst.is_null() || stride < w * 4 || stride > isize::MAX as usize / h {
        return;
    }
    let m = Matrix::new(p);
    unsafe {
        for y in 0..h {
            let out = dst.add(stride * y);
            let mut x = 0;
            if y < ch {
                let (l, u, v) = (p.row(0, y), p.row(1, y / 2), p.row(2, y / 2));
                while x + 16 <= cw {
                    m.block(l.add(x), u.add(x / 2), v.add(x / 2), out.add(x * 4));
                    x += 16;
                }
                while x < cw {
                    let light = i32::from(l.add(x).read()) * m.y + m.bias;
                    let u = i32::from(u.add(x / 2).read()) - 128;
                    let v = i32::from(v.add(x / 2).read()) - 128;
                    let component = |delta: i32| ((light + delta) >> 16).clamp(0, 255) as u8;
                    out.add(x * 4).cast::<[u8; 4]>().write([
                        component(m.rv * v),
                        component(-m.gu * u - m.gv * v),
                        component(m.bu * u),
                        255,
                    ]);
                    x += 1;
                }
            }
            for j in x..w {
                out.add(j * 4).cast::<[u8; 4]>().write([0, 0, 0, 255]);
            }
        }
    }
}
