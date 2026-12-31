//! Transform feedback for Metal. NVN declares up to 128 contiguous groups
//! per stream. NVN2 can supply scalar components in a different order, so
//! the capture writer tracks component offsets independently of the stride.
use anyhow::{Context, Result, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{fmt::Write, sync::LazyLock};

const STREAMS: usize = 4;
const MAX_OUTPUTS: usize = 128;
const FIRST_BUFFER: usize = 8;

// Invalid count bytes can be as large as 255. Keep the entire last slice
// for the upstream diagnostic, but never read past the supplied control.
pub(crate) fn layout(control: &[u8]) -> Result<Value> {
    ensure!(
        (0x6e4..=0x75b).contains(&control.len()),
        "Invalid feedback control length"
    );
    let region = |offset: usize, n: usize| &control[offset..(offset + n).min(control.len())];
    let mut active = false;
    let mut streams = Vec::with_capacity(STREAMS);
    for b in 0..STREAMS {
        let pos = 0x6dc + 2 * b;
        let stride = usize::from(u16::from_le_bytes([control[pos], control[pos + 1]]));
        if stride == 0 {
            streams.push(json!([]));
            continue;
        }
        active = true;
        let n = usize::from(
            *control
                .get(0x6e8 + b)
                .context("Missing feedback stream count")?,
        );
        let locs = region(0xdc + MAX_OUTPUTS * b, n);
        let sizes = region(0x4dc + MAX_OUTPUTS * b, n);
        if !(1..=MAX_OUTPUTS).contains(&n)
            || locs.iter().any(|v| !(0x20..0x40).contains(v))
            || sizes.iter().any(|v| !(1..=4).contains(v))
            || stride != 4 * sizes.iter().map(|&v| usize::from(v)).sum::<usize>()
        {
            return Ok(Value::String(format!(
                "transform feedback buffer {b} has a layout of unknown form (stride {stride}, outputs {locs:?}, components {sizes:?}): no capture entry point; see tf_layout"
            )));
        }
        let outputs: Vec<_> = locs
            .iter()
            .zip(sizes)
            .map(|(&v, &n)| [v - 0x20, 0, n])
            .collect();
        streams.push(json!({"stride":stride,"outputs":outputs}));
    }
    Ok(if active {
        Value::Array(streams)
    } else {
        Value::Null
    })
}

static MAIN: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)\bvertex\s+main0_out\s+main0\s*\((.*?)\)\s*\{").unwrap());
static VID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"uint\s+(\w+)\s*\[\[vertex_id\]\]").unwrap());
static IID: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"uint\s+(\w+)\s*\[\[instance_id\]\]").unwrap());
static STRUCT: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?s)struct main0_out\s*\{(.*?)\};").unwrap());
static LOCATION: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"float4 (\w+) \[\[user\(locn(\d+)\)\]\]").unwrap());

fn capture(src: &str, tf: &[Value], geometry: bool) -> Result<String> {
    let entry = MAIN.captures(src).context("[RED] vertex shader without a main0 main function, cannot add the transform feedback entry point")?;
    let params = &entry[1];
    let body = &src[entry.get(0).unwrap().end()..];
    let mut names = [None; 32];
    if let Some(fields) = STRUCT.captures(src) {
        for loc in LOCATION.captures_iter(fields.get(1).unwrap().as_str()) {
            if let Ok(index) = loc[2].parse::<usize>()
                && let Some(name) = names.get_mut(index)
            {
                *name = Some(loc.get(1).unwrap().as_str());
            }
        }
    }
    let mut code = String::from(
        "\nstruct dm_tf_capture { uint4 offset; uint4 args; device const uint* order; uint first, count, base_instance, pad; ulong reserved; };\n\nvertex void main0_tf(",
    );
    code.push_str(params);
    let mut argument = |re: &Regex, name: &'static str, attr: &str| {
        if let Some(c) = re.captures(params) {
            c.get(1).unwrap().as_str()
        } else {
            code.push_str(&format!(", uint {name} [[{attr}]]"));
            name
        }
    };
    let vid = argument(&VID, "dm_vid", "vertex_id");
    let iid = argument(&IID, "dm_iid", "instance_id");
    let mut stores = String::from("{ if (dm_linear < dm_tf.args.x) { ");
    ensure!(tf.len() == STREAMS, "Expected four feedback streams");
    for (b, stream) in tf.iter().enumerate() {
        if stream.as_array().is_some_and(Vec::is_empty) {
            continue;
        }
        let stride = stream["stride"]
            .as_u64()
            .context("Missing feedback stride")?;
        let outputs = stream["outputs"]
            .as_array()
            .context("Missing feedback outputs")?;
        ensure!(
            (1..=MAX_OUTPUTS).contains(&outputs.len()),
            "Invalid output count"
        );
        write!(
            code,
            ", device uint* dm_tf{b} [[buffer({})]]",
            FIRST_BUFFER + b
        )?;
        let mut offset = 0;
        for row in outputs {
            let [location, start, n] = serde_json::from_value::<[usize; 3]>(row.clone())?;
            ensure!(
                location < names.len() && start < 4 && (1..=4 - start).contains(&n),
                "Invalid feedback component"
            );
            for &component in &['x', 'y', 'z', 'w'][start..start + n] {
                write!(
                    stores,
                    "dm_tf{b}[dm_tf.offset[{b}] / 4 + dm_linear * {} + {offset}] = ",
                    stride / 4
                )?;
                if let Some(field) = names[location] {
                    write!(stores, "as_type<uint>(out.{field}.{component}); ")?;
                } else {
                    stores.push_str(if component == 'w' {
                        "0x3f800000u; "
                    } else {
                        "0u; "
                    });
                }
                offset += 1;
            }
        }
        ensure!(stride == 4 * offset, "Invalid feedback stride");
    }
    stores.push_str("} return; }");
    code.push_str(", constant dm_tf_capture& dm_tf [[buffer(14)]])\n{\n");
    writeln!(
        code,
        "uint dm_linear = ({iid} - dm_tf.base_instance) * dm_tf.count + {vid} - dm_tf.first;"
    )?;
    if geometry {
        // Preserve the linear destination when strip decomposition repeats a vertex.
        writeln!(code, "{vid} = dm_tf.order[dm_linear];")?;
    }
    let mut fragments = body.split("return out;");
    code.push_str(fragments.next().unwrap_or_default());
    for part in fragments {
        code.push_str(&stores);
        code.push_str(part);
    }
    Ok(code)
}

use std::{
    ffi::{CString, c_char},
    panic::catch_unwind,
    ptr, slice,
};

/// Return feedback layout JSON or the generated MSL entry. For the layout,
/// pass a null table pointer. Error diagnostics start with a single '!'.
///
/// # Safety
/// Input buffers must remain readable for the call, including the full
/// designated lengths. Release every non-null result with feo_shader_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_feedback(
    data: *const u8,
    len: usize,
    table: *const u8,
    table_len: usize,
    geometry: bool,
) -> *mut c_char {
    if data.is_null()
        || len > isize::MAX as usize
        || table_len > isize::MAX as usize
        || (table.is_null() && table_len != 0)
    {
        return ptr::null_mut();
    }
    catch_unwind(|| {
        // SAFETY: buffers are borrowed for the duration of this call only.
        let input = unsafe { slice::from_raw_parts(data, len) };
        let result = (|| -> Result<String> {
            if table.is_null() {
                return Ok(serde_json::to_string(&layout(input)?)?);
            }
            // SAFETY: non-null, caller supplies table_len valid bytes.
            let rows = unsafe { slice::from_raw_parts(table, table_len) };
            capture(
                std::str::from_utf8(input)?,
                &serde_json::from_slice::<Vec<Value>>(rows)?,
                geometry,
            )
        })();
        CString::new(result.unwrap_or_else(|e| format!("!{e}"))).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rejects_invalid_rows() {
        let src = "vertex main0_out main0(uint v [[vertex_id]]) { return out; }";
        for row in [
            json!([32, 0, 1]),
            json!([0, 3, 2]),
            json!([1, 0, 0]),
            json!([1, 0, u64::MAX]),
            json!([-1, 0, 1]),
        ] {
            assert!(
                capture(
                    src,
                    &[
                        json!({"stride":4,"outputs":[row]}),
                        json!([]),
                        json!([]),
                        json!([])
                    ],
                    false
                )
                .is_err()
            );
        }
    }
    #[test]
    fn bounded_controls() -> Result<()> {
        assert_eq!(layout(&[0; 0x6e4])?, Value::Null);
        assert!(layout(&[0; 0x6e3]).is_err());
        assert!(layout(&[0; 0x75c]).is_err());
        Ok(())
    }
}
