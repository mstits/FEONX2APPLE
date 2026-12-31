//! Locate uses of Apple's reserved register in AArch64 guest code. Each worker
//! owns a decoder, while the input stream holds only text outside data blocks.
use anyhow::{Context, Result, ensure};
use libloading::Library;
use std::{
    env,
    ffi::{CStr, c_char, c_int, c_void},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
};

const CHUNK: usize = 256 << 10;
const MAX_WORKERS: usize = 8;

// Capstone 5's cs_insn. Only the operand string is read. The library allocates
// the cache and owns every field, including any backend-specific details.
#[repr(C)]
struct Insn {
    id: u32,
    address: u64,
    size: u16,
    bytes: [u8; 24],
    mnemonic: [c_char; 32],
    operands: [c_char; 160],
    detail: *mut c_void,
}
const _: () = assert!(std::mem::offset_of!(Insn, operands) == 74);

struct Api {
    _library: Library,
    open: unsafe extern "C" fn(c_int, c_int, *mut usize) -> c_int,
    close: unsafe extern "C" fn(*mut usize) -> c_int,
    alloc: unsafe extern "C" fn(usize) -> *mut Insn,
    free: unsafe extern "C" fn(*mut Insn, usize),
    decode: unsafe extern "C" fn(usize, *mut *const u8, *mut usize, *mut u64, *mut Insn) -> bool,
    error: unsafe extern "C" fn(usize) -> c_int,
}

impl Api {
    fn load(wheel: &Path) -> Result<Self> {
        let exe = env::current_exe()?.canonicalize()?;
        ensure!(
            exe.ends_with("dm/mac/feo-pack"),
            "Run the installed guest scanner"
        );
        // Both the installed host and setup's pinned Python environment live
        // directly below the installation root. Never dlopen a user argument.
        let path = exe
            .ancestors()
            .nth(4)
            .context("Missing installation root")?
            .join("python/lib/python3.14/site-packages/capstone/lib/libcapstone.dylib");
        ensure!(
            path == wheel && path.canonicalize()? == path && path.is_file(),
            "Unexpected Capstone installation"
        );
        // SAFETY: the installer supplies capstone 5.0.9 in its private venv.
        // Query the C API version before resolving the version-specific ABI.
        // The library stays loaded until after all scoped workers have joined.
        unsafe {
            let library = Library::new(&path)?;
            let version = library
                .get::<unsafe extern "C" fn(*mut c_int, *mut c_int) -> u32>(b"cs_version\0")?;
            let (mut major, mut minor) = (0, 0);
            version(&mut major, &mut minor);
            ensure!((major, minor) == (5, 0), "Expected Capstone API 5.0");
            Ok(Self {
                open: *library.get(b"cs_open\0")?,
                close: *library.get(b"cs_close\0")?,
                alloc: *library.get(b"cs_malloc\0")?,
                free: *library.get(b"cs_free\0")?,
                decode: *library.get(b"cs_disasm_iter\0")?,
                error: *library.get(b"cs_errno\0")?,
                _library: library,
            })
        }
    }
}

struct Decoder<'a> {
    api: &'a Api,
    handle: usize,
    insn: *mut Insn,
}

impl<'a> Decoder<'a> {
    fn new(api: &'a Api) -> Result<Self> {
        let mut handle = 0;
        // SAFETY: CS_ARCH_ARM64 = 1, CS_MODE_ARM = 0. A successful open
        // initializes the handle; allocate exactly one reusable instruction.
        unsafe {
            ensure!(
                (api.open)(1, 0, &mut handle) == 0,
                "Cannot initialize AArch64 decoder"
            );
            let decoder = Self {
                api,
                handle,
                insn: (api.alloc)(handle),
            };
            ensure!(
                !decoder.insn.is_null(),
                "Cannot allocate Capstone instruction"
            );
            Ok(decoder)
        }
    }

    fn uses_register(&mut self, addr: u32, bytes: &[u8; 4]) -> Result<bool> {
        let mut cursor = bytes.as_ptr();
        let mut pc = u64::from(addr);
        let mut left = bytes.len();
        // SAFETY: each call gets exactly one full AArch64 word, a live cache,
        // and mutable cursor variables that do not alias the input. Invalid
        // instructions are skipped without losing the next word's address.
        unsafe {
            if !(self.api.decode)(self.handle, &mut cursor, &mut left, &mut pc, self.insn) {
                ensure!((self.api.error)(self.handle) == 0, "AArch64 decoder failed");
                return Ok(false);
            }
            // Capstone supplies a NUL-terminated string valid until the next
            // call to cs_disasm_iter on this worker's instruction.
            let text = CStr::from_ptr((&raw const (*self.insn).operands).cast()).to_bytes();
            Ok(names_reserved_register(text))
        }
    }

    fn scan(&mut self, start: u32, data: &[u8]) -> Result<Vec<u8>> {
        let mut hits = Vec::new();
        for (i, bytes) in data.as_chunks::<4>().0.iter().enumerate() {
            let addr = start + (i * 4) as u32;
            let word = u32::from_le_bytes(*bytes);
            let x18 = self.uses_register(addr, bytes)?;
            // A conditional branch can also refer to x18. Keep both records.
            if let Some(delta) = backward_distance(word) {
                record(&mut hits, addr, 0, false, delta);
            }
            if let Some((kind, argument)) = site(word, x18) {
                record(&mut hits, addr, kind, x18, argument);
            }
        }
        Ok(hits)
    }
}

// Each record is <IBBH. The register flag stays independent of the site's
// primary category: e.g. a timer read can also have x18 as its destination.
fn record(out: &mut Vec<u8>, at: u32, tag: u8, x18: bool, arg: u16) {
    out.extend_from_slice(&at.to_le_bytes());
    out.extend_from_slice(&[tag, u8::from(x18)]);
    out.extend_from_slice(&arg.to_le_bytes());
}

fn site(w: u32, x18: bool) -> Option<(u8, u16)> {
    if w & 0xffe0_001f == 0xd400_0001 {
        return Some((2, (w >> 5) as u16)); // SVC
    }
    let reg = (w & 31) as u16;
    let operand = ((w >> 16) & 31) as u16;
    Some(match w & 0xffff_ffe0 {
        0xd53b_d040 => (3, 0),   // TPIDR_EL0 read
        0xd51b_d040 => (4, 0),   // TPIDR_EL0 write
        0xd53b_d060 => (5, 0),   // TPIDRRO_EL0
        0xd53b_e020 => (6, reg), // CNTPCT_EL0
        0xd53b_e040 => (7, reg), // CNTVCT_EL0
        0xd53b_0020 => (8, reg), // CTR_EL0
        _ if w & 0xffe0_ffff == 0xcb20_63ff && operand != 18 => (9, operand),
        _ if x18 => (1, 0),
        _ => return None,
    })
}

// Spin-loop candidates are short backwards direct branches. The immediate is
// signed and scaled by four; retain only distances in the original 512 B window.
fn backward_distance(word: u32) -> Option<u16> {
    let (bits, encoded) = match word >> 24 {
        0x16 | 0x17 => (26, word),
        0x36 | 0x37 | 0xb6 | 0xb7 => (14, word >> 5),
        0x54 if word & 0x10 == 0 => (19, word >> 5),
        0x34 | 0x35 | 0xb4 | 0xb5 => (19, word >> 5),
        _ => return None,
    };
    let distance = ((1u32 << bits) - (encoded & ((1u32 << bits) - 1))) * 4;
    (distance <= 512).then_some(distance as u16)
}

impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        // SAFETY: the decoder uniquely owns the cache and the handle, and
        // Api outlives it. cs_malloc may have failed after cs_open succeeded.
        unsafe {
            if !self.insn.is_null() {
                (self.api.free)(self.insn, 1);
            }
            (self.api.close)(&mut self.handle);
        }
    }
}

// Match complete register tokens. A hexadecimal immediate like #0x18 names
// no register. The disassembler emits ASCII only.
fn names_reserved_register(text: &[u8]) -> bool {
    let word = |b: &u8| b.is_ascii_alphanumeric() || *b == b'_';
    text.windows(3).enumerate().any(|(i, token)| {
        matches!(token, b"x18" | b"w18")
            && (i == 0 || !word(&text[i - 1]))
            && !text.get(i + 3).is_some_and(word)
    })
}

fn number(input: &mut impl Read) -> Result<u32> {
    let mut data = [0; 4];
    input.read_exact(&mut data)?;
    Ok(u32::from_le_bytes(data))
}

struct Ranges<R> {
    input: R,
    count: u32,
    start: u32,
    end: u32,
}

impl<R: Read> Ranges<R> {
    fn read_chunk(&mut self, buf: &mut [u8]) -> Result<Option<(u32, usize)>> {
        if self.start == self.end {
            if self.count == 0 {
                return Ok(None);
            }
            let lo = number(&mut self.input)?;
            let hi = number(&mut self.input)?;
            ensure!(
                self.end <= lo && lo < hi,
                "Invalid or overlapping guest ranges"
            );
            self.count -= 1;
            self.start = lo;
            self.end = hi;
        }
        let start = self.start;
        let n = ((self.end - start) as usize).min(buf.len());
        self.input.read_exact(&mut buf[..n])?;
        self.start += n as u32;
        Ok(Some((start, n)))
    }
}

/// Check the same trusted library and decoder before the driver stages files.
pub(crate) fn probe(wheel: &Path) -> Result<()> {
    let api = Api::load(wheel)?;
    Decoder::new(&api)?;
    Ok(())
}

pub(crate) fn run(args: &[PathBuf]) -> Result<()> {
    let [wheel] = args else {
        anyhow::bail!("Expected installed Capstone path")
    };
    let api = Api::load(wheel)?;
    let mut input = io::BufReader::new(io::stdin());
    let workers = number(&mut input)? as usize;
    ensure!(
        (1..=MAX_WORKERS).contains(&workers),
        "Invalid scan worker count"
    );
    let count = number(&mut input)?;
    let source = Mutex::new(Ranges {
        input,
        count,
        start: 0,
        end: 0,
    });
    type Blocks = Vec<(u32, Vec<u8>)>;
    let scan = || -> Result<Blocks> {
        let mut decoder = Decoder::new(&api)?;
        let mut data = vec![0u8; CHUNK];
        let mut hits = Vec::new();
        loop {
            let next = source
                .lock()
                .map_err(|_| anyhow::anyhow!("Scan interrupted"))?
                .read_chunk(&mut data)?;
            let Some((start, n)) = next else { break };
            let block = decoder.scan(start, &data[..n])?;
            if !block.is_empty() {
                hits.push((start, block));
            }
        }
        Ok(hits)
    };
    // Keep the calling thread busy. A small module needs no extra threads.
    let mut all = thread::scope(|scope| -> Result<Blocks> {
        let mut handles = Vec::new();
        for _ in 1..workers {
            handles.push(thread::Builder::new().spawn_scoped(scope, scan)?);
        }
        let mut groups = scan()?;
        for handle in handles {
            groups.extend(
                handle
                    .join()
                    .map_err(|_| anyhow::anyhow!("Scan worker failed"))??,
            );
        }
        Ok(groups)
    })?;
    let mut input = source
        .into_inner()
        .map_err(|_| anyhow::anyhow!("Scan interrupted"))?
        .input;
    ensure!(input.read(&mut [0])? == 0, "Unexpected guest scan data");
    let mut out = io::stdout().lock();
    // Preserve the ordering of branch lists and site maps across workers.
    all.sort_unstable_by_key(|(start, _)| *start);
    for (_, hits) in all {
        out.write_all(&hits)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boundaries_match_capstone_operand_names() {
        for text in ["w18", "x18, x19", "sp, [x18, #0x18]", "w0, w18, lsl #2"] {
            assert!(names_reserved_register(text.as_bytes()));
        }
        for text in ["#0x18", "x180", "x18_y", "_x18", "v18", ""] {
            assert!(!names_reserved_register(text.as_bytes()));
        }
    }

    #[test]
    fn scan_chunks_keep_addresses_and_reject_overlap() -> Result<()> {
        let bytes = [8_u32, 20, 0, 0, 0, 32, 36, 0, 34, 40]
            .into_iter()
            .flat_map(u32::to_le_bytes)
            .collect::<Vec<_>>();
        let mut source = Ranges {
            input: bytes.as_slice(),
            count: 3,
            start: 0,
            end: 0,
        };
        let mut dst = [0; 8];
        assert_eq!(source.read_chunk(&mut dst)?, Some((8, 8)));
        assert_eq!(source.read_chunk(&mut dst)?, Some((16, 4)));
        assert_eq!(source.read_chunk(&mut dst)?, Some((32, 4)));
        assert!(source.read_chunk(&mut dst).is_err());
        Ok(())
    }
}
