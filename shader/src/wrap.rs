//! Preserve signed overflow in runtime Metal sources. SPIR-V integers wrap,
//! but the runtime compiler cannot use the offline compiler's -fwrapv flag.
//! Adapted from nxnative's dmsh_wrap.py (MIT).
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{collections::HashMap, fmt::Write, fs};

const INT: u32 = 21;
const VECTOR: u32 = 23;
const ZERO: u32 = 46;
const FUNCTION: u32 = 54;
const BITCAST: u32 = 124;
const NEGATE: u32 = 126;
const ADD: u32 = 128;
const SUB: u32 = 130;
const MUL: u32 = 132;
const SHL: u32 = 196;

#[derive(Default)]
struct Types {
    bound: u32,
    added: Vec<u32>,
    unsigned: HashMap<u32, u32>,
    vectors: HashMap<(u32, u32), u32>,
    zeroes: HashMap<u32, u32>,
}

fn emit(out: &mut Vec<u32>, opcode: u32, operands: &[u32]) {
    out.push(((operands.len() as u32 + 1) << 16) | opcode);
    out.extend_from_slice(operands);
}

impl Types {
    fn fresh(&mut self) -> Result<u32> {
        let id = self.bound;
        self.bound = id
            .checked_add(1)
            .context("SPIR-V identifier bound overflow")?;
        Ok(id)
    }

    fn bits(&mut self, width: u32, count: u32) -> Result<u32> {
        let scalar = if let Some(&id) = self.unsigned.get(&width) {
            id
        } else {
            let id = self.fresh()?;
            emit(&mut self.added, INT, &[id, width, 0]);
            self.unsigned.insert(width, id);
            id
        };
        if count == 1 {
            return Ok(scalar);
        }
        if let Some(&id) = self.vectors.get(&(scalar, count)) {
            return Ok(id);
        }
        let id = self.fresh()?;
        emit(&mut self.added, VECTOR, &[id, scalar, count]);
        self.vectors.insert((scalar, count), id);
        Ok(id)
    }

    fn zero(&mut self, bits: u32) -> Result<u32> {
        if let Some(&id) = self.zeroes.get(&bits) {
            return Ok(id);
        }
        let id = self.fresh()?;
        emit(&mut self.added, ZERO, &[bits, id]);
        self.zeroes.insert(bits, id);
        Ok(id)
    }
}

fn validate_types(code: &[u32], types: &mut Types) -> Result<HashMap<u32, (u32, u32)>> {
    let mut signed = HashMap::new();
    let mut tail = code;
    while let Some(&op) = tail.first() {
        let len = (op >> 16) as usize;
        ensure!(
            len != 0 && len <= tail.len(),
            "invalid SPIR-V instruction span"
        );
        let (args, rest) = tail.split_at(len);
        tail = rest;
        let opcode = op & 0xffff;
        if matches!(opcode, INT | VECTOR) {
            ensure!(
                len <= 4,
                "too many values to unpack (expected 3, got {})",
                len - 1
            );
            ensure!(
                len == 4,
                "not enough values to unpack (expected 3, got {})",
                len - 1
            );
            let (id, a, b) = (args[1], args[2], args[3]);
            if opcode == VECTOR {
                types.vectors.insert((a, b), id);
            } else if b == 0 {
                types.unsigned.insert(a, id);
            } else {
                signed.insert(a, id);
            }
        }
    }
    let mut shapes: HashMap<_, _> = signed.into_iter().map(|(w, id)| (id, (w, 1))).collect();
    for (&(element, count), &id) in &types.vectors {
        if let Some(&(width, 1)) = shapes.get(&element) {
            shapes.insert(id, (width, count));
        }
    }
    Ok(shapes)
}

fn rewrite(data: &[u8]) -> Result<Option<Vec<u8>>> {
    let (chunks, tail) = data.as_chunks::<4>();
    ensure!(
        tail.is_empty(),
        "unpack requires a buffer of {} bytes",
        chunks.len() * 4
    );
    ensure!(chunks.len() >= 4, "list index out of range");
    if chunks.len() <= 5 {
        return Ok(None);
    }
    let words: Vec<_> = chunks.iter().copied().map(u32::from_le_bytes).collect();
    let mut types = Types {
        bound: words[3],
        ..Types::default()
    };
    let shapes = validate_types(&words[5..], &mut types)?;
    // Copy unchanged spans together, keeping an untouched module allocation-free
    // after decoding. New declarations go before the first OpFunction.
    let mut code = Vec::new();
    let (mut at, mut copied, mut first) = (5, 5, None);
    while at < words.len() {
        let start = at;
        let opcode = words[start] & 0xffff;
        at += (words[start] >> 16) as usize;
        if opcode == FUNCTION && first.is_none() {
            first = Some(code.len() + start - copied);
        }
        if !matches!(opcode, NEGATE | ADD | SUB | MUL | SHL) {
            continue;
        }
        let args = &words[start + 1..at];
        let &signed = args.first().context("tuple index out of range")?;
        let Some(&(width, count)) = shapes.get(&signed) else {
            continue;
        };
        ensure!(
            args.len() >= 3,
            "not enough values to unpack (expected at least 3, got {})",
            args.len()
        );
        code.extend_from_slice(&words[copied..start]);
        copied = at;
        let bits = types.bits(width, count)?;
        let left = types.fresh()?;
        let value = types.fresh()?;
        emit(&mut code, BITCAST, &[bits, left, args[2]]);
        if opcode == NEGATE {
            let zero = types.zero(bits)?;
            emit(&mut code, SUB, &[bits, value, zero, left]);
        } else {
            let rhs = *args.get(3).context("list index out of range")?;
            // A shift count keeps its declared type, even for vector shifts.
            let right = if opcode == SHL {
                rhs
            } else {
                let id = types.fresh()?;
                emit(&mut code, BITCAST, &[bits, id, rhs]);
                id
            };
            emit(&mut code, opcode, &[bits, value, left, right]);
        }
        emit(&mut code, BITCAST, &[signed, args[1], value]);
    }
    if copied == 5 {
        return Ok(None);
    }
    let first = first.context("SPIR-V arithmetic outside a function")?;
    code.extend_from_slice(&words[copied..]);
    let mut header = words[..5].to_vec();
    header[3] = types.bound;
    let mut out = Vec::with_capacity(4 * (5 + code.len() + types.added.len()));
    for section in [
        &header[..],
        &code[..first],
        &types.added[..],
        &code[first..],
    ] {
        out.extend(section.iter().flat_map(|v| v.to_le_bytes()));
    }
    Ok(Some(out))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    match action {
        "file" => {
            let path = fields["path"].as_str().context("Missing module path")?;
            let src = fs::read(path)?;
            if let Some(out) = rewrite(&src)? {
                fs::write(path, out)?;
            }
            Ok(Value::Null)
        }
        // The importable diagnostic API accepts arbitrary in-memory bytes.
        // The build passes just a path and keeps shader contents out of JSON.
        "bytes" => {
            let hex = fields["data"].as_str().context("Missing module data")?;
            ensure!(
                hex.is_ascii() && hex.len().is_multiple_of(2),
                "Invalid SPIR-V byte string"
            );
            let bytes = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
                .collect::<Result<Vec<_>, _>>()?;
            let Some(out) = rewrite(&bytes)? else {
                return Ok(Value::Null);
            };
            let mut encoded = String::with_capacity(2 * out.len());
            for b in out {
                write!(encoded, "{b:02x}")?;
            }
            Ok(json!(encoded))
        }
        _ => bail!("Unknown SPIR-V arithmetic action {action}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn encode(data: &[u32]) -> Vec<u8> {
        data.iter().flat_map(|w| w.to_le_bytes()).collect()
    }

    #[test]
    fn signed_shifts_use_the_original_count() {
        let mut module = vec![0x07230203, 0x10000, 0, 32, 0];
        emit(&mut module, INT, &[2, 32, 1]);
        emit(&mut module, FUNCTION, &[1, 8, 0, 4]);
        emit(&mut module, SHL, &[2, 17, 12, 13]);
        let result = rewrite(&encode(&module)).unwrap().unwrap();
        let words = result
            .as_chunks::<4>()
            .0
            .iter()
            .copied()
            .map(u32::from_le_bytes)
            .collect::<Vec<_>>();
        assert_eq!(words[3], 35);
        assert_eq!(words[9..13], [4 << 16 | INT, 32, 32, 0]);
        assert_eq!(
            words[words.len() - 9..],
            [5 << 16 | SHL, 32, 34, 33, 13, 4 << 16 | BITCAST, 2, 17, 34]
        );
        assert!(rewrite(&result).unwrap().is_none());
    }

    #[test]
    fn invalid_modules_do_not_publish_partial_rewrites() {
        let mut module = vec![0x07230203, 0x10000, 0, u32::MAX, 0];
        emit(&mut module, INT, &[2, 32, 1]);
        emit(&mut module, FUNCTION, &[1, 8, 0, 4]);
        emit(&mut module, NEGATE, &[2, 17, 12]);
        assert!(rewrite(&encode(&module)).is_err());
        module[3] = 32;
        module.push(0);
        assert!(rewrite(&encode(&module)).is_err());
        module.pop();
        assert!(rewrite(&encode(&module)).unwrap().is_some());
    }
}
