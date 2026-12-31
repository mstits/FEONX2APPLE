//! Build a translator job directly from the package record. The instruction
//! slice stays borrowed except for linked VertexA/B programs and the one
//! fingerprinted ACEScc correction. No machine code crosses the JSON bridge.
use crate::{feedback, ryu_decode, ryu_header};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    borrow::Cow,
    ffi::{CString, c_char},
    fs,
    panic::catch_unwind,
    path::Path,
    ptr, slice,
};

const RECORD: usize = 0x38;
const CONTROL: [u8; 4] = 0x98761234u32.to_le_bytes();
const SPH: usize = 0x80;

fn half(data: &[u8], offset: usize) -> usize {
    usize::from(u16::from_le_bytes(
        data[offset..offset + 2].try_into().unwrap(),
    ))
}

fn word(data: &[u8], offset: usize) -> usize {
    u32::from_le_bytes(data[offset..offset + 4].try_into().unwrap()) as usize
}

fn hex(data: &[u8]) -> String {
    const DIGITS: &[u8] = b"0123456789abcdef";
    let mut out = String::with_capacity(2 * data.len());
    for &byte in data {
        out.push(DIGITS[usize::from(byte >> 4)] as char);
        out.push(DIGITS[usize::from(byte & 15)] as char);
    }
    out
}

// Restore the two half-subnormal constants in the offline copy of the
// affected Unity LUT. Other programs of the same size remain untouched.
fn unity_acescc_lut(code: &[u8]) -> Cow<'_, [u8]> {
    const SIGNATURE: &str = "4beffc02e07565c3d9ee6e3b33d6f456f4eae4d16fbe2986417b5d9986a00b00";
    if code.len() != 4304 || hex(&Sha256::digest(code)) != SIGNATURE {
        return Cow::Borrowed(code);
    }
    let mut patched = code.to_vec();
    restore_constants(&mut patched);
    Cow::Owned(patched)
}

fn restore_constants(code: &mut [u8]) {
    // Load 2^-16, then use x * 0.5 + 2^-16 and compare x against 2^-15.
    for (offset, word) in [
        (0x148, 0x010378000007f0fe_u64),
        (0x248, 0x32807f3f00070402),
        (0x260, 0x36b103b800070407),
        (0x278, 0x32807f3f00070503),
        (0x280, 0x36b103b80007050f),
        (0x2f8, 0x32807f3f00070503),
        (0x348, 0x36b103b800070507),
    ] {
        code[offset..offset + 8].copy_from_slice(&word.to_le_bytes());
    }
}

// Tessellation fields can be declared by either Ampere stage. Distinguish
// absent declarations from explicit false and from unsupported enum values.
fn tess_mode(ctl: &[u8], ampere: bool, stage: &str) -> Option<Value> {
    let mut mode = json!({});
    if !ampere && stage == "hs" {
        return Some(mode);
    }
    let start = if ampere { 0x58 } else { 0x738 };
    ctl.get(..if ampere { 0x78 } else { 0x748 })?;
    let has = |i: usize| !ampere || word(ctl, 0x68 + i * 4) != 0;
    if has(0) {
        mode["mode"] = match word(ctl, start) {
            4 => "triangles",
            7 => "quads",
            0x8e7a => "isolines",
            _ => return None,
        }
        .into();
    }
    if has(1) {
        mode["spacing"] = match word(ctl, start + 4) {
            0x202 => "equal",
            0x8e7b => "fractional_odd",
            0x8e7c => "fractional_even",
            _ => return None,
        }
        .into();
    }
    let point = word(ctl, start + 8) != 0;
    if has(2) && (ampere || point) {
        mode["point_mode"] = point.into();
    }
    if has(3) {
        mode["winding"] = match word(ctl, start + 12) {
            0x900 => "cw",
            0x901 => "ccw",
            _ => return None,
        }
        .into();
    }
    Some(mode)
}

// NVN2 layout 1 stores parallel arrays for up to four streams. Each
// attribute names either a single scalar or a slice of a vec4.
fn ampere_feedback(ctl: &[u8]) -> Result<Value> {
    if ctl.len() < 0xcc {
        return Ok(Value::Null);
    }
    let (start, end) = (word(ctl, 0xc4), word(ctl, 0xc8));
    if start == 0 || end == 0 || start == end {
        return Ok(Value::Null);
    }
    ensure!(
        start >= 0xcc && start + 4 <= end && end <= ctl.len(),
        "transform feedback table extends outside its control section"
    );
    let buffers = usize::from(ctl[0x54]);
    let raw = ctl[0xa7] != 0;
    let base = start + 4;
    let mut table = base + buffers * 4;
    ensure!(
        word(ctl, start) == 1 && (1..=4).contains(&buffers) && table <= end,
        "unsupported transform feedback layout ({buffers} buffers)"
    );
    let mut streams = [const { Value::Array(Vec::new()) }; 4];
    for (index, entry) in streams.iter_mut().take(buffers).enumerate() {
        let stride = half(ctl, base + 2 * index);
        let stream = ctl[base + 2 * buffers + index];
        let count = usize::from(ctl[base + 3 * buffers + index]);
        ensure!(
            stream == 0 && (1..=128).contains(&count) && table + 3 * count <= end,
            "unsupported transform feedback layout (buffer {index}, stream {stream}, stride {stride}, {count} outputs)"
        );
        let attributes = &ctl[table..table + count];
        let starts = &ctl[table + count..table + 2 * count];
        let widths = &ctl[table + 2 * count..table + 3 * count];
        let check_stride = |words: usize| -> Result<()> {
            ensure!(
                stride == 4 * words,
                "unsupported transform feedback layout (buffer {index}, stream {stream}, stride {stride}, {words} scalar outputs)"
            );
            Ok(())
        };
        if raw {
            check_stride(count)?;
        }
        let mut outputs = Vec::with_capacity(count);
        for ((&attribute, &start), &width) in attributes.iter().zip(starts).zip(widths) {
            let output = match (raw, attribute, start, width) {
                (true, 0x20..0xa0, 0, 1) => [(attribute - 0x20) / 4, attribute % 4, 1],
                (false, 0x20..0x40, 0..=3, 1..=4) if start + width <= 4 => {
                    [attribute - 0x20, start, width]
                }
                _ => bail!("unsupported transform feedback varying table"),
            };
            outputs.push(output);
        }
        if !raw {
            check_stride(widths.iter().map(|&width| usize::from(width)).sum())?;
        }
        *entry = json!({"stride":stride,"outputs":outputs});
        table += count * 3;
    }
    Ok(streams.into())
}

fn components(header: &[u8], vertex: bool) -> Result<Vec<Value>> {
    ensure!(header.len() >= 0x46, "Truncated mesh output map");
    let mut out = Vec::new();
    if vertex {
        if header[0x35] & 8 != 0 {
            out.push(json!(["psiz", 0]));
        }
        for c in 0..4 {
            if header[0x35] & (0x10 << c) != 0 {
                out.push(json!([null, c]));
            }
        }
    }
    for slot in 0..128 {
        if header[0x36 + slot / 8] & (1 << (slot % 8)) != 0 {
            out.push(json!([slot / 4, slot % 4]));
        }
    }
    Ok(out)
}

fn mesh_job(
    job: &mut Value,
    ctl: &[u8],
    area: &[u8],
    code: &[u8],
    payload_limit: usize,
) -> Result<()> {
    const INPUT: usize = 16;
    const BLOCK: usize = 32;
    ensure!(ctl.len() >= 0x5e, "Truncated task or mesh control");
    let threads = half(ctl, 0x58);
    let payload = half(ctl, 0x5a);
    let mut mesh = json!({"threads":threads, "payload":payload});
    let (outputs, indices, size) = match ctl[0x56] {
        6 => {
            mesh["kind"] = "ts".into();
            (INPUT, INPUT + payload, INPUT + payload.next_multiple_of(4))
        }
        7 => {
            ensure!(ctl.len() >= 0x69, "Truncated mesh control");
            let task = ctl[0x5e] != 0;
            let verts = match ctl[0x5f] {
                0 => 3,
                v => usize::from(v),
            };
            let (max_v, max_p, shared) = (half(ctl, 0x60), half(ctl, 0x62), half(ctl, 0x5c));
            let vertex = components(area, true)?;
            let mut primitive = Vec::new();
            let mut builtins: Vec<usize> = Vec::new();
            let at = word(ctl, 0x64);
            if ctl[0x68] & 0x80 != 0 && at != 0 {
                let other = area.get(at..).context("Missing primitive header")?;
                primitive = components(other, false)?;
                let system = half(other, 0x34);
                builtins.extend((0..12).filter(|bit| system & (1 << bit) != 0));
            }
            // A spilled task payload has a separate input array. Attribute
            // blocks and scratch precede the primitive count and indices.
            let out = if task && payload > payload_limit {
                job["stage_input_words"] = (payload.next_multiple_of(16) / 4).into();
                INPUT
            } else {
                INPUT + payload.next_multiple_of(16)
            };
            let v_blocks = max_v.max(1).div_ceil(BLOCK);
            let p_blocks = max_p.max(1).div_ceil(BLOCK);
            let rows = v_blocks * vertex.len() + p_blocks * (primitive.len() + builtins.len());
            let prim = out + rows.max(1) * BLOCK * 4 + shared.next_multiple_of(4);
            mesh = json!({"kind":"ms","threads":threads,"payload":payload,"shared":shared,
                "task":task,"verts":verts,"max_v":max_v,"max_p":max_p,"vertex":vertex,
                "primitive":primitive,"primitive_system":builtins.len(),"primitive_builtins":builtins});
            (out, prim, prim + 4 + verts * p_blocks * BLOCK)
        }
        _ => bail!("Invalid task or mesh stage"),
    };
    let own_shared = code
        .get(SPH..)
        .unwrap_or_default()
        .as_chunks::<16>()
        .0
        .iter()
        .any(|ins| {
            matches!(
                half(ins, 0) & 0xfff,
                0x984 | 0x388 | 0x988 | 0x38c | 0x98c | 0xf8c
            )
        });
    if size > 0x8000 || own_shared {
        mesh["refused"] = "shared memory of its own, or stage memory past Metal's limit".into();
    }
    // SAFETY: the instruction area remains borrowed throughout the call.
    let local = unsafe { ryu_header::feo_shader_local(code.as_ptr(), code.len()) };
    if local != 0 {
        job["lmem"] = local.into();
    }
    job["mesh_stage"] = mesh;
    job["stage_memory"] = json!([0, INPUT, outputs, indices]);
    job["local"] = json!([threads, 1, 1]);
    job["shared"] = size.into();
    job["stage"] = "cs".into();
    Ok(())
}

fn compute_job(job: &mut Value, ctl: &[u8]) -> Result<()> {
    ensure!(ctl.len() >= 0xbc, "Truncated NVN2 compute control");
    // c[0] contains resource counts and eight push blocks measured in words.
    let mut table: Vec<usize> = ctl[0xb1..0xb4].iter().copied().map(usize::from).collect();
    table.extend([
        half(ctl, 0xba),
        4 * usize::from(ctl[0xa9]),
        usize::from(ctl[0xb4]),
        usize::from(ctl[0xb5]),
    ]);
    table.extend(ctl[0xaa..0xb1].iter().map(|&n| 4 * usize::from(n)));
    table.extend([usize::from(ctl[0xb6]), usize::from(ctl[0xb7])]);
    job["nvn2_cs"] = table.into();
    let local = word(ctl, 0x68);
    if local != 0 {
        job["lmem"] = local.into();
    }
    Ok(())
}

fn maxwell<'a>(
    key: &str,
    stage: &str,
    record: &'a [u8],
    area: &'a [u8],
    ctl: &[u8],
) -> Result<(Cow<'a, [u8]>, &'a [u8])> {
    ensure!(ctl.len() >= 0x708, "{key}: truncated Maxwell control");
    let start = word(ctl, 0x700);
    let limit = word(ctl, 0x704);
    let constants = record
        .get(start..limit.min(record.len()))
        .unwrap_or_default();
    if stage == "cs" {
        if !area.starts_with(&0x12345679u32.to_le_bytes()) {
            return Ok((Cow::Borrowed(area), constants));
        }
        ensure!(
            area.get(0x30..area.len().min(0x100))
                .unwrap_or_default()
                .iter()
                .all(|&x| x == 0),
            "[RED] {key}: compute code area +0x30..+0x100 is not all zero, so the instructions do not start at +0x100"
        );
        return Ok((
            Cow::Borrowed(area.get(0x100..).unwrap_or_default()),
            constants,
        ));
    }
    if stage == "vs"
        && area.starts_with(&0x12345678u32.to_le_bytes())
        && area.len() >= 0x80
        && area[0x31] & 0x3c == 0
        && ctl.len() >= 0x760
    {
        use ryu_decode::Failure;
        let mut scratch = area.to_vec();
        match ryu_decode::merge(&mut scratch, ctl) {
            Ok(Some([len, a, b])) => {
                scratch.truncate(len);
                scratch.drain(..0x30);
                return Ok((Cow::Owned(scratch), &area[a..b]));
            }
            Ok(None) => {}
            Err(Failure::Layout) => {
                let [a, al, b, bl] = [0x748, 0x74c, 0x754, 0x758].map(|offset| word(ctl, offset));
                bail!(
                    "[RED] {key}: vertex shader of shader type 0 without a VertexB part in the expected place (control +0x748 {a:#x} {al:#x} {b:#x} {bl:#x}, +0x700 {start:#x})"
                );
            }
            Err(Failure::Constants) => bail!(
                "[RED] {key}: two-part vertex shader whose part B carries constants of its own: a merged program has one c1"
            ),
            Err(Failure::Distance) => {
                bail!("[RED] {key}: VertexB exceeds the Maxwell branch range")
            }
            Err(Failure::Internal) => bail!("[RED] {key}: Maxwell vertex linking failed"),
        }
    }
    let code = area.get(0x30..).unwrap_or_default();
    let code = if stage == "ps" {
        unity_acescc_lut(code)
    } else {
        Cow::Borrowed(code)
    };
    Ok((code, constants))
}

fn plan(rec: &[u8], request: &[u8]) -> Result<(Value, String, Option<String>)> {
    let (key, name, directory, debug, reduced, facts, payload_limit): (
        String,
        String,
        String,
        String,
        String,
        Option<Value>,
        usize,
    ) = serde_json::from_slice(request)?;
    ensure!(!key.contains('/'), "Invalid shader key");
    let path = Path::new(&directory).join(format!("{key}.bin"));
    let stage = name.get(..2).context("Missing shader stage")?;
    let record = rec.get(RECORD..).context("Truncated shader record")?;
    let split = record
        .windows(CONTROL.len())
        .position(|s| s == CONTROL)
        .with_context(|| format!("{key}: missing shader control"))?;
    let (area, ctl) = record.split_at(split);
    let ampere = ctl.len() >= 0x48 && word(ctl, 4) == 0xc9;
    ensure!(
        !ampere || ctl.get(0x56) != Some(&8),
        "{key}: stage8 RT record reached the ordinary shader path; correct its shader_map stage"
    );
    let mut job = json!({"key":key,"stage":stage,"code":path,"tex":{},"img":{},"attr":{},"fout":{},
        "debug":debug!="0","reduced":reduced=="1"});
    let (code, constants) = if ampere {
        let constants = area
            .get(word(ctl, 0x40)..word(ctl, 0x44))
            .unwrap_or_default();
        let mut code = &area[..word(ctl, 0x38).min(area.len())];
        job["arch"] = "sm86".into();
        match stage {
            "cs" => compute_job(&mut job, ctl)?,
            "ts" | "ms" => {
                mesh_job(&mut job, ctl, area, code, payload_limit)?;
                code = code.get(SPH..).unwrap_or_default();
            }
            _ => {}
        }
        (Cow::Borrowed(code), constants)
    } else {
        maxwell(&key, stage, record, area, ctl)?
    };
    let mut warning = None;
    match stage {
        "vs" | "gs" => {
            let layout = if ampere {
                ampere_feedback(ctl)
                    .unwrap_or_else(|e| Value::String(format!("{e}: no capture entry point")))
            } else {
                feedback::layout(&ctl[..ctl.len().min(0x75b)])?
            };
            match layout {
                Value::Null => {}
                Value::String(reason) => warning = Some(format!("[RED] {key}: {reason}")),
                other => job["tf"] = other,
            }
        }
        "ps" => {
            // SAFETY: both immutable slices remain valid until the decoder returns.
            let flags = unsafe {
                ryu_header::feo_shader_pixel(code.as_ptr(), code.len(), ctl.as_ptr(), ctl.len())
            };
            if flags & 1 != 0 {
                job["early_fragment_tests"] = true.into();
            } else if flags & 2 != 0 {
                job["early_killer"] = true.into();
            }
        }
        "ds" | "hs" => {
            if let Some(mode) = tess_mode(ctl, ampere, stage) {
                job["tess_mode"] = mode;
            }
        }
        _ => {}
    }
    let constants = hex(constants);
    job["c1"] = constants.clone().into();
    if job.get("mesh_stage").is_none() {
        match facts {
            Some(Value::Object(row)) => job.as_object_mut().unwrap().extend(row),
            None => job["no_facts"] = true.into(),
            _ => bail!("{key}: invalid shader facts"),
        }
    }
    // Always write to the work directory, even if a fact overrides "code".
    fs::write(&path, code.as_ref()).with_context(|| format!("Writing {}", path.display()))?;
    Ok((job, constants, warning))
}

/// Build one job in its worker's scratch directory. A JSON string reports
/// a failure, an array carries the job, original constants and any warning.
///
/// # Safety
/// Keep both inputs readable and immutable for their declared lengths.
/// Release each non-null result exactly once with feo_shader_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_shader_job(
    record: *const u8,
    len: usize,
    args: *const u8,
    size: usize,
) -> *mut c_char {
    if record.is_null() || args.is_null() || len.max(size) > isize::MAX as usize {
        return ptr::null_mut();
    }
    catch_unwind(|| {
        // SAFETY: ctypes pins both immutable byte strings for the entire call.
        let result = unsafe {
            plan(
                slice::from_raw_parts(record, len),
                slice::from_raw_parts(args, size),
            )
        };
        let response = match result {
            Ok(value) => serde_json::to_vec(&value),
            Err(error) => serde_json::to_vec(&format!("{error:#}")),
        };
        CString::new(response.ok()?).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reject_invalid_and_truncated_jobs() {
        // SAFETY: invalid input pointers are rejected before any read.
        unsafe {
            assert!(feo_shader_job(ptr::null(), 0, ptr::null(), 0).is_null());
            assert!(feo_shader_job(b"".as_ptr(), usize::MAX, b"".as_ptr(), 0).is_null());
        }
        let req = br#"["key","cs","/","1","1",null,16384]"#;
        let mut record = vec![0; RECORD];
        record.extend(CONTROL);
        record.push(0xc9);
        while record.len() < RECORD + 0xbc {
            assert!(plan(&record, req).is_err());
            record.push(0);
        }
        assert!(plan(&record, br#"["../key","cs","/","1","1",null,16384]"#).is_err());
    }

    #[test]
    fn correction_is_fingerprint_gated() {
        let original = [0; 4304];
        assert!(matches!(unity_acescc_lut(&original), Cow::Borrowed(_)));
        let mut patched = original;
        restore_constants(&mut patched);
        assert_eq!(
            hex(&Sha256::digest(patched)),
            "e2e6837e705bad72213d9c7532ac3abc2422a8936fdff3f58e0e7e18322e3f01"
        );
    }
}
