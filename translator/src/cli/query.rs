// SPDX-License-Identifier: MIT
//! Per-pass resource answers adapted from nxnative dmsh_xlate/Program.cs
//! (Copyright (c) 2026 nxnative contributors) and Ryujinx TextureFormat
//! and SamplerType (Copyright (c) Ryujinx Team and Contributors).

use crate::job::{
    self, ARRAY, IMAGE, IMAGE_END, MASK, METADATA, MULTISAMPLE, Query, SEPARATE_SLOT, TEXTURE,
    TEXTURE_2D,
};
use anyhow::{Context as _, Result, bail};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

const DEFAULT_FORMAT: i32 = 25;
const FORMATS: [&str; 40] = [
    "Unknown",
    "R8Unorm",
    "R8Snorm",
    "R8Uint",
    "R8Sint",
    "R16Float",
    "R16Unorm",
    "R16Snorm",
    "R16Uint",
    "R16Sint",
    "R32Float",
    "R32Uint",
    "R32Sint",
    "R8G8Unorm",
    "R8G8Snorm",
    "R8G8Uint",
    "R8G8Sint",
    "R16G16Float",
    "R16G16Unorm",
    "R16G16Snorm",
    "R16G16Uint",
    "R16G16Sint",
    "R32G32Float",
    "R32G32Uint",
    "R32G32Sint",
    "R8G8B8A8Unorm",
    "R8G8B8A8Snorm",
    "R8G8B8A8Uint",
    "R8G8B8A8Sint",
    "R16G16B16A16Float",
    "R16G16B16A16Unorm",
    "R16G16B16A16Snorm",
    "R16G16B16A16Uint",
    "R16G16B16A16Sint",
    "R32G32B32A32Float",
    "R32G32B32A32Uint",
    "R32G32B32A32Sint",
    "R10G10B10A2Unorm",
    "R10G10B10A2Uint",
    "R11G11B10Float",
];

pub(crate) fn format_name(format: i32) -> String {
    FORMATS
        .get(format as usize)
        .map_or_else(|| format.to_string(), |name| (*name).to_owned())
}

fn parse_format(name: &str) -> Option<i32> {
    // Enum.TryParse also accepts signed decimal text and a comma-separated
    // list of symbolic values (bitwise OR), ignoring surrounding whitespace.
    name.trim().parse().ok().or_else(|| {
        name.split(',').try_fold(0, |bits, name| {
            FORMATS
                .iter()
                .position(|s| s.eq_ignore_ascii_case(name.trim()))
                .map(|index| bits | index as i32)
        })
    })
}

fn sampler_type(name: &str) -> i32 {
    match name {
        "1d" => 1,
        "1darray" => 1 | ARRAY,
        "buffer" => 2,
        "2darray" => TEXTURE_2D | ARRAY,
        "2dms" => TEXTURE_2D | MULTISAMPLE,
        "2dmsarray" => TEXTURE_2D | MULTISAMPLE | ARRAY,
        "3d" => 4,
        "cube" => 5,
        "cubearray" => 5 | ARRAY,
        _ => TEXTURE_2D,
    }
}

fn sampler_name(ty: i32) -> String {
    let mut name = match ty & MASK {
        0 => "None",
        1 => "Texture1D",
        2 => "TextureBuffer",
        TEXTURE_2D => "Texture2D",
        4 => "Texture3D",
        5 => "TextureCube",
        _ => return ty.to_string(),
    }
    .to_owned();
    if ty & ARRAY != 0 {
        name.push_str(", Array");
    }
    if ty & MULTISAMPLE != 0 {
        name.push_str(", Multisample");
    }
    name
}

fn descriptor_offset(job: &Value) -> Option<i32> {
    job["rt"]["descriptor_offset"].as_i64().map(|n| n as i32)
}

fn answer(job: &Value, tex: Option<usize>, img: Option<usize>) -> Result<Option<&str>> {
    for (table, slot) in [("tex", tex), ("img", img)] {
        let (Some(entries), Some(slot)) = (job[table].as_object(), slot) else {
            continue;
        };
        let Some(entry) = entries.get(&slot.to_string()) else {
            continue;
        };
        let ty = if entry.is_object() {
            &entry["type"]
        } else {
            entry
        };
        if !ty.is_null() {
            return super::input::string(ty).map(Some);
        }
    }
    Ok(None)
}

fn slots(job: &Value, handle: i32, bank: i32) -> (Option<usize>, Option<usize>) {
    let offset = descriptor_offset(job);
    (
        job::slot(handle, bank, false, offset),
        job::slot(handle, bank, true, offset),
    )
}

/// A fresh translation reuses only inferred answers. Guesses, metadata
/// requests and wrapped fetches belong to exactly one pass.
#[derive(Clone, Debug, Default)]
pub(crate) struct Answers {
    images: BTreeMap<usize, i32>,
    textures: BTreeMap<usize, i32>,
    metadata: BTreeSet<usize>,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Queries {
    answers: Answers,
    guessed_images: bool,
    guessed_handles: BTreeSet<i32>,
    queried_slots: BTreeSet<usize>,
    pub(super) fetch_1d: BTreeSet<usize>,
}

impl Queries {
    pub(super) fn new(answers: Answers) -> Self {
        Self {
            answers,
            ..Self::default()
        }
    }

    pub(super) fn metadata_slot(
        &mut self,
        job: &Value,
        notes: &mut Vec<String>,
        handle: i32,
        bank: i32,
    ) -> Result<i32> {
        if !job["rt"].is_null() {
            return Ok(-1);
        }
        let (tex, img) = slots(job, handle, bank);
        let Some(slot) = tex else { return Ok(-1) };
        if (IMAGE_END..SEPARATE_SLOT).contains(&slot) || answer(job, tex, img)?.is_some() {
            return Ok(-1);
        }
        if self.answers.metadata.contains(&slot) {
            notes.push(format!("texture handle {handle:X} is slot {slot}: query lowered to per-slot descriptor metadata (nvn_texq_{slot})"));
            return Ok(slot as i32);
        }
        if self.answers.metadata.is_empty() {
            self.queried_slots.insert(slot);
        }
        Ok(-1)
    }

    pub(super) fn sampler_type(
        &mut self,
        job: &Value,
        notes: &mut Vec<String>,
        handle: i32,
        bank: i32,
    ) -> Result<i32> {
        let (tex, img) = slots(job, handle, bank);
        if let Some(name) = answer(job, tex, img)? {
            return Ok(sampler_type(name));
        }
        if let Some(slot) = img {
            if let Some(&ty) = self.answers.images.get(&slot) {
                notes.push(format!("texture handle {handle:X} is image slot {slot}: type {} from the shader's image instructions",sampler_name(ty)));
                return Ok(ty);
            }
            self.guessed_images = true;
        } else if let Some(slot) = tex {
            if let Some(&ty) = self.answers.textures.get(&slot) {
                notes.push(format!("texture handle {handle:X} is texture slot {slot}: type {} from the shader's other instructions",sampler_name(ty)));
                return Ok(ty);
            }
            self.guessed_handles.insert(handle);
        }
        let slot = tex.map_or(-1, |s| s as i32);
        notes.push(format!("texture handle {handle:X} (constant buffer {bank}, slot {slot}) has no type in the answer table, using 2D"));
        Ok(TEXTURE_2D)
    }

    pub(super) fn texture_format(
        job: &Value,
        notes: &mut Vec<String>,
        handle: i32,
        bank: i32,
    ) -> Result<i32> {
        let slot = job::slot(handle, bank, true, descriptor_offset(job));
        let name = slot
            .map(|s| &job["img"][s.to_string()]["fmt"])
            .filter(|value| !value.is_null())
            .map(super::input::string)
            .transpose()?;
        if let Some(format) = name.and_then(parse_format) {
            return Ok(format);
        }
        if !job["rt"].is_null() {
            bail!(
                "InvalidOperationException: RT image handle {handle:X} in bank {bank} has no verified format answer"
            );
        }
        if name.is_none() {
            let slot = slot.map_or(-1, |s| s as i32);
            notes.push(format!("image handle {handle:X} slot {slot} has no format in the answer table, using R8G8B8A8Unorm"));
        }
        Ok(DEFAULT_FORMAT)
    }

    pub(super) fn record_fetch(&mut self, job: &Value, handle: i32) {
        if let Some(slot) = job::slot(handle, -1, false, descriptor_offset(job)) {
            self.fetch_1d.insert(slot);
        }
    }

    /// Use the shader's accurate non-query resource types to resolve TXQ.
    /// Only requests without an unambiguous type need descriptor metadata.
    pub(super) fn resolve(
        &self,
        job: &Value,
        observations: impl Iterator<Item = Query>,
    ) -> Result<Option<Answers>> {
        let rt = descriptor_offset(job);
        if self.queried_slots.is_empty()
            && self.guessed_handles.is_empty()
            && !(self.guessed_images && rt.is_some())
        {
            return Ok(None);
        }
        let requests = self.queried_slots.iter().map(|&s| Query {
            kind: METADATA,
            value: s as i32,
            ..Query::default()
        });
        let guesses = self.guessed_handles.iter().map(|&value| Query {
            kind: job::GUESS,
            value,
            ..Query::default()
        });
        let mut rows: Vec<_> = observations.chain(requests).chain(guesses).collect();
        let n = job::resolve(&mut rows, rt, self.guessed_images)
            .context("Invalid resource query batch")?;
        if n == 0 {
            return Ok(None);
        }
        let mut answers = Answers::default();
        for row in &rows[..n] {
            let slot = row.value as usize;
            match row.kind {
                IMAGE => {
                    answers.images.insert(slot, row.ty);
                }
                TEXTURE => {
                    answers.textures.insert(slot, row.ty);
                }
                METADATA => {
                    answers.metadata.insert(slot);
                }
                _ => bail!("Invalid resource query result"),
            }
        }
        Ok(Some(answers))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn handle(index: i32, sampler: i32) -> i32 {
        let tex = (0x168 + 8 * (index % 128)) / 4;
        let samp = (0x568 + 8 * ((index + sampler) % 128)) / 4;
        1 << 28 | (samp << 14) | tex
    }

    #[test]
    fn split_handles_resolve_once_per_slot_and_skip_unreliable_samples() {
        let job = json!({"tex":{},"img":{}});
        for index in 0..256 {
            let h = handle(index, 0);
            let slot = 128 + index % 128;
            let (ty, name) = [
                (259, "Texture2D, Array"),
                (4, "Texture3D"),
                (5, "TextureCube"),
            ][index as usize % 3];
            let mut queries = Queries::default();
            let mut notes = Vec::new();
            assert_eq!(
                queries.metadata_slot(&job, &mut notes, h, 0x30002).unwrap(),
                -1
            );
            assert_eq!(
                queries.sampler_type(&job, &mut notes, h, 0x30002).unwrap(),
                3
            );
            queries.record_fetch(&job, h);
            queries.record_fetch(&job, h);
            assert_eq!(
                queries.fetch_1d.iter().copied().collect::<Vec<_>>(),
                [slot as usize]
            );
            let sample = Query {
                kind: TEXTURE,
                value: handle(index, 1),
                bank: 0x30002,
                ty,
                length: 1,
                accurate: 1,
            };
            for conflict in [false, true] {
                let observations = [
                    sample,
                    Query {
                        ty: 1,
                        value: handle(index, 2),
                        accurate: i32::from(conflict),
                        ..sample
                    },
                    Query {
                        ty: 1,
                        length: 128,
                        ..sample
                    },
                    Query {
                        ty: 1,
                        bank: 3,
                        ..sample
                    },
                ];
                let answers = queries
                    .resolve(&job, observations.into_iter())
                    .unwrap()
                    .unwrap();
                let mut retry = Queries::new(answers);
                assert!(retry.fetch_1d.is_empty());
                notes.clear();
                let meta = retry.metadata_slot(&job, &mut notes, h, 0x30002).unwrap();
                if conflict {
                    assert_eq!(meta, slot);
                    assert_eq!(
                        notes,
                        [format!(
                            "texture handle {h:X} is slot {slot}: query lowered to per-slot descriptor metadata (nvn_texq_{slot})"
                        )]
                    );
                } else {
                    assert_eq!(meta, -1);
                    assert_eq!(
                        retry.sampler_type(&job, &mut notes, h, 0x30002).unwrap(),
                        ty
                    );
                    assert_eq!(
                        notes,
                        [format!(
                            "texture handle {h:X} is texture slot {slot}: type {name} from the shader's other instructions"
                        )]
                    );
                }
            }
        }
    }

    #[test]
    fn explicit_answers_override_inference_for_normal_and_ray_banks() {
        let types = [
            ("1d", 1),
            ("1darray", 257),
            ("buffer", 2),
            ("2d", 3),
            ("2darray", 259),
            ("2dms", 515),
            ("2dmsarray", 771),
            ("3d", 4),
            ("cube", 5),
            ("cubearray", 261),
        ];
        for n in 0..512 {
            let index = n % 8;
            let (name, ty) = types[n as usize % types.len()];
            let fmt = n % 40;
            let mut job = json!({"img": {index.to_string(): {"type":name,"fmt":format_name(fmt).to_ascii_lowercase()}}});
            let rt = n % 3 == 0;
            let offset = if rt {
                job["rt"] = json!({"descriptor_offset":n*16});
                n * 16 + 0x430
            } else {
                0
            };
            let handle = (offset + 0x120 + 8 * index) / 4;
            let bank = if rt { 3 } else { 2 };
            let mut queries = Queries::default();
            let mut notes = Vec::new();
            assert_eq!(
                queries
                    .sampler_type(&job, &mut notes, handle, bank)
                    .unwrap(),
                ty
            );
            assert_eq!(
                queries
                    .metadata_slot(&job, &mut notes, handle, bank)
                    .unwrap(),
                -1
            );
            assert_eq!(
                Queries::texture_format(&job, &mut notes, handle, bank).unwrap(),
                fmt
            );
            assert!(queries.resolve(&job, std::iter::empty()).unwrap().is_none());
            assert!(notes.is_empty());
            job["tex"] = json!({(index+32).to_string():"cube"});
            assert_eq!(
                queries
                    .sampler_type(&job, &mut notes, handle, bank)
                    .unwrap(),
                5
            );
            job["img"] = json!({});
            let answer = Queries::texture_format(&job, &mut notes, handle, bank);
            if rt {
                assert!(
                    answer
                        .unwrap_err()
                        .to_string()
                        .contains("no verified format")
                );
            } else {
                assert_eq!(answer.unwrap(), 25);
                assert_eq!(
                    notes,
                    [format!(
                        "image handle {handle:X} slot {index} has no format in the answer table, using R8G8B8A8Unorm"
                    )]
                );
            }
        }
    }

    #[test]
    fn guessed_ray_images_retry_without_descriptor_metadata() {
        for n in 0..256 {
            let job = json!({"rt":{"descriptor_offset":n*16}});
            let slot = n % 8;
            let handle = (n * 16 + 0x550 + slot * 8) / 4;
            let mut notes = Vec::new();
            let mut queries = Queries::default();
            assert_eq!(
                queries.metadata_slot(&job, &mut notes, handle, 3).unwrap(),
                -1
            );
            assert_eq!(
                queries.sampler_type(&job, &mut notes, handle, 3).unwrap(),
                3
            );
            let observed = Query {
                kind: IMAGE,
                value: handle,
                bank: 3,
                ty: 4,
                length: 1,
                accurate: 0,
            };
            let answers = queries
                .resolve(&job, std::iter::once(observed))
                .unwrap()
                .unwrap();
            let mut retry = Queries::new(answers);
            notes.clear();
            assert_eq!(retry.sampler_type(&job, &mut notes, handle, 3).unwrap(), 4);
            assert_eq!(
                notes,
                [format!(
                    "texture handle {handle:X} is image slot {slot}: type Texture3D from the shader's image instructions"
                )]
            );
        }
    }
}
