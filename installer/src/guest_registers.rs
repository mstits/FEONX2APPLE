//! Send code ranges to the Rust register scanner, keeping the original module
//! image and the independent spin-region workers in the pinned rewriter.
use anyhow::{Context, Result, ensure};

const SCAN: &str = r#"def _feo_guest_registers(ranges):
    pieces = [(lo, hi) for lo, hi in ranges if lo < hi]
    if not pieces: return set(), {}, {}
    image = memoryview(IMG)
    if any(lo < 0 or hi > len(image) for lo, hi in pieces):
        raise ValueError('Invalid guest code range')
    total = sum(hi - lo for lo, hi in pieces)
    workers = min(WORKERS, 8, (total + (1 << 18) - 1) >> 18)
    with subprocess.Popen([_FEO_PACK, 'guest-registers', Path(capstone._cs._name).resolve()],
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        # The scanner consumes the complete stream before emitting records.
        try:
            proc.stdin.write(struct.pack('<II', workers, len(pieces)))
            for lo, hi in pieces:
                proc.stdin.write(struct.pack('<II', lo, hi))
                proc.stdin.write(image[lo:hi])
        except BrokenPipeError:
            pass
        data, error = proc.communicate()
    if proc.returncode or len(data) % 8:
        raise ValueError(error.decode('utf-8', 'replace').strip() or 'Failed guest register scan')
    names = (None, 'x18', 'svc', 'tpidr_r', 'tpidr_w', 'tpidrro_r', 'cntpct', 'cntvct', 'ctr', 'sp_align')
    reserved, kinds, branches = set(), {}, {}
    for pc, kind, x18, arg in struct.iter_unpack('<IBBH', data):
        if x18: reserved.add(pc)
        if kind == 0: branches.setdefault(pc - arg, []).append(pc)
        else: kinds[pc] = (names[kind], arg if kind == 2 or kind >= 6 else None)
    return reserved, kinds, branches


def x18_words(lo, hi):
    return _feo_guest_registers([(lo, hi)])[0]


"#;

const CLASSIFY: &str = r#"def find_x18_words():
    return _feo_guest_registers(CODE_RANGES)[0]


x18, kinds, spin_cand = _feo_guest_registers(CODE_RANGES)

"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    for (start, end, replacement) in [
        ("md_lite = Cs(", "def in_parallel(", SCAN),
        (
            "def find_x18_words():",
            "# Take the instruction table per function",
            CLASSIFY,
        ),
    ] {
        ensure!(
            script.matches(start).count() == 1,
            "Missing guest-register hook {start}"
        );
        let from = script.find(start).unwrap();
        let to = from
            + script[from..]
                .find(end)
                .context("Missing end of guest-register hook")?;
        script.replace_range(from..to, replacement);
    }
    Ok(())
}
