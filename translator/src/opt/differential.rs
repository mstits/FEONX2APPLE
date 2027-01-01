// SPDX-License-Identifier: MIT
//! Compare synthetic SM86 control flow against the pinned translator. Run
//! both programs on a scalar SPIR-V interpreter restricted to these fixtures,
//! then check the resulting shared-memory writes, independent of result IDs.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    env,
    fmt::Write,
    fs,
    path::Path,
    process::{Command, ExitCode},
};

struct Shader {
    bytes: Vec<u8>,
    table: Vec<u32>,
}

impl Shader {
    fn emit(&mut self, lo: u64, hi: u64, pred: u64) {
        self.bytes.extend((lo | pred << 12).to_le_bytes());
        self.bytes
            .extend((hi | 0x000f_ea00_0000_0000).to_le_bytes());
    }

    fn mov(&mut self, rd: u64, arg: u64) {
        self.emit(0x802 | rd << 16 | arg << 32, 0xf00, 7);
    }

    fn add(&mut self, rd: u64, immediate: i32) {
        let literal = u64::from(immediate as u32) << 32;
        self.emit(0x810 | rd << 16 | rd << 24 | literal, 255 | 63 << 17, 7);
    }

    // P0 = LOP3(source, R1, R2, lut) != 0.
    fn predicate(&mut self, source: u64, lut: u64) {
        self.emit(
            0x212 | 3 << 16 | source << 24 | 1 << 32,
            2 | lut << 8 | 1 << 16 | 7 << 23,
            7,
        );
    }

    fn branch(&mut self, delta: i32) {
        let literal = u64::from((delta * 16) as u32) << 32;
        self.emit(0x947 | literal, if delta < 0 { 0x3ffff } else { 0 }, 7);
    }

    fn store_and_exit(&mut self, word: u64, reg: u64) {
        self.emit(0x388 | 255 << 24 | reg << 32 | (4 * word) << 40, 0xc800, 7);
        self.emit(0x94d, 7 << 23, 7);
    }

    fn fixture(case: usize, i: u64) -> Self {
        let mut s = Self {
            bytes: Vec::new(),
            table: Vec::new(),
        };
        if case != 0 {
            s.emit(0x919, 0x2100, 7); // R0 = local invocation X
        }
        match case {
            0 => {
                // Carry two independent values across a back-edge.
                s.mov(4, i + 2);
                s.mov(5, i * 7);
                s.add(5, i as i32 % 13 + 1);
                s.add(4, -1);
                s.predicate(4, 0xf0);
                s.branch(-4);
                s.store_and_exit(i, 5);
            }
            1 => {
                // The callee reads and overwrites R4. A skipped CALL
                // preserves the original value at the join.
                s.mov(4, i + 5);
                s.predicate(0, 0xf0);
                s.emit(0x944 | 32 << 32, 7 << 23, (i & 1) << 3);
                s.store_and_exit(i, 4);
                s.add(4, i as i32 + 2);
                s.emit(0x950, 7 << 23, 7);
            }
            2 => {
                // Indirect three-way dispatch via an LDC from c[1].
                let base = 4 * (i % 32);
                let mut offsets = [0, 48, 96];
                offsets.rotate_left(i as usize % 3);
                s.table.resize(base as usize / 4, 0);
                s.table.extend(offsets);
                s.emit(0xb82 | 1 << 16 | base << 38 | 1 << 54, 7 << 23, 7);
                s.emit(0x949 | 1 << 24, 7 << 23, 7);
                for n in 0..3 {
                    s.mov(4, 100 * n + i + 9);
                    s.store_and_exit(i, 4);
                }
            }
            3 => {
                // Nested early and late joins for all 256 truth tables.
                s.emit(0x919 | 1 << 16, 0x2200, 7);
                s.emit(0x919 | 2 << 16, 0x2300, 7);
                s.mov(4, 3 * i + 1);
                s.predicate(0, i);
                s.branch(4);
                s.mov(4, i + 2);
                s.predicate(1, 0xf0);
                s.branch(2);
                s.mov(4, i + 3);
                s.add(4, i as i32 + 5);
                s.store_and_exit(i, 4);
            }
            _ => unreachable!(),
        }
        s
    }

    fn job(&self, dir: &Path, case: usize, i: u64) -> Result<Value> {
        let key = format!("flow_{case}_{i}");
        let code = dir.join(format!("{key}.bin"));
        fs::write(&code, &self.bytes)?;
        let mut c1 = String::new();
        for byte in self.table.iter().flat_map(|v| v.to_le_bytes()) {
            write!(&mut c1, "{byte:02X}")?;
        }
        Ok(json!({"key":key,"stage":"cs","arch":"sm86","code":code,
            "local":[16,2,2],"shared":4096,"debug":i%2==1,"c1":c1}))
    }
}

#[derive(Clone, Copy)]
enum Pointer {
    Variable(usize),
    Shared(u32),
    Element(u32),
}

struct Module {
    ops: Vec<Vec<u32>>,
    start: Vec<usize>,
    entry: usize,
    init: Vec<u32>,
    storage: Vec<u32>,
    // Functions, calls, loop headers, selections and conditional transfers.
    shape: [usize; 5],
}

impl Module {
    fn read(file: &Path) -> Result<Self> {
        let bytes = fs::read(file)?;
        let words = bytes
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&v| u32::from_le_bytes(v))
            .collect::<Vec<_>>();
        Self::parse(&words)
    }

    fn parse(words: &[u32]) -> Result<Self> {
        ensure!(words.len() >= 5 && words[0] == 0x0723_0203 && words[3] < 4096);
        let count = words[3] as usize;
        let mut m = Self {
            ops: Vec::new(),
            start: vec![0; count],
            entry: 0,
            init: vec![0; count],
            storage: vec![0; count],
            shape: [0; 5],
        };
        let mut body = &words[5..];
        while let Some(&tag) = body.first() {
            let n = (tag >> 16) as usize;
            ensure!(n > 0 && n <= body.len());
            let row = &body[..n];
            let op = tag & 0xffff;
            if let Some(i) = [54, 57, 246, 247, 250].iter().position(|&kind| kind == op) {
                m.shape[i] += 1;
            }
            match op {
                15 => m.entry = row[2] as usize,
                41 | 42 => m.init[row[2] as usize] = u32::from(op == 41),
                43 => m.init[row[2] as usize] = row[3],
                54 => m.start[row[2] as usize] = m.ops.len() + 1,
                59 => m.storage[row[2] as usize] = row[3],
                248 => m.start[row[1] as usize] = m.ops.len() + 1,
                _ => {}
            }
            m.ops.push(row.to_vec());
            body = &body[n..];
        }
        ensure!(m.entry != 0 && m.shape[0] > 0);
        Ok(m)
    }

    fn execute(&self, tid: [u32; 3], table: &[u32]) -> Result<Vec<(u32, u32)>> {
        let mut values = self.init.clone();
        let mut pointers = (0..values.len()).map(Pointer::Variable).collect::<Vec<_>>();
        let mut writes = Vec::new();
        let mut calls = Vec::new();
        let mut pc = self.start[self.entry];
        for _ in 0..32_768 {
            let row = &self.ops[pc];
            pc += 1;
            let id = |slot: usize| row[slot] as usize;
            let v = |slot: usize| values[id(slot)];
            let op = row[0] & 0xffff;
            match op {
                57 => {
                    calls.push(pc);
                    pc = self.start[id(3)];
                    for &arg in &row[4..] {
                        let param = &self.ops[pc];
                        ensure!(param[0] & 0xffff == 55);
                        pointers[param[2] as usize] = pointers[arg as usize];
                        pc += 1;
                    }
                }
                59 => values[id(2)] = if row.len() > 4 { v(4) } else { 0 },
                61 => {
                    values[id(2)] = match pointers[id(3)] {
                        Pointer::Variable(i) => values[i],
                        Pointer::Element(n) => n,
                        _ => bail!("Unexpected workgroup read"),
                    }
                }
                62 => match pointers[id(1)] {
                    Pointer::Variable(i) => values[i] = v(2),
                    Pointer::Shared(word) => writes.push((word, v(2))),
                    _ => bail!("Unexpected read-only store"),
                },
                65 => {
                    pointers[id(2)] = match self.storage[id(3)] {
                        1 => Pointer::Element(tid[v(4) as usize]),
                        2 => Pointer::Element(table[(4 * v(5) + v(6)) as usize]),
                        4 => Pointer::Shared(v(4)),
                        kind => bail!("Unexpected storage class {kind}"),
                    }
                }
                83 | 124 => values[id(2)] = v(3),
                128 => values[id(2)] = v(3).wrapping_add(v(4)),
                168 => values[id(2)] = u32::from(v(3) == 0),
                169 => values[id(2)] = if v(3) != 0 { v(4) } else { v(5) },
                170 => values[id(2)] = u32::from(v(3) == v(4)),
                171 => values[id(2)] = u32::from(v(3) != v(4)),
                194 => values[id(2)] = v(3).wrapping_shr(v(4)),
                196 => values[id(2)] = v(3).wrapping_shl(v(4)),
                197 => values[id(2)] = v(3) | v(4),
                198 => values[id(2)] = v(3) ^ v(4),
                199 => values[id(2)] = v(3) & v(4),
                200 => values[id(2)] = !v(3),
                246..=248 => {}
                249 => pc = self.start[id(1)],
                250 => pc = self.start[id(if v(1) != 0 { 2 } else { 3 })],
                253 => {
                    if let Some(next) = calls.pop() {
                        pc = next
                    } else {
                        return Ok(writes);
                    }
                }
                _ => bail!("Unexpected synthetic shader instruction {op}"),
            }
        }
        bail!("Synthetic shader did not terminate")
    }
}

/// Execute the integer-only compute test subset with no uniform inputs.
pub(crate) fn execute_test(module: &[u32], lane: [u32; 3]) -> Result<Vec<(u32, u32)>> {
    Module::parse(module)?.execute(lane, &[])
}

/// Independent output formulas for the four guest instruction sequences.
/// In the nested case each truth table bit selects one combination of the
/// corresponding X, Y and Z bits, and any set result bit makes P0 true.
fn result_for(case: usize, i: u32, [x, y, z]: [u32; 3]) -> u32 {
    match case {
        0 => 7 * i + (i + 2) * (i % 13 + 1),
        1 => i + 5 + if (x != 0) ^ (i & 1 != 0) { i + 2 } else { 0 },
        2 => i + 9 + 100 * ((i + x / 4) % 3),
        3 => {
            let predicate = (0..32).any(|bit| {
                let index = ((x >> bit) & 1) * 4 + ((y >> bit) & 1) * 2 + ((z >> bit) & 1);
                i & (1 << index) != 0
            });
            if predicate {
                4 * i + 6
            } else if y != 0 {
                i + 2
            } else {
                2 * i + 8
            }
        }
        _ => unreachable!(),
    }
}

#[test]
#[ignore = "requires DMSH_XLATE_REFERENCE pointing to the pinned translator executable"]
fn control_flow_execution_matches_reference() -> Result<()> {
    let exe = env::var_os("DMSH_XLATE_REFERENCE").context("DMSH_XLATE_REFERENCE")?;
    let tmp = tempfile::tempdir()?;
    let dir = tmp.path();
    let mut jobs = Vec::new();
    for case in 0..4 {
        for i in 0..256 {
            jobs.push(Shader::fixture(case, i).job(dir, case, i)?);
        }
    }
    let batch = dir.join("jobs.json");
    fs::write(&batch, serde_json::to_vec(&jobs)?)?;
    let reference = dir.join("reference");
    let native = dir.join("native");
    let output = Command::new(exe).arg(&batch).arg(&reference).output()?;
    ensure!(
        output.status.success(),
        "Reference translation failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    ensure!(crate::cli::batch(&batch, &native)? == ExitCode::SUCCESS);
    for (n, job) in jobs.iter().enumerate() {
        let key = job["key"].as_str().unwrap();
        let shader = Shader::fixture(n / 256, n as u64 % 256);
        let meta = |path: &Path| -> Result<Value> {
            Ok(serde_json::from_slice(&fs::read(
                path.join(format!("{key}.res.json")),
            )?)?)
        };
        assert_eq!(meta(&reference)?, meta(&native)?, "{key}");
        let name = format!("{key}.spv");
        let expected = Module::read(&reference.join(&name))?;
        let actual = Module::read(&native.join(&name))?;
        let (case, i) = (n / 256, n as u32 % 256);
        let mut shape = expected.shape;
        // Equal incoming constants make the inner selection empty.
        // The reference preserves that block in debug mode.
        if case == 3 && 3 * i + 1 == i + 3 && actual.shape[3] < shape[3] {
            shape[3] -= 1;
            shape[4] -= 1;
        }
        assert_eq!(shape, actual.shape, "{key}");
        for lane in 0..12 {
            let x = if case == 2 { lane % 3 * 4 } else { lane % 3 };
            let tid = [x, (lane / 3) & 1, (lane / 6) & 1];
            let output = expected
                .execute(tid, &shader.table)
                .with_context(|| format!("reference {key}"))?;
            let result = actual
                .execute(tid, &shader.table)
                .with_context(|| format!("native {key}"))?;
            assert_eq!(output, [(i, result_for(case, i, tid))], "{key} {tid:?}");
            assert_eq!(output, result, "{key} {tid:?}");
        }
    }
    Ok(())
}
