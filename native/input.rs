//! Apple controller sample processing. All state belongs to the caller and
//! survives across reports. These routines have no global mutable state.
use core::{array::from_fn, f32::consts::TAU};
type V = [f32; 3];
type Matrix = [V; 3];

#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct MotionMap {
    pub(crate) src: [i32; 3],
    pub(crate) sign: V,
    pub(crate) acc_sign: f32,
    pub(crate) det: f32,
}
#[repr(C)]
#[derive(Clone, Copy)]
pub(crate) struct Motion {
    pub(crate) r: Matrix,
    pub(crate) angle: V,
    pub(crate) acc: V,
    pub(crate) gyro: V,
    pub(crate) primed: i32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
pub(crate) struct Rest {
    pub(crate) have: i32,
    pub(crate) pending: i32,
    t0: f64,
    sum: [f64; 3],
    pub(crate) t_set: f64,
    pub(crate) n: u32,
    pub(crate) bias: V,
    cand: V,
    pub(crate) from: V,
    gmin: V,
    gmax: V,
    amin: V,
    amax: V,
}
#[repr(C)]
#[derive(Default)]
pub(crate) struct Lag {
    us: [u32; 32],
    n: u32,
    next: u32,
    pub(crate) delay: u64,
}

const _: () = {
    assert!(size_of::<MotionMap>() == 32);
    assert!(size_of::<Motion>() == 76);
    assert!(size_of::<Rest>() == 136);
    assert!(size_of::<Lag>() == 144);
};
#[inline]
pub(crate) fn dot(a: V, b: V) -> f32 {
    a[2].mul_add(b[2], a[1].mul_add(b[1], a[0] * b[0]))
}
pub(crate) fn norm(a: V) -> f32 {
    dot(a, a).sqrt()
}
fn cross(a: V, b: V) -> V {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}
pub(crate) fn transpose(m: Matrix) -> Matrix {
    from_fn(|i| from_fn(|j| m[j][i]))
}
fn subtract(a: V, b: V) -> V {
    let d = dot(a, b);
    from_fn(|i| (-d).mul_add(b[i], a[i]))
}
fn unit(a: V) -> V {
    let n = norm(a);
    if n < 1e-6 { a } else { a.map(|x| x / n) }
}
// Integrate the angular velocity using Rodrigues' formula, then correct
// accumulated floating point drift in the basis before the next sample.
fn advance(r: Matrix, w: V, dt: f32) -> Matrix {
    let theta = norm(w) * dt;
    if !theta.is_finite() || theta <= 1e-9 {
        return r;
    }
    let axis = w.map(|v| v * dt / theta);
    let (sin, cos) = theta.sin_cos();
    let m = r.map(|row| {
        let projection = dot(row, axis) * (1. - cos);
        let tangent = cross(row, axis);
        from_fn(|i| row[i].mul_add(cos, axis[i].mul_add(projection, tangent[i] * sin)))
    });
    orthonormalize(m)
}
pub(crate) fn orthonormalize(m: Matrix) -> Matrix {
    let [a, b, c] = transpose(m);
    let x = unit(a);
    let y = unit(subtract(b, x));
    let z = unit(subtract(subtract(c, x), y));
    transpose([x, y, z])
}
impl Motion {
    pub(crate) fn update(&mut self, map: MotionMap, acc: V, rot: V, dt: f32, k: f32) {
        if acc.iter().chain(&rot).any(|v| !v.is_finite())
            || map.src.iter().any(|&i| !(0..3).contains(&i))
        {
            return;
        }
        let convert = |input: V, gain: f32| -> V {
            from_fn(|i| map.sign[i] * input[map.src[i] as usize] * gain)
        };
        let a = convert(acc, map.acc_sign);
        let mut w = convert(rot, map.det);
        let n = norm(a);
        let valid = dt > 0. && dt <= 0.25;
        if self.primed == 0 {
            if n > 0.5 && n < 1.5 {
                let z = a.map(|v| -v / n);
                let heading = if z[1].abs() > 0.99 {
                    [1., 0., 0.]
                } else {
                    [0., 1., 0.]
                };
                let y = unit(subtract(heading, z));
                self.r = [cross(y, z), y, z];
            }
            self.primed = 1;
        } else if valid {
            if k > 0. && k.is_finite() && n > 0.8 && n < 1.2 {
                let correction = cross(a.map(|v| v / n), self.r[2].map(|v| -v));
                w = from_fn(|i| k.mul_add(correction[i], w[i]));
            }
            self.r = advance(self.r, w, dt);
        }
        self.gyro = convert(rot, map.det / TAU);
        self.acc = a;
        if valid {
            for (angle, rate) in self.angle.iter_mut().zip(self.gyro) {
                let next = rate.mul_add(dt, *angle);
                if next.is_finite() {
                    *angle = next
                }
            }
        }
    }
}

impl Rest {
    pub(crate) fn break_window(&mut self) {
        self.n = 0;
        self.pending = 0;
    }
    pub(crate) fn offset(&self, t: f64) -> V {
        if self.have == 0 {
            return [0.; 3];
        }
        let blend = ((t - self.t_set) / 0.75).clamp(0., 1.);
        from_fn(|i| (self.from[i] as f64 + (self.bias[i] - self.from[i]) as f64 * blend) as f32)
    }
    pub(crate) fn update(&mut self, a: V, g: V, t: f64) {
        if !t.is_finite() || a.iter().chain(&g).any(|v| !v.is_finite()) {
            self.break_window();
            return;
        }
        if self.n == 0 {
            self.t0 = t;
            self.sum = [0.; 3];
            self.gmin = g;
            self.gmax = g;
            self.amin = a;
            self.amax = a;
        }
        for i in 0..3 {
            self.sum[i] += g[i] as f64;
            self.gmin[i] = self.gmin[i].min(g[i]);
            self.gmax[i] = self.gmax[i].max(g[i]);
            self.amin[i] = self.amin[i].min(a[i]);
            self.amax[i] = self.amax[i].max(a[i]);
            if self.gmax[i] - self.gmin[i] > 0.03 || self.amax[i] - self.amin[i] > 0.02 {
                self.break_window();
                return;
            }
        }
        self.n = self.n.saturating_add(1);
        if t - self.t0 < 1. || self.n < 10 {
            return;
        }
        let mean = self.sum.map(|v| (v / self.n as f64) as f32);
        self.n = 0;
        let agrees = |base: V| mean.iter().zip(base).all(|(a, b)| (a - b).abs() <= 0.0218);
        if self.have != 0 {
            if !agrees(self.bias) {
                return;
            }
            self.from = self.offset(t);
            self.bias = from_fn(|i| (self.bias[i] + mean[i]) * 0.5);
        } else {
            if mean.iter().any(|v| v.abs() > 0.0349) {
                self.pending = 0;
                return;
            }
            if self.pending == 0 || !agrees(self.cand) {
                self.cand = mean;
                self.pending = 1;
                return;
            }
            self.from = [0.; 3];
            self.bias = mean;
            self.pending = 0;
        }
        self.have = 1;
        self.t_set = t;
    }
}
impl Lag {
    pub(crate) fn add(&mut self, ns: u64) {
        let index = (self.next & 31) as usize;
        self.us[index] = (ns.min(1_000_000_000) / 1000) as u32;
        self.next = (self.next + 1) & 31;
        self.n = (self.n + 1).min(32);
        // Only the upper four values can influence P90 of a 32-entry window.
        // Fixed-size compare/exchange avoids sorting or allocating a scratch buffer.
        let mut top = [0u32; 4];
        for &us in &self.us[..self.n as usize] {
            let mut v = us;
            for t in &mut top {
                let prev = *t;
                *t = prev.max(v);
                v = prev.min(v)
            }
        }
        let rank = (self.n - 1 - self.n * 9 / 10) as usize;
        self.delay = u64::from(top[rank].min(40000)) * 1000;
    }
}

// SAFETY: the C header checks all four layouts. Input vectors may alias the
// old state, so read the complete inputs before borrowing state mutably.
#[unsafe(no_mangle)]
unsafe extern "C" fn motion_update(
    s: *mut Motion,
    m: *const MotionMap,
    acc: *const V,
    rot: *const V,
    dt: f32,
    k: f32,
) {
    let (m, a, r) = unsafe { (m.read(), acc.read_unaligned(), rot.read_unaligned()) };
    unsafe { &mut *s }.update(m, a, r, dt, k);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn motion_rest_update(s: *mut Rest, acc: *const V, rot: *const V, t: f64) {
    let (a, r) = unsafe { (acc.read_unaligned(), rot.read_unaligned()) };
    unsafe { &mut *s }.update(a, r, t);
}
#[unsafe(no_mangle)]
unsafe extern "C" fn motion_lag_add(l: *mut Lag, ns: u64) {
    unsafe { &mut *l }.add(ns)
}
#[unsafe(no_mangle)]
unsafe extern "C" fn stick_deadzone_apply_f(x: f32, y: f32, dz: f32, ox: *mut f32, oy: *mut f32) {
    let r = if dz > 0. && dz < 1. { x.hypot(y) } else { 0. };
    let k = if dz <= 0. {
        1.
    } else if r > dz {
        (r - dz) / ((1. - dz) * r)
    } else {
        0.
    };
    let project = |v: f32| {
        if v.is_finite() {
            (v * k).clamp(-1., 1.)
        } else {
            0.
        }
    };
    unsafe {
        ox.write(project(x));
        oy.write(project(y))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn jitter_and_recovery() {
        let mut lag = Lag::default();
        let mut seed = 77u32;
        for _ in 0..200 {
            for _ in 0..32 {
                seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                lag.add((seed % 45_000_000) as u64);
                let mut sorted = lag.us[..lag.n as usize].to_vec();
                sorted.sort_unstable();
                assert_eq!(
                    lag.delay,
                    sorted[sorted.len() * 9 / 10].min(40000) as u64 * 1000
                );
            }
        }
    }
    #[test]
    fn turns_remain_orthogonal() {
        for turn in 1..=200 {
            let mut r = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
            for _ in 0..200 {
                r = advance(r, [0.1, 0.2, turn as f32 * 0.05], 0.005)
            }
            for row in r {
                assert!((norm(row) - 1.).abs() < 1e-5)
            }
            assert!(dot(r[0], r[1]).abs() < 1e-5 && dot(cross(r[0], r[1]), r[2]) > 0.9999);
        }
    }
}
