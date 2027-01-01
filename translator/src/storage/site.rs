// SPDX-License-Identifier: MIT
//! Apply a compact global-access plan without crossing an ABI boundary.
//! Adapted from Ryujinx.Graphics.Shader GlobalToStorage.UnifiedGmem.cs.
//! Copyright (c) Ryujinx Team and Contributors and Copyright (c) 2026 seedds.

use super::*;

#[derive(Default)]
pub(super) struct Site<'a> {
    pub op: Option<&'a Inst>,
    pub lo: Option<V>,
    pub hi: Option<V>,
    pub dynamic: Option<V>,
    pub header: &'a [V],
    pub invariant: &'a [V],
    pub window: &'a [V],
    pub address: &'a [V],
    pub followers: &'a [V],
    pub request: gmem_lower::Request,
}

impl<'a> Site<'a> {
    pub fn new(mode: i32, binding: i32) -> Self {
        Self {
            request: gmem_lower::Request {
                mode,
                binding,
                mask: -1,
                ..Default::default()
            },
            ..Self::default()
        }
    }

    pub fn operation(mode: i32, binding: i32, op: &'a Inst) -> Self {
        Self {
            op: Some(op),
            ..Self::new(mode, binding)
        }
    }

    pub fn emit<const N: usize>(&self, ctx: &mut Context, out: &mut Vec<Inst>) -> Result<[V; N]> {
        let mut request = self.request;
        if let Some(op) = self.op {
            request.op = op.op;
            request.kind = op.storage;
            request.sources = op.src.len() as i32;
            if !op.dst.is_empty() {
                request.flags |= gmem_lower::RETURNS;
            }
        }
        request.followers = self.followers.len() as i32;
        if self.hi == Some(V::Const(0)) {
            request.flags |= gmem_lower::ZERO_HIGH;
        }
        if self.dynamic.is_some() {
            request.flags |= gmem_lower::DYNAMIC;
        }
        if !self.header.is_empty() {
            request.flags |= gmem_lower::HAS_HEADER;
        }
        if !self.invariant.is_empty() {
            request.flags |= gmem_lower::HAS_INVARIANT;
        }
        if self.lo.is_some() {
            request.flags |= gmem_lower::HAS_OFFSET;
        }
        let mut words = [0i32; 128];
        let n = gmem_lower::lower(request, &mut words)
            .ok_or_else(|| anyhow!("Invalid global memory site {}", request.mode))?;
        let mut slots = [V::Undef; 32];
        ensure!(
            (N..=slots.len()).contains(&(words[0] as usize)),
            "Invalid global memory site result count"
        );
        let mut plan = words[1..n].iter().copied();
        while let Some(code) = plan.next() {
            let dst = plan.next().unwrap();
            let mut src = Vec::with_capacity((code >> 16) as usize);
            for _ in 0..(code >> 16) {
                // Negative slots describe operands in the original function.
                let id = plan.next().unwrap();
                let value = match id {
                    1.. => slots[id as usize - 1],
                    0 => V::Const(plan.next().unwrap()),
                    -1 => self.lo.unwrap(),
                    -2 => self.hi.unwrap(),
                    -3 => self.dynamic.unwrap(),
                    -13..=-4 => self.header[(-4 - id) as usize],
                    -20..=-14 => self.invariant[(-14 - id) as usize],
                    -25..=-21 => self.window[(-21 - id) as usize],
                    -28..=-26 => self.address[(-26 - id) as usize],
                    -31..=-29 => self.followers[(-29 - id) as usize],
                    _ => self.op.unwrap().src[(-32 - id) as usize],
                };
                src.push(value);
            }
            if code & 255 == 0 {
                slots[dst as usize - 1] = src[0];
                continue;
            }
            let dest = match dst {
                -1 => self.op.unwrap().dst.clone(),
                0 => Vec::new(),
                _ => {
                    let value = ctx.local();
                    slots[dst as usize - 1] = value;
                    vec![value]
                }
            };
            let mut op = Inst::new(code & 255, dest, src);
            op.storage = (code >> 8) & 255;
            out.push(op);
        }
        Ok(*slots.first_chunk().unwrap())
    }
}
