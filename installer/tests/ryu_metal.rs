//! Synthetic end-to-end compute test. Runs unmodified SPIRV-Cross output on Metal.
#![cfg(target_os = "macos")]
use anyhow::{Context, Result, anyhow, ensure};
use objc2::{
    rc::{Retained, autoreleasepool},
    runtime::ProtocolObject as Obj,
};
use objc2_foundation::NSString;
use objc2_metal::*;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    path::{Path, PathBuf},
    process::Command,
    ptr::NonNull,
    slice,
    time::Instant,
};

#[path = "support/ryu.rs"]
mod ryu;
mod support;
use ryu::{ampere, maxwell};
use support::Harness;

const ROUNDS: usize = 200;
const POISON: u32 = 0xcdcdcdcd;

struct Trial {
    sm86: bool,
    threads: usize,
    prefix: usize,
    shift: u32,
    add: u32,
    clipped: usize,
}

impl Trial {
    fn new(sm86: bool, i: usize) -> Self {
        let threads = 1 + i * 73 % 256;
        let clipped = if i % 4 == 3 {
            1 + (i * 31) % threads
        } else {
            0
        };
        Self {
            sm86,
            threads,
            prefix: 1 + (i * 11) % 37,
            shift: (i % 7) as u32,
            add: 0x1020304 + 15401 * i as u32,
            clipped,
        }
    }

    fn program(&self) -> Vec<u8> {
        let mut code = vec![];
        let (shift, add, off) = (self.shift as u64, self.add as u64, 4 * self.prefix as u64);
        // Store (thread_id << shift) + add at storage[prefix + thread_id].
        if self.sm86 {
            ampere(&mut code, 0x919, 0x2100); // S2R R0, SR_TID.X
            ampere(&mut code, 0x819 | 1 << 16 | 2 << 32, 0xeff); // R1 = R0 << 2
            // Shift the thread ID and add an immediate held in R2.
            ampere(&mut code, 0x819 | 3 << 16 | shift << 32, 0xeff);
            ampere(&mut code, 0x802 | 2 << 16 | add << 32, 0xf00);
            ampere(&mut code, 0x210 | 4 << 16 | 3 << 24 | 2 << 32, 0x7e00ff);
            ampere(&mut code, 0x0000_0400_0004_0ab9, 0xa00); // ULDC.64 UR4, c[0][0x10]
            // STG.E [UR4 + R1 + off], R4.
            ampere(&mut code, 0x986 | 1 << 24 | 4 << 32 | off << 40, 0x08000804);
            ampere(&mut code, 0x94d, 7 << 23);
        } else {
            // Address via IADD.CC / IADD.X with the compute storage descriptor.
            let base = 0x310 / 4;
            maxwell(
                &mut code,
                &[
                    0xf0c8_0000_0007_0000 | (0x21 << 20),
                    0x3848_0000_0007_0001 | (2 << 20),
                    0x4c10_0000_0007_0102 | (1 << 47) | (base << 20),
                    0x4c10_0000_0007_ff03 | (1 << 43) | ((base + 1) << 20),
                    0x3848_0000_0007_0004 | (shift << 20),
                    0x1c00_0000_0007_0404 | (add << 20),
                    0xeedc_2000_0007_0204 | (off << 20),
                ],
            );
        }
        code
    }
}

fn execute(root: &Path, exe: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new(exe)
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("PATH", "/usr/bin:/bin")
        .current_dir(root)
        .args(args)
        .output()?;
    ensure!(
        out.status.success() && out.stderr.is_empty(),
        "{} failed: {}",
        exe.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8(out.stdout)?)
}

fn digest(path: &Path) -> Result<String> {
    Ok(hex(&Sha256::digest(fs::read(path)?)))
}

fn tools(root: &Path) -> Result<(Harness, PathBuf)> {
    let harness = Harness::load(&[
        (".feo-ryu", "dm/gfx/tools/dmsh_xlate_bin/dmsh_xlate"),
        (".feo-ryu-lock", "dm/gfx/tools/dmsh_chain.lock"),
    ])?;
    harness.check_revision()?;
    let path = "spirv_cross_bin/spirv-cross";
    let cross = harness.graphics_tools(true).join(path);
    let cross_sha = digest(&cross)?;
    ensure!(
        cross_sha == digest(&harness.graphics_tools(false).join(path))?,
        "SPIRV-Cross differs from the engine pin"
    );
    for installed in [false, true] {
        let exe = harness.translator(installed);
        let lock = fs::read_to_string(harness.graphics_tools(installed).join("dmsh_chain.lock"))?;
        let sha = digest(&exe)?;
        for (name, expected) in [
            ("dmsh_xlate", &sha[..16]),
            ("spirv-cross", &cross_sha[..16]),
        ] {
            ensure!(
                lock.lines()
                    .any(|line| line.split_once('\t') == Some((name, expected))),
                "Unexpected {name} fingerprint"
            );
        }
        let source = execute(root, &exe, &["--source-sha"])?;
        ensure!(
            lock.lines()
                .any(|line| line.split_once('\t') == Some(("xlate_source", source.trim()))),
            "Unexpected translator source fingerprint"
        );
    }
    Ok((harness, cross))
}

type Device = Obj<dyn MTLDevice>;
type Queue = Obj<dyn MTLCommandQueue>;

fn upload(device: &Device, data: &[u32]) -> Result<Retained<Obj<dyn MTLBuffer>>> {
    let ptr = NonNull::from(data.first().context("Empty upload")?).cast();
    // SAFETY: Metal copies the initialized words synchronously.
    unsafe {
        device.newBufferWithBytes_length_options(
            ptr,
            size_of_val(data),
            MTLResourceOptions::StorageModeShared,
        )
    }
    .context("Buffer allocation failed")
}

fn dispatch(device: &Device, queue: &Queue, trial: &Trial, msl: &str) -> Result<Vec<u32>> {
    ensure!(
        msl.contains("cp_c27 [[id(0)]]")
            && msl.contains("cp_s0 [[id(1)]]")
            && msl.contains("spvDescriptorSet0 [[buffer(0)]]"),
        "Unexpected argument layout"
    );
    let options = MTLCompileOptions::new();
    options.setLanguageVersion(MTLLanguageVersion::Version3_2);
    let lib = device
        .newLibraryWithSource_options_error(&NSString::from_str(msl), Some(&options))
        .map_err(|e| anyhow!("MSL compilation: {e:?}"))?;
    let kernel = lib
        .newFunctionWithName(&NSString::from_str("main0"))
        .context("Missing compute function")?;
    let state = device
        .newComputePipelineStateWithFunction_error(&kernel)
        .map_err(|e| anyhow!("Compute pipeline: {e:?}"))?;
    ensure!(state.maxTotalThreadsPerThreadgroup() >= trial.threads);
    let mut bounds = [0u32; 48 * 4];
    let end = trial.prefix + trial.threads - trial.clipped;
    // c27[0].y is the logical descriptor size in words. The sparse fallback
    // is disabled by its zero length. Backing memory includes both guards.
    bounds[1] = end as u32;
    let sizes = upload(device, &bounds)?;
    let mut expected = vec![POISON; trial.prefix + trial.threads + 17];
    let output = upload(device, &expected)?;
    let args = [sizes.gpuAddress(), output.gpuAddress()].map(|x| [x as u32, (x >> 32) as u32]);
    let arguments = upload(device, args.as_flattened())?;
    let command = queue.commandBuffer().context("No command buffer")?;
    let encoder = command
        .computeCommandEncoder()
        .context("No compute encoder")?;
    encoder.setComputePipelineState(&state);
    encoder.useResource_usage(Obj::from_ref(&*sizes), MTLResourceUsage::Read);
    encoder.useResource_usage(Obj::from_ref(&*output), MTLResourceUsage::Write);
    // SAFETY: Tier 2 descriptor set 0 has exactly two 64-bit buffer addresses.
    // All three resources remain live through GPU completion.
    unsafe { encoder.setBuffer_offset_atIndex(Some(&arguments), 0, 0) };
    let extent = |width| MTLSize {
        width,
        height: 1,
        depth: 1,
    };
    encoder.dispatchThreadgroups_threadsPerThreadgroup(extent(1), extent(trial.threads));
    encoder.endEncoding();
    command.commit();
    command.waitUntilCompleted();
    ensure!(
        command.status() == MTLCommandBufferStatus::Completed,
        "Command failed: {:?}",
        command.error()
    );
    for (tid, result) in expected[trial.prefix..end].iter_mut().enumerate() {
        *result = trial.add + ((tid as u32) << trial.shift);
    }
    // SAFETY: The shared allocation has exactly expected.len() words and is idle.
    let words =
        unsafe { slice::from_raw_parts(output.contents().cast::<u32>().as_ptr(), expected.len()) };
    for (index, (&word, want)) in words.iter().zip(expected).enumerate() {
        ensure!(
            word == want,
            "Word {index} was {word:#x}, expected {want:#x}"
        );
    }
    Ok(words.to_vec())
}

#[test]
#[ignore = "requires installed translation tools, pinned engine and Apple GPU"]
fn translated_compute() -> Result<()> {
    let tmp = tempfile::tempdir()?;
    let root = tmp.path();
    let (harness, cross) = tools(root)?;
    let mut jobs = vec![];
    let mut cases = vec![];
    let mut inputs = HashSet::new();
    for sm86 in [false, true] {
        for i in 0..ROUNDS {
            let trial = Trial::new(sm86, i);
            let key = format!("sm{}_{i:03}", if sm86 { 86 } else { 50 });
            let code = format!("{key}.bin");
            let program = trial.program();
            fs::write(root.join(&code), &program)?;
            ensure!(inputs.insert(program));
            let mut job = json!({
                "key": key, "code": code, "stage": "cs", "local": [trial.threads, 1, 1],
                "attr": {}, "tex": {}, "img": {}, "fout": {}, "debug": true, "reduced": i%2==1
            });
            if sm86 {
                job["arch"] = json!("sm86");
                // NVN2 push block 1 at c[0][0x10] holds the storage descriptor.
                job["nvn2_cs"] = json!([1, 0, 0, 64, 0, 0, 0, 16]);
            }
            jobs.push(job);
            cases.push((trial, key));
        }
    }
    fs::write(root.join("jobs.json"), serde_json::to_vec(&jobs)?)?;
    for (name, installed) in [("installed", true), ("reference", false)] {
        let translator = harness.translator(installed);
        let result = execute(root, &translator, &["jobs.json", name])?;
        ensure!(result.trim() == format!("translated: {} ok, 0 failed", jobs.len()));
        println!("{name} {}", result.trim());
    }
    let device = MTLCreateSystemDefaultDevice().context("No Apple GPU")?;
    let queue = device.newCommandQueue().context("No command queue")?;
    ensure!(device.argumentBuffersSupport() == MTLArgumentBuffersTier::Tier2);
    println!("Device {}", device.name());
    let mut modules = HashSet::new();
    let mut sources = HashSet::new();
    let mut outputs = Sha256::new();
    let mut stores = 0;
    let mut clipped = 0;
    let mut checked = 0;
    let start = Instant::now();
    for (trial, key) in &cases {
        let file = format!("{key}.res.json");
        let bytes = fs::read(root.join("installed").join(&file))?;
        ensure!(
            bytes == fs::read(root.join("reference").join(&file))?,
            "Changed {file}"
        );
        let meta: Value = serde_json::from_slice(&bytes)?;
        ensure!(meta["key"] == *key && meta["stage"] == "cs" && meta["notes"] == json!([]));
        ensure!(meta["sbufs"][0]["slot"] == 0 && meta["cbufs"][0]["slot"] == 27);
        let spv = fs::read(root.join(format!("installed/{key}.spv")))?;
        ensure!(spv.starts_with(&0x0723_0203u32.to_le_bytes()) && modules.insert(spv));
        let translate = |dir: &str| {
            execute(
                root,
                &cross,
                &[
                    &format!("{dir}/{key}.spv"),
                    "--msl",
                    "--msl-version",
                    "30200",
                    "--msl-argument-buffers",
                    "--msl-texture-buffer-native",
                    "--msl-pad-fragment-output",
                ],
            )
        };
        // Compare both dispatches with the CPU oracle, including untouched
        // guard words and lanes clipped by the bounds check.
        let old = translate("reference")?;
        let expected = autoreleasepool(|_| dispatch(&device, &queue, trial, &old))
            .with_context(|| format!("reference {key}"))?;
        let msl = translate("installed")?;
        let actual = autoreleasepool(|_| dispatch(&device, &queue, trial, &msl))
            .with_context(|| key.clone())?;
        ensure!(actual == expected, "GPU outputs differ for {key}");
        ensure!(sources.insert(msl));
        checked += actual.len();
        stores += trial.threads - trial.clipped;
        clipped += trial.clipped;
        for word in &actual {
            outputs.update(word.to_le_bytes());
        }
    }
    println!(
        "{ROUNDS} Maxwell and {ROUNDS} Ampere programs, {} matching GPU output and metadata pairs. \
        {} distinct Metal kernels dispatched, {stores} written words, {clipped} suppressed lanes, \
        {checked} total checked words in {:.3?}",
        modules.len(),
        sources.len(),
        start.elapsed()
    );
    println!("GPU output SHA-256 {}", hex(&outputs.finalize()));
    Ok(())
}

fn hex(data: &[u8]) -> String {
    use std::fmt::Write;
    let mut value = String::new();
    for b in data {
        write!(value, "{b:02x}").unwrap();
    }
    value
}
