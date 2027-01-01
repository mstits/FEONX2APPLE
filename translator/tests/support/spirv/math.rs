// SPDX-License-Identifier: MIT
//! Numeric subset exercised by the differential shader fixtures.

use super::*;

pub(super) fn wide(v: Value) -> u64 {
    u64::from(v[0]) | (u64::from(v[1]) << 32)
}
fn pair(x: u64) -> Value {
    [x as u32, (x >> 32) as u32, 0, 0]
}

// Store each binary16 vector component as the low 16 bits of one lane.
// A double-word scalar instead uses lanes 0 and 1 in little-endian order.
fn half_float(x: u32) -> f32 {
    let sign = (x & 0x8000) << 16;
    let mantissa = x & 1023;
    let bits = match (x >> 10) & 31 {
        0 => ((mantissa as f32) / 16777216.).to_bits(),
        31 => 0x7f80_0000 | (mantissa << 13),
        e => ((e + 112) << 23) | (mantissa << 13),
    };
    f32::from_bits(sign | bits)
}

fn half_bits(x: f32) -> u32 {
    let bits = x.to_bits();
    let sign = (bits >> 16) & 0x8000;
    let mantissa = bits & 0x7f_ffff;
    let exponent = ((bits >> 23) & 255) as i32 - 127;
    let round = |value: u32, shift: u32| {
        let low = value & ((1 << shift) - 1);
        let half = 1 << (shift - 1);
        let top = value >> shift;
        top + u32::from(low > half || (low == half && top & 1 != 0))
    };
    sign | match exponent {
        128 if mantissa != 0 => 0x7e00 | (mantissa >> 13),
        16.. => 0x7c00,
        -14..=15 => (((exponent + 15) as u32) << 10) + round(mantissa, 13),
        -25..=-15 => round(mantissa | 0x80_0000, (-exponent - 1) as u32),
        _ => 0,
    }
}

pub(super) fn eval(m: &Module<'_>, v: &[Value], op: u32, ty: u32, args: &[u32]) -> Result<Value> {
    let n = m.count(ty);
    let width = m.width(ty);
    let get = |id: u32| v[id as usize];
    let input_type = |id: u32| m.def(id).args[0];
    let mut result = ZERO;
    let (glsl, a) = if op == 12 {
        (args[1], &args[2..])
    } else {
        (0, args)
    };
    let first = get(a[0]);
    let source = input_type(a[0]);
    match (op, glsl) {
        (12, 58) => {
            return Ok(scalar(
                half_bits(f32::from_bits(first[0])) | (half_bits(f32::from_bits(first[1])) << 16),
            ));
        }
        (79, _) => {
            let count = m.count(source);
            let second = get(a[1]);
            for (dst, &idx) in result.iter_mut().zip(&a[2..]) {
                let idx = idx as usize;
                ensure!(
                    idx < count + m.count(input_type(a[1])),
                    "invalid shuffle component"
                );
                *dst = if idx < count {
                    first[idx]
                } else {
                    second[idx - count]
                };
            }
            return Ok(result);
        }
        (80, _) => {
            ensure!(a.len() == n, "unsupported composite");
            for (dst, &id) in result.iter_mut().zip(a) {
                *dst = get(id)[0];
            }
            return Ok(result);
        }
        (81, _) => return Ok(scalar(first[a[1] as usize])),
        (83 | 113, _) => return Ok(first),
        (124, _) => {
            return Ok(match (m.width(source), width) {
                (32, 16) => [
                    first[0] & 65535,
                    first[0] >> 16,
                    first[1] & 65535,
                    first[1] >> 16,
                ],
                (16, 32) => [first[0] | first[1] << 16, first[2] | first[3] << 16, 0, 0],
                _ => first,
            });
        }
        (155, _) => {
            return Ok(scalar(u32::from(
                first[..m.count(source)].iter().all(|&x| x != 0),
            )));
        }
        (169, _) => {
            let yes = get(a[1]);
            let no = get(a[2]);
            let vector = m.count(source) > 1;
            for j in 0..n {
                result[j] = if first[if vector { j } else { 0 }] != 0 {
                    yes[j]
                } else {
                    no[j]
                };
            }
            return Ok(result);
        }
        _ => {}
    }
    let second = a.get(1).map_or(ZERO, |&id| get(id));
    let third = a.get(2).map_or(ZERO, |&id| get(id));
    if width == 64 || m.width(source) == 64 {
        return Ok(match op {
            128 => pair(wide(first).wrapping_add(wide(second))),
            171 => scalar(u32::from(wide(first) != wide(second))),
            196 => pair(wide(first).wrapping_shl(second[0])),
            _ => bail!("unsupported 64-bit opcode {op}"),
        });
    }
    let half = m.width(source) == 16;
    let fp = |x| {
        if half {
            half_float(x)
        } else {
            f32::from_bits(x)
        }
    };
    let pack = |x: f32| {
        if width == 16 {
            half_bits(x)
        } else {
            x.to_bits()
        }
    };
    let sign = if half { 0x8000 } else { 0x8000_0000 };
    for j in 0..n {
        let (x, y, z) = (first[j], second[j], third[j]);
        let (fx, fy) = (fp(x), fp(y));
        let (sx, sy) = (x as i32, y as i32);
        let lane = match op {
            12 => match glsl {
                2 => pack(fx.round_ties_even()),
                3 => pack(fx.trunc()),
                4 => x & !sign,
                8 => pack(fx.floor()),
                9 => pack(fx.ceil()),
                13 => pack(fx.sin()),
                14 => pack(fx.cos()),
                21 => pack(fx.tanh()),
                29 => pack(fx.exp2()),
                30 => pack(fx.log2()),
                31 => pack(fx.sqrt()),
                32 => pack(fx.sqrt().recip()),
                40 | 80 => pack(fx.max(fy)),
                41 => x.max(y),
                50 => pack(fx.mul_add(fy, fp(z))),
                75 => 31u32.wrapping_sub(x.leading_zeros()),
                79 => pack(fx.min(fy)),
                _ => bail!("unsupported GLSL.std.450 instruction {glsl}"),
            },
            109 => fx as u32,
            110 => fx as i32 as u32,
            111 => (sx as f32).to_bits(),
            112 => (x as f32).to_bits(),
            127 => x ^ sign,
            128 => x.wrapping_add(y),
            129 => pack(fx + fy),
            130 => x.wrapping_sub(y),
            131 => pack(fx - fy),
            132 => x.wrapping_mul(y),
            133 => pack(fx * fy),
            136 => pack(fx / fy),
            156 => u32::from(fx.is_nan()),
            166 => u32::from(x != 0 || y != 0),
            168 => u32::from(x == 0),
            170 => u32::from(x == y),
            171 => u32::from(x != y),
            172 => u32::from(x > y),
            173 => u32::from(sx > sy),
            174 => u32::from(x >= y),
            175 => u32::from(sx >= sy),
            176 => u32::from(x < y),
            177 => u32::from(sx < sy),
            178 => u32::from(x <= y),
            179 => u32::from(sx <= sy),
            194 => x.wrapping_shr(y),
            195 => sx.wrapping_shr(y) as u32,
            196 => x.wrapping_shl(y),
            197 => x | y,
            198 => x ^ y,
            199 => x & y,
            200 => !x,
            204 => x.reverse_bits(),
            205 => x.count_ones(),
            _ => bail!("unsupported SPIR-V arithmetic opcode {op}"),
        };
        result[j] = if width == 16 { lane & 65535 } else { lane };
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn half_round_trip_and_rounding_boundaries() {
        for bits in 0..=65535 {
            let x = half_float(bits);
            let expected = if x.is_nan() { bits | 0x200 } else { bits };
            assert_eq!(half_bits(x), expected);
        }
        assert_eq!(half_bits(65520.), 0x7c00);
        assert_eq!(half_bits(1. + 2f32.powi(-11)), 0x3c00);
        assert_eq!(half_bits(1. + 3. * 2f32.powi(-11)), 0x3c02);
        assert_eq!(half_bits(2f32.powi(-25)), 0);
    }
}
