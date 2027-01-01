// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
//! Inspect Vulkan entry points and recognize a geometry shader that can
//! be folded into the vertex stage. Unknown operations invalidate the proof.
//! SPIR-V identifiers are sparse keys and never control allocation sizes.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::{CStr, CString, c_char},
    panic::catch_unwind,
    ptr,
    sync::LazyLock,
};

const BUILTIN: u32 = 11;
const LOCATION: u32 = 30;
const COMPONENT: u32 = 31;
const POSITION: u32 = 0;
const VIEWPORT: u32 = 10;
const INSTANCE: u32 = 43;

type Op<'a> = (u16, &'a [u32]);

// Keep valid prefix instructions for callers iterating spv_ops lazily.
fn instructions(words: &[u32]) -> (Vec<Op<'_>>, bool) {
    let mut rest = words.get(5..).unwrap_or_default();
    let mut ops = Vec::with_capacity(rest.len() / 4);
    while let Some((&header, operands)) = rest.split_first() {
        let count = (header >> 16) as usize;
        if count == 0 || count > rest.len() {
            return (ops, false);
        }
        let (args, next) = operands.split_at(count - 1);
        ops.push((header as u16, args));
        rest = next;
    }
    (ops, true)
}

fn entry_name(entry: &[u32]) -> Result<Vec<u8>> {
    let name = entry.get(2..).context("tuple index out of range")?;
    Ok(name
        .iter()
        .flat_map(|word| word.to_le_bytes())
        .take_while(|&b| b != 0)
        .collect())
}

fn interface_start(entry: &[u32]) -> Result<usize> {
    entry
        .iter()
        .enumerate()
        .skip(2)
        .find_map(|(index, word)| word.to_le_bytes().contains(&0).then_some(index + 1))
        .context("Unterminated entry name")
}

fn single_entry<'a>(ops: &[Op<'a>]) -> Result<&'a [u32]> {
    let mut entries = ops.iter().filter(|(code, _)| *code == 15);
    let (_, args) = entries
        .next()
        .context("not enough values to unpack (expected 1, got 0)")?;
    ensure!(
        entries.next().is_none(),
        "too many values to unpack (expected 1)"
    );
    Ok(args)
}

// Return contiguous ranges of original words. For a multi-entry module the
// retained function bodies can dwarf the few declarations being filtered.
fn retained_ranges(ops: &[Op<'_>], model: u32, function: u32, name: &[u8]) -> Result<Value> {
    let mut ranges = Vec::new();
    let (mut start, mut offset) = (5, 5);
    for &(op, args) in ops {
        let keep = match op {
            15 => {
                args.first().context("tuple index out of range")? == &model
                    && args.get(1).context("tuple index out of range")? == &function
                    && entry_name(args)? == name
            }
            16 | 331 => args.first().context("tuple index out of range")? == &function,
            _ => true,
        };
        let next = offset + args.len() + 1;
        if !keep {
            if start < offset {
                ranges.push((start, offset));
            }
            start = next;
        }
        offset = next;
    }
    if start < offset {
        ranges.push((start, offset));
    }
    Ok(json!(ranges))
}

fn tess_control_mode(ops: &[Op<'_>], entry: u32) -> Result<Value> {
    let mut modes = HashMap::new();
    for &(op, args) in ops {
        if op == 16 && *args.first().context("tuple index out of range")? == entry {
            let mode = *args.get(1).context("tuple index out of range")?;
            modes.insert(mode, &args[2..]);
        }
    }
    let points = modes.get(&26).copied().unwrap_or(&[0]);
    // DXVK records subdivision and winding on the control stage.
    let first = |options: &[(u32, u32)]| {
        options
            .iter()
            .find_map(|(mode, value)| modes.contains_key(mode).then_some(*value))
            .unwrap_or(0)
    };
    Ok(json!([
        points,
        first(&[(22, 3), (24, 4)]),
        first(&[(3, 2), (2, 3), (1, 1)]),
        first(&[(4, 1), (5, 2)]),
    ]))
}

fn duplicate_inputs(ops: &[Op<'_>]) -> bool {
    let mut inputs = HashSet::new();
    let mut locations = HashMap::new();
    let mut components = HashMap::new();
    for &(op, args) in ops {
        match (op, args) {
            (59, &[_, id, 1, ..]) => {
                inputs.insert(id);
            }
            (71, &[id, LOCATION, location, ..]) => {
                locations.insert(id, location);
            }
            (71, &[id, COMPONENT, component, ..]) => {
                components.insert(id, component);
            }
            _ => {}
        }
    }
    let mut seen = HashSet::new();
    inputs.into_iter().any(|id| {
        locations.get(&id).is_some_and(|location| {
            !seen.insert((*location, components.get(&id).copied().unwrap_or(0)))
        })
    })
}

// A Metal viewport index must be uniform across the primitive. Accept
// only scalar outputs whose every store directly uses a loaded InstanceIndex.
fn instance_locations(ops: &[Op<'_>], entry: &[u32]) -> Result<Vec<u32>> {
    if ops.iter().filter(|(op, _)| *op == 54).count() != 1
        || ops.iter().any(|&(op, args)| match (op, args) {
            (10 | 67 | 70, _) | (17, [4441 | 4442, ..]) => true,
            (14, [model, ..]) => *model != 0,
            _ => false,
        })
    {
        return Ok(Vec::new());
    }
    let interface: HashSet<_> = entry[interface_start(entry)?..].iter().copied().collect();
    let mut builtin = HashSet::new();
    let mut outputs = HashSet::new();
    for &(op, args) in ops {
        match (op, args) {
            (71, &[id, BUILTIN, INSTANCE]) if interface.contains(&id) => {
                builtin.insert(id);
            }
            (59, &[_, id, 3, ..]) if interface.contains(&id) => {
                outputs.insert(id);
            }
            _ => {}
        }
    }
    let values: HashSet<_> = ops
        .iter()
        .filter_map(|&(op, args)| match (op, args) {
            (61, &[_, value, ptr, ..]) if builtin.contains(&ptr) => Some(value),
            _ => None,
        })
        .collect();
    if values.is_empty() {
        return Ok(Vec::new());
    }
    let mut written = HashSet::new();
    let mut rejected = HashSet::new();
    let mut locations = BTreeMap::new();
    for &(op, args) in ops {
        match (op, args) {
            (62, &[id, value, ..]) if outputs.contains(&id) => {
                if values.contains(&value) {
                    written.insert(id);
                } else {
                    rejected.insert(id);
                }
            }
            (65 | 66 | 83, &[_, _, id, ..]) | (63 | 64, &[id, ..]) => {
                rejected.insert(id);
            }
            (71, &[id, LOCATION, loc]) if outputs.contains(&id) => {
                // Alias locations are ambiguous even if one member is unused.
                locations
                    .entry(loc)
                    .and_modify(|other| *other = None)
                    .or_insert(Some(id));
            }
            _ => {}
        }
    }
    Ok(locations
        .into_iter()
        .filter_map(|(loc, id)| {
            let id = id?;
            (written.contains(&id) && !rejected.contains(&id)).then_some(loc)
        })
        .collect())
}

fn viewport_variant(src: &str, key: &str, location: &str) -> Option<String> {
    static ATTR: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\[\[([^\]]+)\]\]").unwrap());
    static MEMBER: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\buint\s+\w+\s+(\[\[user\(locn([0-9]+)\)\]\]);").unwrap());
    let tag = format!("struct vk_{key}_out");
    let tail = src
        .match_indices(&tag)
        .find_map(|(offset, _)| src[offset + tag.len()..].trim_start().strip_prefix('{'))?;
    let (body, _) = tail.split_once("};")?;
    if ATTR
        .captures_iter(body)
        .any(|attr| &attr[1] != "position" && !attr[1].starts_with("user("))
    {
        return None;
    }
    let member = MEMBER.captures_iter(body).find(|cap| &cap[2] == location)?;
    let attr = member.get(1)?;
    let offset = src.len() - tail.len();
    let mut variant = src.to_owned();
    variant.replace_range(
        offset + attr.start()..offset + attr.end(),
        "[[viewport_array_index]]",
    );
    Some(variant.replace(&format!("vk_{key}"), &format!("vk_{key}_vp{location}")))
}

// An input element has identity, not just a type. Composite values refer
// to immutable records so copying a nested vector never duplicates its tree.
#[derive(Clone, Copy)]
enum Symbol {
    Number(u32),
    Condition(bool),
    Input(u32, u32),
    Composite(usize),
}

impl Symbol {
    fn number(self) -> Option<u32> {
        match self {
            Self::Number(n) => Some(n),
            Self::Condition(v) => Some(v.into()),
            _ => None,
        }
    }
}

#[derive(Default)]
struct Proof {
    integers: HashSet<u32>,
    values: HashMap<u32, Symbol>,
    memory: HashMap<u32, Symbol>,
    composites: Vec<Vec<Symbol>>,
    pointers: HashMap<u32, (u32, Vec<Symbol>)>,
    forwarded: HashMap<u32, u32>, // output variable -> input variable
    routes: HashMap<u32, u32>,    // spare uint input -> location
    target: u32,                  // ViewportIndex output
}

impl Proof {
    fn composite(&mut self, elements: Vec<Symbol>) -> Symbol {
        let index = self.composites.len();
        self.composites.push(elements);
        Symbol::Composite(index)
    }

    fn extract(&self, mut value: Symbol, indices: impl Iterator<Item = Symbol>) -> Option<Symbol> {
        for index in indices {
            let Symbol::Composite(record) = value else {
                return None;
            };
            value = *self.composites.get(record)?.get(index.number()? as usize)?;
        }
        Some(value)
    }

    fn execute(mut self, body: &[Op<'_>]) -> Option<u32> {
        let labels: HashMap<_, _> = body
            .iter()
            .enumerate()
            .filter_map(|(pc, &(op, args))| (op == 248).then_some((*args.first()?, pc)))
            .collect();
        let mut locals = HashSet::new();
        let mut phis = Vec::new();
        let (mut pc, mut block) = (0, None);
        let (mut route, mut emitted, mut ended) = (None, 0, false);
        // Only constant control flow is understood. The instruction budget
        // also bounds malformed loops in shader modules from the archive.
        for _ in 0..256 {
            let &(op, args) = body.get(pc)?;
            pc += 1;
            match (op, args) {
                (248, &[label, ..]) => {
                    let previous = block.replace(label);
                    // Read all predecessor values before assigning any phi.
                    while let Some(&(245, phi)) = body.get(pc) {
                        let (pairs, _) = phi.get(2..)?.as_chunks::<2>();
                        let value = pairs.iter().rev().find(|pair| Some(pair[1]) == previous)?[0];
                        phis.push((phi[1], *self.values.get(&value)?));
                        pc += 1;
                    }
                    self.values.extend(phis.drain(..));
                }
                (59, &[_, id, 7]) => {
                    locals.insert(id);
                    self.pointers.insert(id, (id, Vec::new()));
                }
                (65, [_, id, ptr, indices @ ..]) => {
                    let (base, mut path) = self.pointers.get(ptr)?.clone();
                    // A derived pointer may never be read. Resolve indices only
                    // on load, preserving the value held at OpAccessChain.
                    for index in indices {
                        path.push(*self.values.get(index)?);
                    }
                    self.pointers.insert(*id, (base, path));
                }
                (61, [_, id, ptr]) => {
                    let (base, indices) = self.pointers.get(ptr)?;
                    let value = self.extract(*self.memory.get(base)?, indices.iter().copied())?;
                    self.values.insert(*id, value);
                }
                (62, [ptr, value]) => {
                    if *ptr != self.target
                        && !locals.contains(ptr)
                        && !self.forwarded.contains_key(ptr)
                    {
                        return None;
                    }
                    self.memory.insert(*ptr, *self.values.get(value)?);
                }
                (80, [_, id, parts @ ..]) => {
                    let parts = parts
                        .iter()
                        .map(|id| self.values.get(id).copied())
                        .collect::<Option<_>>()?;
                    let value = self.composite(parts);
                    self.values.insert(*id, value);
                }
                (81, [_, id, src, indices @ ..]) => {
                    let value = self.extract(
                        *self.values.get(src)?,
                        indices.iter().copied().map(Symbol::Number),
                    )?;
                    self.values.insert(*id, value);
                }
                (83, [_, id, src, ..]) => {
                    self.values.insert(*id, *self.values.get(src)?);
                }
                (128 | 177, [ty, id, left, right, ..]) => {
                    let x = self.values.get(left)?.number()?;
                    let y = self.values.get(right)?.number()?;
                    let value = if op == 177 {
                        Symbol::Condition((x as i32) < (y as i32))
                    } else if self.integers.contains(ty) {
                        Symbol::Number(x.wrapping_add(y))
                    } else {
                        return None;
                    };
                    self.values.insert(*id, value);
                }
                (218, _) => {
                    // Each emit invalidates the outputs. All of them must be
                    // written again and correspond to this exact input vertex.
                    if ended || emitted == 3 {
                        return None;
                    }
                    for (out, input) in &self.forwarded {
                        let Symbol::Input(id, index) = self.memory.remove(out)? else {
                            return None;
                        };
                        if id != *input || index != emitted {
                            return None;
                        }
                    }
                    let Symbol::Input(id, index) = self.memory.remove(&self.target)? else {
                        return None;
                    };
                    let loc = *self.routes.get(&id)?;
                    if index != emitted || route.is_some_and(|prev| prev != loc) {
                        return None;
                    }
                    route = Some(loc);
                    emitted += 1;
                }
                (219, _) if !ended && emitted == 3 => ended = true,
                (246 | 247, _) => {}
                (249, [label, ..]) => pc = *labels.get(label)?,
                (250, [condition, yes, no, ..]) => {
                    let Symbol::Condition(take) = self.values.get(condition)? else {
                        return None;
                    };
                    pc = *labels.get(if *take { yes } else { no })?;
                }
                (253, _) if emitted == 3 => return route,
                _ => return None,
            }
        }
        None
    }
}

fn geometry_viewport(ops: &[Op<'_>], entry: &[u32]) -> Result<Option<u32>> {
    let function = *entry.get(1).context("tuple index out of range")?;
    let mut start = None;
    let mut modes = 0;
    let mut decorations = HashMap::new();
    let mut unsigned = HashSet::new();
    let mut scalars = HashSet::new();
    let mut pointers = HashMap::new();
    let mut variables = HashMap::new();
    let mut proof = Proof::default();
    for (index, &(op, args)) in ops.iter().enumerate() {
        match (op, args) {
            // Exactly one triangle in and one triangle strip out.
            (16, [func, mode @ ..]) if *func == function => {
                modes |= match mode {
                    [0, 1] => 0,
                    [22] => 1,
                    [29] => 2,
                    [26, 3] => 4,
                    _ => return Ok(None),
                };
            }
            (54, [_, id, ..]) if *id == function && start.is_none() => start = Some(index + 1),
            (17, [1 | 2 | 57]) => {}
            (10 | 17 | 54 | 331 | 332, _) => return Ok(None),
            (71, &[id, kind @ (BUILTIN | LOCATION), value])
                if decorations.insert(id, (kind, value)).is_none() => {}
            (71, _) => return Ok(None),
            (21, [id, 32, sign @ ..]) => {
                proof.integers.insert(*id);
                scalars.insert(*id);
                if sign == [0] {
                    unsigned.insert(*id);
                }
            }
            (22, &[id, 32, ..]) => {
                scalars.insert(id);
            }
            (32, [id, ty @ ..]) => {
                pointers.insert(*id, ty);
            }
            (59, &[ty, id, storage, ..]) if storage != 7 => {
                variables.insert(id, ty);
            }
            _ => {}
        }
    }
    let Some(start) = start.filter(|_| modes == 7) else {
        return Ok(None);
    };
    let interface: HashSet<_> = entry[interface_start(entry)?..].iter().copied().collect();
    if variables.len() != interface.len() || !variables.keys().all(|id| interface.contains(id)) {
        return Ok(None);
    }
    let mut varyings = scalars.clone();
    for &(op, args) in ops {
        match (op, args) {
            (23, &[id, component, ..]) if scalars.contains(&component) => {
                varyings.insert(id);
            }
            (43, &[ty, id, value, ..]) if proof.integers.contains(&ty) => {
                proof.values.insert(id, Symbol::Number(value));
            }
            _ => {}
        }
    }
    let arrays: HashMap<_, _> = ops
        .iter()
        .filter_map(|&(op, args)| match (op, args) {
            (28, &[id, ty, count, ..])
                if matches!(proof.values.get(&count), Some(Symbol::Number(3))) =>
            {
                Some((id, ty))
            }
            _ => None,
        })
        .collect();
    let mut inputs = HashMap::new();
    let mut outputs = HashMap::new();
    for (var, pointer) in variables {
        let Some(&attr) = decorations.get(&var) else {
            return Ok(None);
        };
        let ty = pointers
            .get(&pointer)
            .with_context(|| format!("Missing pointer {pointer}"))?;
        let &[storage, ty] = *ty else { return Ok(None) };
        proof.pointers.insert(var, (var, Vec::new()));
        if storage == 1 {
            let Some(&element) = arrays.get(&ty) else {
                return Ok(None);
            };
            if !varyings.contains(&element) || inputs.insert(attr, (element, var)).is_some() {
                return Ok(None);
            }
            let array = proof.composite((0..3).map(|i| Symbol::Input(var, i)).collect());
            proof.memory.insert(var, array);
        } else if storage != 3
            || !varyings.contains(&ty)
            || outputs.insert(attr, (ty, var)).is_some()
        {
            return Ok(None);
        }
    }
    let Some(&(ty, target)) = outputs.get(&(BUILTIN, VIEWPORT)) else {
        return Ok(None);
    };
    if !unsigned.contains(&ty) || !outputs.contains_key(&(BUILTIN, POSITION)) {
        return Ok(None);
    }
    proof.target = target;
    for (&attr, &(ty, var)) in &outputs {
        if attr == (BUILTIN, VIEWPORT) {
            continue;
        }
        if attr != (BUILTIN, POSITION) && attr.0 != LOCATION {
            return Ok(None);
        }
        let Some(&(kind, input)) = inputs.get(&attr) else {
            return Ok(None);
        };
        if kind != ty {
            return Ok(None);
        }
        proof.forwarded.insert(var, input);
    }
    for (attr, (ty, var)) in inputs {
        if attr.0 == LOCATION
            && attr.1 < 32
            && !outputs.contains_key(&attr)
            && unsigned.contains(&ty)
        {
            proof.routes.insert(var, attr.1);
        }
    }
    if proof.routes.is_empty() {
        return Ok(None);
    }
    Ok(proof.execute(&ops[start..]))
}

pub(crate) fn run(action: &str, fields: &Value) -> Result<Value> {
    let text = |key: &str| {
        fields[key]
            .as_str()
            .with_context(|| format!("Missing Vulkan {key}"))
    };
    if action == "variant" {
        return Ok(json!(viewport_variant(
            text("src")?,
            text("key")?,
            text("location")?
        )));
    }
    bail!("Unknown viewport source action {action}")
}

fn analyze(action: &str, words: &[u32], model: u32, function: u32, name: &[u8]) -> Result<Value> {
    if action == "interface" {
        return Ok(json!(interface_start(words)?));
    }
    let (ops, complete) = instructions(words);
    if action == "ops" {
        let mut offset = 5;
        let spans: Vec<_> = ops
            .into_iter()
            .map(|(op, args)| {
                let start = offset + 1;
                offset = start + args.len();
                (op, start, offset)
            })
            .collect();
        return Ok(json!([spans, complete]));
    }
    ensure!(complete, "malformed SPIR-V instruction length");
    match action {
        "geometry" => Ok(json!(geometry_viewport(&ops, single_entry(&ops)?)?)),
        "instances" => Ok(json!(instance_locations(&ops, single_entry(&ops)?)?)),
        "duplicate" => Ok(json!(duplicate_inputs(&ops))),
        "entries" => {
            let mut entries = Vec::new();
            for &(op, args) in &ops {
                if op == 15 {
                    let name = entry_name(args)?;
                    entries.push((args[0], args[1], name));
                }
            }
            Ok(json!(entries))
        }
        "only" => retained_ranges(&ops, model, function, name),
        "tess" => tess_control_mode(&ops, function),
        _ => bail!("Unknown viewport action {action}"),
    }
}

/// Analyze one packed module. Only the compact result crosses the JSON boundary.
///
/// # Safety
/// The worker lends an immutable array of count native u32 words, a C action
/// string, and name_len bytes of an entry name. Empty buffers may be null.
/// Release a non-null reply with feo_shader_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn feo_vk_viewport(
    action: *const c_char,
    words: *const u32,
    count: usize,
    model: u32,
    function: u32,
    name: *const u8,
    name_len: usize,
) -> *mut c_char {
    if action.is_null()
        || count > isize::MAX as usize / size_of::<u32>()
        || name_len > isize::MAX as usize
        || (count != 0 && (words.is_null() || !words.is_aligned()))
        || (name_len != 0 && name.is_null())
    {
        return ptr::null_mut();
    }
    catch_unwind(|| {
        // SAFETY: Python holds both buffers across this call. No references
        // to them escape analysis, including on a malformed instruction.
        let (action, words, name) = unsafe {
            (
                CStr::from_ptr(action).to_str().ok()?,
                if count == 0 {
                    &[]
                } else {
                    std::slice::from_raw_parts(words, count)
                },
                if name_len == 0 {
                    &[]
                } else {
                    std::slice::from_raw_parts(name, name_len)
                },
            )
        };
        let response = match analyze(action, words, model, function, name) {
            Ok(value) => (true, value),
            Err(error) => (false, Value::String(error.to_string())),
        };
        CString::new(serde_json::to_vec(&response).ok()?).ok()
    })
    .ok()
    .flatten()
    .map_or(ptr::null_mut(), CString::into_raw)
}
