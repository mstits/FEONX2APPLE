//! Preserve the v1 offline Metal archive identity, independent of library location.
//! The driver supplies Python's compact JSON. Keep its number spelling verbatim,
//! including signed zero, negative exponents and integers larger than u64.
use crate::shader_keys::hex;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use serde_json::value::RawValue;
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeMap,
    fmt::Write,
    io::{self, Read},
    path::PathBuf,
};

type Object<'a> = BTreeMap<String, &'a RawValue>;

#[derive(Deserialize)]
struct Request<'a> {
    #[serde(borrow)]
    configuration: Object<'a>,
    libraries: &'a RawValue,
    template: Option<&'a RawValue>,
    archs: Vec<String>,
    platform: &'a RawValue,
    os_min: &'a RawValue,
    toolchain: &'a RawValue,
}

// Python ensure_ascii escapes DEL and uses UTF-16 surrogate pairs for non-BMP characters.
fn string(out: &mut String, value: &str) -> Result<()> {
    if value
        .bytes()
        .all(|b| (32..=126).contains(&b) && b != b'"' && b != b'\\')
    {
        out.push('"');
        out.push_str(value);
        out.push('"');
        return Ok(());
    }
    for c in serde_json::to_string(value)?.encode_utf16() {
        if c < 127 {
            out.push(c as u8 as char)
        } else {
            write!(out, "\\u{c:04x}")?;
        }
    }
    Ok(())
}

#[derive(Default)]
struct Encoder<'a> {
    out: String,
    // The same eight color attachments occur on every ordinary render descriptor.
    // Reuse only an exact match. A descriptor override changes the archive key.
    attachments: Option<(&'a str, String)>,
}
impl<'a> Encoder<'a> {
    fn object(
        &mut self,
        fields: Object<'a>,
        depth: usize,
        template: Option<&'a RawValue>,
    ) -> Result<()> {
        self.out.push('{');
        for (i, (key, value)) in fields.into_iter().enumerate() {
            if i != 0 {
                self.out.push(',');
            }
            string(&mut self.out, &key)?;
            self.out.push(':');
            if depth == 0 && key == "libraries" {
                self.out.push('[');
                for (j, mut entry) in serde_json::from_str::<Vec<Object>>(value.get())?
                    .into_iter()
                    .enumerate()
                {
                    if j != 0 {
                        self.out.push(',');
                    }
                    let label: String = serde_json::from_str(
                        entry
                            .get("label")
                            .context("Missing Metal library label")?
                            .get(),
                    )?;
                    // Include path even if the input omitted it, in sorted field order.
                    entry.insert("path".into(), RawValue::NULL);
                    self.out.push('{');
                    for (k, (name, v)) in entry.into_iter().enumerate() {
                        if k != 0 {
                            self.out.push(',');
                        }
                        string(&mut self.out, &name)?;
                        self.out.push(':');
                        if name == "path" {
                            string(&mut self.out, &format!("{label}.metallib"))?;
                        } else {
                            self.value(v, depth + 2)?;
                        }
                    }
                    self.out.push('}');
                }
                self.out.push(']');
            } else if depth == 0 && key == "pipeline_descriptors" && template.is_some() {
                self.object(serde_json::from_str(value.get())?, 1, template)?;
            } else if depth == 1
                && key == "render_pipeline_descriptors"
                && let Some(template) = template
            {
                self.out.push('[');
                for (j, mut descriptor) in serde_json::from_str::<Vec<Object>>(value.get())?
                    .into_iter()
                    .enumerate()
                {
                    if j != 0 {
                        self.out.push(',');
                    }
                    ensure!(
                        descriptor
                            .insert("color_attachments".into(), template)
                            .is_none(),
                        "Ambiguous attachment template"
                    );
                    self.object(descriptor, 3, None)?;
                }
                self.out.push(']');
            } else if key == "color_attachments" {
                if let Some((raw, encoded)) = &self.attachments
                    && *raw == value.get()
                {
                    self.out.push_str(encoded);
                    continue;
                }
                let start = self.out.len();
                self.value(value, depth + 1)?;
                if self.attachments.is_none() {
                    self.attachments = Some((value.get(), self.out[start..].into()));
                }
            } else {
                self.value(value, depth + 1)?;
            }
        }
        self.out.push('}');
        Ok(())
    }

    fn value(&mut self, v: &'a RawValue, depth: usize) -> Result<()> {
        ensure!(depth < 128, "Metal descriptor nesting exceeds 128 levels");
        let raw = v.get();
        match raw.as_bytes()[0] {
            b'{' => self.object(serde_json::from_str(raw)?, depth, None)?,
            b'[' => {
                self.out.push('[');
                for (i, item) in serde_json::from_str::<Vec<&RawValue>>(raw)?
                    .into_iter()
                    .enumerate()
                {
                    if i != 0 {
                        self.out.push(',');
                    }
                    self.value(item, depth + 1)?;
                }
                self.out.push(']');
            }
            b'"' => string(&mut self.out, &serde_json::from_str::<String>(raw)?)?,
            _ => self.out.push_str(raw),
        }
        Ok(())
    }
}

pub(super) fn identities(input: &[u8]) -> Result<BTreeMap<String, String>> {
    let req: Request = serde_json::from_slice(input)?;
    ensure!(
        req.configuration.contains_key("libraries"),
        "Missing Metal libraries"
    );
    let mut enc = Encoder::default();
    enc.out.reserve(input.len());
    // Sorted root fields start with arch. Every remaining byte is shared.
    enc.out.push_str(",\"configuration\":");
    enc.object(req.configuration, 0, req.template)?;
    enc.out.push_str(",\"format\":1,\"libraries\":");
    enc.value(req.libraries, 1)?;
    enc.out.push_str(",\"os_min\":");
    enc.value(req.os_min, 1)?;
    enc.out.push_str(",\"platform\":");
    enc.value(req.platform, 1)?;
    enc.out.push_str(",\"toolchain\":");
    enc.value(req.toolchain, 1)?;
    enc.out.push('}');
    let mut result = BTreeMap::new();
    for arch in req.archs {
        let mut prefix = "{\"arch\":".to_owned();
        string(&mut prefix, &arch)?;
        let digest = Sha256::new()
            .chain_update(prefix)
            .chain_update(enc.out.as_bytes())
            .finalize();
        result.insert(arch, hex(&digest));
    }
    Ok(result)
}
pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    ensure!(
        args.is_empty(),
        "pso-identity reads a JSON request on stdin"
    );
    let mut input = Vec::new();
    io::stdin().lock().read_to_end(&mut input)?;
    serde_json::to_writer(io::stdout().lock(), &identities(&input)?)?;
    Ok(())
}
