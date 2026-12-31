//! Map Ryujinx resource descriptors and SPIRV-Cross argument IDs to the NVN
//! replay ABI. Decode all members of a descriptor set in a single call.
use anyhow::{Context, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{collections::BTreeMap, sync::LazyLock};

macro_rules! pattern {
    ($s:literal) => {{
        static RE: LazyLock<Regex> = LazyLock::new(|| Regex::new($s).unwrap());
        &*RE
    }};
}

// Check constants at import, even for shaders that only use a subset of them.
// No worker-global mutable state and no per-binding ABI round trips.
macro_rules! layout {
    ($($id:ident: $t:ty = $v:expr),+ $(,)?) => {
        $(const $id:$t = $v;)+
        fn verify(abi:&Value) -> Result<Value> {
            $(ensure!(abi[stringify!($id)] == $id, "Incompatible shader ABI {}", stringify!($id));)+
            Ok(Value::Null)
        }
    }
}
layout! {
    C2_ROW:u64 = 8, C2_TEX:u64=0x20, C2_IMG:u64=0x120, C2_IMG_SLOTS:u64=8,
    C2_SEPTEX:u64=0x168, C2_SAMP:u64=0x568, C2_SEP_SLOTS:u64=128, SEPTEX_SLOT0:u64=128,
    C0_ROW:u64=16, C0_SSBO_SLOTS:u64=16, C0_CS_UBO:u64=0x210, C0_CS_UBO_SLOTS:u64=16,
    PUSH_BANK:u64=24, PUSH_SIZE:u64=256, PUSH_BLOCKS:u64=8,
    CBSIZE_BANK:u64=25, TBIAS_BANK:u64=26, SBLEN_BANK:u64=27, SBLEN_SLOTS:u64=32,
    GMEM_MAP_CB_SLOT:u64=255, GMEM_LOG_CB_OFFSET:u64=1, GPTR_MAX:usize=64, SREG_C2:u64=255,
    TEX_QUERY_MEMBER:&str="nvn_texture_query", TEX_META_PREFIX:&str="nvn_texq_",
    BORDER_TWIN:&str="_w", BORDER_MEMBER:&str="dm_border",
}

fn rows<'a>(res: &'a Value, key: &str) -> &'a [Value] {
    res[key].as_array().map_or(&[], Vec::as_slice)
}

fn number(s: &str) -> Result<u64> {
    Ok(s.parse::<u32>()?.into())
}

fn slot(word: u64, base: u64, pitch: u64, count: u64) -> Option<u64> {
    let byte = (word * 4).checked_sub(base)?;
    (byte.is_multiple_of(pitch) && byte / pitch < count).then_some(byte / pitch)
}

// The Ryujinx.Graphics.Shader texture handle packs two 14-bit word offsets
// and a four-bit type. Its upper bank half stores one plus the sampler bank.
// The word offsets are *not* the packed texture and sampler IDs themselves.
#[derive(Debug)]
struct Handle {
    image: bool,
    banks: Option<u64>,
    handle: u64,
    full: bool,
}

type Uniform = (u64, u64);

impl Handle {
    fn parse(name: &str) -> Result<Option<Self>> {
        let Some(c) = pattern!(r"^[a-z]+_([ti])\w*?_(?:cb([0-9]+)|tcb)_([0-9A-F]+)").captures(name)
        else {
            return Ok(None);
        };
        Ok(Some(Self {
            image: &c[1] == "i",
            banks: c.get(2).map(|n| number(n.as_str())).transpose()?,
            handle: u32::from_str_radix(&c[3], 16)?.into(),
            full: c[0].len() == name.len(),
        }))
    }
    fn texture_bank(&self) -> u64 {
        self.banks.unwrap_or(2) & 0xffff
    }
    fn sampler_bank(&self) -> Option<u64> {
        (self.banks.unwrap_or(0) >> 16).checked_sub(1)
    }
    fn first(&self) -> u64 {
        self.handle & 0x3fff
    }
    fn second(&self) -> u64 {
        (self.handle >> 14) & 0x3fff
    }
    fn kind(&self) -> u64 {
        self.handle >> 28
    }
    fn slots(&self) -> (Option<u64>, Option<u64>, u64) {
        let bank = self.texture_bank();
        let ty = self.kind();
        let words = [self.first(), self.second()];
        let all = &words[..if ty == 0 { 1 } else { 2 }];
        if self.image {
            let img = if bank == 2 {
                all.iter()
                    .find_map(|&w| slot(w, C2_IMG, C2_ROW, C2_IMG_SLOTS))
            } else {
                None
            };
            return (img, None, ty);
        }
        let tex = if bank == 2 {
            let tw = if matches!(ty, 2 | 3) {
                &words[..1]
            } else {
                all
            };
            tw.iter()
                .find_map(|&w| slot(w, C2_TEX, C2_ROW, (C2_SEPTEX - C2_TEX) / C2_ROW))
                .or_else(|| {
                    tw.iter()
                        .find_map(|&w| slot(w, C2_SEPTEX, C2_ROW, (C2_SAMP - C2_SEPTEX) / C2_ROW))
                        .map(|v| v + SEPTEX_SLOT0)
                })
        } else {
            None
        };
        let samp = if ty != 3 && self.sampler_bank().unwrap_or(bank) == 2 {
            all.iter().find_map(|&w| slot(w, C2_SAMP, C2_ROW, u64::MAX))
        } else {
            None
        };
        (tex, samp, ty)
    }
    fn ubo(&self) -> Option<((u64, u64), Sampler)> {
        let tb = self.texture_bank();
        if self.image || !(3..=16).contains(&tb) {
            return None;
        }
        let first = (tb - 3, self.first() * 4);
        let sampler = match self.kind() {
            0 => Sampler::Uniform(first),
            1 => match self.sampler_bank().unwrap_or(tb) {
                2 => Sampler::Driver(self.second() * 4),
                n @ 3..=16 => Sampler::Uniform((n - 3, self.second() * 4)),
                _ => return None,
            },
            3 => Sampler::Constant(self.second()),
            _ => return None,
        };
        Some((first, sampler))
    }
    fn raw_id(&self) -> Option<(Option<Uniform>, Uniform)> {
        if self.image || !self.full || self.kind() != 2 {
            return None;
        }
        let tb = self.texture_bank();
        let sb = self.sampler_bank()?;
        if !(2..=16).contains(&tb) || !(3..=16).contains(&sb) {
            return None;
        }
        Some((
            tb.checked_sub(3).map(|x| (x, self.first() * 4)),
            (sb - 3, self.second() * 4),
        ))
    }
    fn ubo_image(&self) -> Option<(u64, u64)> {
        let n = self.banks?;
        (self.image && (3..=16).contains(&n)).then(|| (n - 3, self.handle * 4))
    }
    fn push_image(&self) -> Option<u64> {
        let off = self.handle * 4;
        (self.image && self.banks == Some(PUSH_BANK) && off + 4 <= PUSH_BLOCKS * PUSH_SIZE)
            .then_some(off)
    }
    fn c2_array(&self, ty: &str) -> Option<(u64, Option<u64>)> {
        if !self.full || self.image || !ty.starts_with("array<") {
            return None;
        }
        match self.kind() {
            0 if self.banks == Some(2) => Some((self.first() * 4, None)),
            1 if self.texture_bank() == 2 && self.sampler_bank() == Some(2) => {
                Some((self.first() * 4, Some(self.second() * 4)))
            }
            _ => None,
        }
    }
}
#[derive(Clone, Copy)]
enum Sampler {
    Uniform((u64, u64)),
    Driver(u64),
    Constant(u64),
}

fn bias(name: &str, res: &Value) -> Result<Option<u64>> {
    let Some(m) =
        pattern!(r"^[a-z]+_([ti])[a-z0-9]*_(?:cb([0-9]+)|tcb)_([0-9A-F]+)(?:_|$)").captures(name)
    else {
        return Ok(None);
    };
    let h = u32::from_str_radix(&m[3], 16)?;
    let bank = m.get(2).map(|v| number(v.as_str())).transpose()?;
    let list = if &m[1] == "i" { "images" } else { "textures" };
    Ok(rows(res, list).iter().find_map(|i| {
        let matches = match bank {
            Some(b) => i["cbuf_slot"] == b,
            None => i["cbuf_slot"].as_i64().is_some_and(|n| n < 0),
        };
        if matches && i["handle"] == h {
            i["tbx"].as_u64()
        } else {
            None
        }
    }))
}

fn entries(res: &Value) -> Result<u64> {
    let mut hi = 0;
    for b in rows(res, "images").iter().chain(rows(res, "textures")) {
        if let Some(at) = b["tbx"].as_u64() {
            let len = b["array"].as_i64().unwrap_or(1).max(1) as u64;
            let width = if b["row_bias"] == true { 2 } else { 1 };
            hi = hi.max(
                at.checked_add(len * width)
                    .context("Invalid image bias table")?,
            );
        }
    }
    Ok(hi.checked_add(3).context("Invalid image bias table")? & !3)
}

fn c2_slots(name: &str, ty: &str, res: &Value) -> Option<&'static str> {
    if !name.ends_with("_cb0_40000000") {
        return None;
    }
    let c = pattern!(r"^array<(.+), ([0-9]+)>$").captures(ty)?;
    let n = c[2].parse::<u32>().ok()?;
    let sampler = &c[1] == "sampler";
    if !(1..=32).contains(&n) || (!sampler && !c[1].starts_with("texture_buffer")) {
        return None;
    }
    rows(res, "textures")
        .iter()
        .any(|t| {
            t["cbuf_slot"] == 0
                && t["handle"] == 0x40000000
                && t["array"] == n
                && t["c2_slots"] == true
                && (t["type"] == 0) == sampler
        })
        .then_some(if sampler { "samp_c2d" } else { "tex_c2d" })
}

fn sites(base: Option<u64>, res: &Value) -> Result<Value> {
    let mut sites = BTreeMap::new();
    for note in rows(res, "notes").iter().filter_map(Value::as_str) {
        let Some(c) =
            pattern!(r"^translator: gptr site ([0-9]+): c([0-9]+)\[([0-9]+)\] \+([0-9]+)\n?$")
                .captures(note)
        else {
            continue;
        };
        let reg = if number(&c[2])? == 0 {
            let w = number(&c[3])?;
            base.and_then(|b| slot(w, b, C0_ROW, C0_SSBO_SLOTS))
        } else {
            None
        };
        sites.insert(number(&c[1])?, (reg, number(&c[4])?));
    }
    ensure!(
        sites.len() <= GPTR_MAX && sites.keys().copied().eq(0..sites.len() as u64),
        "gptr sites {:?} are not 0..n-1 within {GPTR_MAX}",
        sites.keys().collect::<Vec<_>>()
    );
    Ok(Value::Array(
        sites
            .into_values()
            .filter_map(|(v, n)| v.map(|r| json!([r, n])))
            .collect(),
    ))
}

// Preserve insertion order, including the original position of a field
// that is updated later. The builder writes these objects directly to disk.
struct Binding {
    kind: &'static str,
    pairs: Vec<(&'static str, Value)>,
}

impl Binding {
    fn new(name: &str, ty: &str, id: u64) -> Self {
        let mut out = Self {
            kind: "",
            pairs: Vec::with_capacity(10),
        };
        out.set("msl_name", name);
        out.set("msl_type", ty);
        out.set("arg_id", id);
        out
    }
    fn set(&mut self, key: &'static str, v: impl Into<Value>) {
        if let Some((_, prev)) = self.pairs.iter_mut().find(|(k, _)| *k == key) {
            *prev = v.into();
        } else {
            self.pairs.push((key, v.into()));
        }
    }
    fn classify(&mut self, kind: &'static str) {
        self.kind = kind;
        self.set("kind", kind);
    }
    fn uniform(&mut self, p: (u64, u64)) {
        self.set("reg", p.0);
        self.set("off", p.1);
    }
    fn other(&mut self, v: (u64, u64)) {
        self.set("soff", v.1);
        self.set("sreg", v.0);
    }
    fn image_bias(&mut self, name: &str, res: &Value) -> Result<()> {
        if let Some(index) = bias(name, res)? {
            self.set("tbx", index);
        }
        Ok(())
    }
    fn row(&mut self, name: &str, res: &Value) -> Result<()> {
        if matches!(self.kind, "tex" | "tex_ubo" | "tex_c2a" | "tex_c2d")
            && let Some(b) = bias(name, res)?
            && rows(res, "textures")
                .iter()
                .any(|t| t["row_bias"] == true && t["tbx"] == b)
        {
            self.set("tbx", b);
            self.set("fetch1d", true);
        }
        Ok(())
    }
}

struct Set<'a> {
    msl: &'a str,
    res: &'a Value,
    key: &'a str,
    base: Option<u64>,
    compute: bool,
    buffers: Vec<&'a Value>,
}

impl Set<'_> {
    fn storage(&self, e: &mut Binding, name: &str, index: u64) -> Result<bool> {
        e.classify("sbuf");
        e.set("index", index);
        let Some(&b) = self.buffers.get(index as usize) else {
            e.set("reg", Value::Null);
            e.set("rw", false);
            return Ok(false);
        };
        let bank = b["cb_slot"].as_i64().context("Invalid storage bank")?;
        let word = b["cb_offset"].as_i64().context("Invalid storage offset")?;
        if bank == GMEM_MAP_CB_SLOT as i64 {
            if word == GMEM_LOG_CB_OFFSET as i64 {
                e.classify("gmem_log");
                e.set("rw", true);
            } else {
                e.classify("gmem_map");
                e.set(
                    "rw",
                    rows(self.res, "notes")
                        .iter()
                        .filter_map(Value::as_str)
                        .any(|n| {
                            pattern!(r#"operation "(Store|Atomic\w*)" traced to no storage buffer"#)
                                .is_match(n)
                        }),
                );
                e.set("pointers", sites(self.base, self.res)?);
            }
            return Ok(false);
        }
        let off = word.checked_mul(4).context("Invalid storage offset")?;
        let w = u64::try_from(word).ok().filter(|_| bank == 0);
        if self.compute
            && let Some(reg) = w.and_then(|x| slot(x, C0_CS_UBO, C0_ROW, C0_CS_UBO_SLOTS))
        {
            e.classify("ubo_ptr");
            e.set("reg", reg);
        } else if bank == PUSH_BANK as i64 {
            e.classify("sbuf_push");
            e.set("off", off);
        } else if bank >= 3 {
            e.classify("sbuf_ubo");
            e.set("reg", bank - 3);
            e.set("off", off);
        } else {
            e.set(
                "reg",
                self.base
                    .zip(w)
                    .and_then(|(b, x)| slot(x, b, C0_ROW, C0_SSBO_SLOTS)),
            );
        }
        let flags = b["flags"].as_u64().context("Invalid storage flags")?;
        e.set("rw", flags & 1 != 0);
        if flags & 2 != 0 {
            let pos = b["slot"].as_i64().context("Invalid storage slot")?;
            ensure!(
                (0..SBLEN_SLOTS as i64).contains(&pos),
                "{}: storage buffer {name} is bounded but is a {} binding, slot {pos}",
                self.key,
                e.kind
            );
            e.set("sbx", pos);
        }
        Ok(flags & 2 != 0)
    }
    fn constant(&self, e: &mut Binding, n: u64) -> Result<()> {
        match n {
            3..=16 => {
                e.classify("cbuf");
                e.set("reg", n - 3);
                let fixed = rows(self.res, "cbufs")
                    .iter()
                    .find(|b| b["slot"] == n)
                    .map_or(json!(0), |b| b["fixed"].clone());
                e.set("fixed", fixed);
            }
            CBSIZE_BANK => e.classify("cbsize"),
            TBIAS_BANK => {
                e.classify("tbias");
                e.set("n", entries(self.res)?);
            }
            SBLEN_BANK => e.classify("sblen"),
            _ => {
                e.classify(if n == 1 { "c1" } else { "drvcb" });
                e.set("bank", n);
            }
        }
        Ok(())
    }
    fn pool_element(&self, name: &str, ty: &str) -> Option<&str> {
        if !ty.starts_with("constant spvPool_") || ty != format!("constant spvPool_{name}*") {
            return None;
        }
        let prefix = if name.ends_with("_cb0_40000001") {
            "spvPoolRows"
        } else {
            "spvPool"
        };
        self.msl
            .match_indices(&format!("struct {prefix}_{name}"))
            .find_map(|(i, tag)| {
                let c = pattern!(
                    r"^\s*\{\s*uint n;\s*(?:uint bias;\s*)?ulong seen;\s*array<(.+), [0-9]+> e;"
                )
                .captures(&self.msl[i + tag.len()..])?;
                Some(c.get(1)?.as_str())
            })
    }
    fn has_word(&self, needle: &str) -> bool {
        self.msl
            .match_indices(needle)
            .any(|(i, _)| boundary(self.msl, i))
    }
    fn pool(&self, e: &mut Binding, name: &str, el: &str) -> Result<()> {
        if !pattern!(r"^\w+?_cb0_4000000[01](?:_\w*)?$").is_match(name) {
            let (tex, samp) = Handle::parse(name)?
                .and_then(|h| h.ubo())
                .context("Invalid uniform handle table")?;
            e.classify(if el == "sampler" {
                "samp_htab"
            } else {
                "tex_htab"
            });
            e.set("elem", el);
            e.uniform(tex);
            if let Sampler::Driver(off) = samp {
                e.other((SREG_C2, off));
            }
            return Ok(());
        }
        let image = pattern!(r"^[a-z]+_i").is_match(name);
        e.classify(if el == "sampler" {
            "samp_pool"
        } else if image {
            "img_pool"
        } else {
            "tex_pool"
        });
        e.set("elem", el);
        if name.ends_with("_cb0_40000001") {
            e.set("fetch1d", true);
        }
        if e.kind == "img_pool" && self.msl.contains(".atomic_") {
            for (at, part) in self.msl.match_indices(&format!("{name}->e[0])[")) {
                if !boundary(self.msl, at) {
                    continue;
                }
                let mut depth = 1usize;
                let tail = &self.msl[at + part.len()..];
                let end = tail
                    .bytes()
                    .position(|c| {
                        match c {
                            b'[' => depth += 1,
                            b']' => depth -= 1,
                            _ => (),
                        }
                        depth == 0
                    })
                    .with_context(|| format!("{name}: unbalanced pool index"))?;
                if tail[end + 1..].starts_with(".atomic_") {
                    e.set("atomic", true);
                    e.set("rw", true);
                    break;
                }
            }
        }
        Ok(())
    }
    fn texture(&self, e: &mut Binding, name: &str, ty: &str) -> Result<()> {
        let res = self.res;
        let sampler = name.ends_with("Smplr");
        let buffer = ty.contains("texture_buffer");
        let array = ty.starts_with("array<");
        let h = Handle::parse(name.strip_suffix("Smplr").unwrap_or(name))?;
        if !array
            && let Some((tex, samp)) = h.as_ref().and_then(Handle::raw_id)
            && (ty == "sampler" || tex.is_some())
        {
            let (own, other) = if ty == "sampler" {
                e.classify("samp_ubo");
                (samp, tex)
            } else {
                e.classify(if buffer { "tbuf_ubo" } else { "tex_ubo" });
                (tex.context("No texture bank")?, Some(samp))
            };
            e.uniform(own);
            if ty == "sampler" {
                e.set("raw_id", true);
            }
            if let Some((r, off)) = other {
                e.set("sreg", r);
                e.set("soff", off);
            }
            if ty != "sampler" {
                e.set("raw_id", true);
            }
            if e.kind == "tbuf_ubo" {
                e.image_bias(name, res)?;
            }
        } else if let Some((tex, samp)) = h.as_ref().and_then(Handle::ubo) {
            let other = match samp {
                Sampler::Uniform(s) if s != tex => Some(s),
                _ => None,
            };
            if sampler {
                match samp {
                    Sampler::Driver(off) => {
                        e.classify("samp_ubo");
                        e.uniform(tex);
                        e.other((SREG_C2, off));
                    }
                    Sampler::Constant(id) => {
                        e.classify("samp_id");
                        e.set("reg", id);
                    }
                    Sampler::Uniform(p) => {
                        e.classify("samp_ubo");
                        e.uniform(p);
                        if other.is_some() {
                            e.other(tex);
                        }
                    }
                }
            } else {
                e.classify(if buffer { "tbuf_ubo" } else { "tex_ubo" });
                e.uniform(tex);
                if let Some(p) = other {
                    e.other(p);
                }
                if buffer && !array {
                    e.image_bias(name, res)?;
                }
            }
        } else if let Some(img) = h.as_ref().and_then(Handle::ubo_image) {
            e.classify("img_ubo");
            e.uniform(img);
        } else if let Some(off) = h.as_ref().and_then(Handle::push_image) {
            e.classify("img_push");
            e.set("off", off);
        } else if let Some(kind) = c2_slots(name, ty, res) {
            e.classify(kind);
            if kind == "tex_c2d" && buffer {
                e.image_bias(name, res)?;
            }
        } else if let Some((off, other)) = h.as_ref().and_then(|x| x.c2_array(ty)) {
            e.classify(if sampler { "samp_c2a" } else { "tex_c2a" });
            e.set("off", off);
            if let Some(soff) = other {
                e.set("soff", soff);
            }
            if !sampler && buffer {
                e.image_bias(name, res)?;
            }
        } else if let Some(h) = h {
            let (tex, samp, t) = h.slots();
            let in_sampler_table = tex.is_none() && samp.is_some_and(|s| s < C2_SEP_SLOTS);
            if sampler {
                if t == 3 {
                    e.classify("samp_id");
                    e.set("reg", h.second());
                } else if t != 0 || in_sampler_table {
                    e.classify("samp");
                    e.set("reg", samp);
                } else {
                    e.classify("samp_tex");
                    e.set("reg", tex);
                }
            } else if in_sampler_table
                && t == 0
                && (ty.starts_with("texture") || ty.starts_with("depth"))
            {
                e.classify("tex_c2a");
                e.set("off", C2_SAMP + C2_ROW * samp.context("Missing sampler")?);
            } else {
                e.classify(if h.image {
                    "img"
                } else if buffer {
                    "tbuf"
                } else {
                    "tex"
                });
                e.set("reg", tex);
                if e.kind == "img" && self.has_word(&format!("{name}.atomic_")) {
                    e.set("atomic", true);
                }
                if matches!(e.kind, "img" | "tbuf") {
                    e.image_bias(name, res)?;
                }
                if e.kind == "tex" && rows(res, "fetch1d").iter().any(|t| t.as_u64() == tex) {
                    e.set("fetch1d", true);
                    if self.has_word(&format!("{name}.get_width(")) {
                        e.set("fetch1d_size", true);
                    }
                }
            }
        } else {
            ensure!(!sampler, "Invalid sampler name {name}");
            e.classify("?");
        }
        if matches!(e.kind, "img_ubo" | "img_push") {
            e.image_bias(name, res)?;
            if self.has_word(&format!("{name}.atomic_")) {
                e.set("atomic", true);
            }
        }
        e.row(name, res)
    }
}

fn boundary(text: &str, at: usize) -> bool {
    text[..at]
        .chars()
        .next_back()
        .is_none_or(|c| c != '_' && !c.is_alphanumeric())
}

fn reflect(req: &Value) -> Result<Value> {
    let key = req["key"].as_str().context("Missing shader key")?;
    let msl = req["msl"].as_str().context("Missing MSL source")?;
    let res = &req["res"];
    let mut buffers: Vec<_> = rows(res, "sbufs").iter().collect();
    buffers.sort_by_key(|b| b["binding"].as_i64());
    let set = Set {
        msl,
        res,
        key,
        base: req["base"].as_u64(),
        compute: req["compute"] == true,
        buffers,
    };
    let Some(body) = pattern!(r"(?s)struct spvDescriptorSetBuffer0\s*\{(.*?)\};").captures(msl)
    else {
        return Ok(json!([]));
    };
    let source = &body[1];
    let members: Vec<_> =
        pattern!(r"(?m)^\s*(.+?)\s+(\w+)\s*\[\[id\(([0-9]+)\)(?:\s*,\s*\w+\([0-9]+\))*\]\];")
            .captures_iter(source)
            .collect();
    ensure!(
        members.len() == source.matches("[[id(").count(),
        "{key}: an argument buffer member the reflection cannot read"
    );
    let mut out = Vec::with_capacity(members.len());
    let mut twins = 0;
    let mut bounded = false;
    let mut lengths = false;
    for c in members {
        let ty = c[1].trim();
        let mut nm = &c[2];
        let mut e = Binding::new(nm, ty, number(&c[3])?);
        if ty == "sampler"
            && let Some(n) = nm.strip_suffix(BORDER_TWIN)
            && n.ends_with("Smplr")
        {
            nm = n;
            e.set("border_bit", twins);
            twins += 1;
        }
        if nm == BORDER_MEMBER {
            e.classify("border");
        } else if let Some(r) = req["helpers"][nm].as_u64() {
            e.classify("geometry");
            e.set("reg", r);
        } else if let Some(el) = set.pool_element(nm, ty) {
            set.pool(&mut e, nm, el)?;
        } else if nm == TEX_QUERY_MEMBER {
            e.classify("tex_query");
        } else if let Some(n) = nm.strip_prefix(TEX_META_PREFIX)
            && !n.is_empty()
            && n.bytes().all(|b| b.is_ascii_digit())
        {
            e.classify("tex_meta");
            e.set("reg", number(n)?);
        } else if nm == "support_buffer" {
            e.classify("support");
        } else if let Some(m) = pattern!(r"^[a-z]+_(c|s|as_)([0-9]+)$").captures(nm) {
            let n = number(&m[2])?;
            match &m[1] {
                "c" => {
                    set.constant(&mut e, n)?;
                    lengths |= e.kind == "sblen";
                }
                "s" => {
                    bounded |= set.storage(&mut e, nm, n)?;
                }
                _ => {
                    e.classify("as_slot");
                    e.set("reg", n);
                }
            }
        } else {
            set.texture(&mut e, nm, ty)?;
        }
        out.push(e.pairs);
    }
    ensure!(
        !bounded || lengths,
        "{key}: bounded storage buffers without their length table"
    );
    Ok(serde_json::to_value(out)?)
}

pub(crate) fn run(action: &str, req: &Value) -> Result<Value> {
    let name = req["name"].as_str().unwrap_or_default();
    let ty = req["ty"].as_str().unwrap_or_default();
    let res = &req["res"];
    match action {
        "verify" => verify(&req["abi"]),
        "reflect" => reflect(req),
        "sites" => sites(req["base"].as_u64(), res),
        "bias" => Ok(json!(bias(name, res)?)),
        "entries" => Ok(json!(entries(res)?)),
        "slots" => Ok(json!(c2_slots(name, ty, res))),
        _ => {
            let Some(h) = Handle::parse(name)? else {
                return Ok(Value::Null);
            };
            Ok(match action {
                "texture" => json!(h.slots()),
                "constant" => json!((!h.image && h.kind() == 3).then(|| h.second())),
                "image" => json!(h.ubo_image()),
                "push" => json!(h.push_image()),
                "array" => json!(h.c2_array(ty)),
                "raw" => json!(h.raw_id()),
                "uniform" => match h.ubo() {
                    Some((t, s)) => json!([
                        t,
                        match s {
                            Sampler::Driver(n) => json!(["c2", n]),
                            Sampler::Constant(n) => json!(["id", n]),
                            Sampler::Uniform(p) => json!(p),
                        }
                    ]),
                    None => Value::Null,
                },
                _ => bail!("Unsupported resource action {action}"),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_banks_and_offsets() -> Result<()> {
        for i in 0u64..=255 {
            let a = (i % 14) + 3;
            let b = (i % 11) + 3;
            let x = i * 61;
            let y = (i * 43) ^ 0x3fff;
            let handle = x | (y << 14) | (2 << 28);
            let slots = a | ((b + 1) << 16);
            let h = Handle::parse(&format!("fp_t_cb{slots}_{handle:X}"))?.unwrap();
            assert_eq!(h.raw_id(), Some((Some((a - 3, x * 4)), (b - 3, y * 4))));
            assert!(h.ubo().is_none());
        }
        Ok(())
    }

    #[test]
    fn invalid_descriptor_and_slots_are_rejected() {
        for msl in ["x [[id(1)]];", "device uint* cp_s0 [[id(0)]];"] {
            let request = json!({"key":"fixture","msl":format!("struct spvDescriptorSetBuffer0 {{ {msl} \n}};"), "res":{"sbufs":[{"flags":2,"binding":0,"cb_slot":0,"cb_offset":0,"slot":32}]}});
            assert!(reflect(&request).is_err());
        }
    }
}
