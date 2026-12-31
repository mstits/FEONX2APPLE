//! Preserve the rewriter's original offsets for later reporting. Transfer
//! the mutable text once, before either exclusive-access pass changes it.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = "def exclusive_order_sites(img, ranges):";
    let end = "def odd_sp_frames(img, ranges, md):";
    ensure!(
        script.matches(start).count() == 1 && script.matches(end).count() == 1,
        "Missing ARM64 exclusive access pass"
    );
    let begin = script.find(start).unwrap();
    let stop = begin
        + script[begin..]
            .find(end)
            .context("Invalid exclusive access boundaries")?;
    script.replace_range(
        begin..stop,
        r#"def _feo_guest_order(img, ranges, mode):
    ranges = list(ranges)
    size = min(len(img), max((end for _, end in ranges), default=0) + 3)
    header = struct.pack('<II', len(ranges), size)
    header += b''.join(struct.pack('<II', start, end) for start, end in ranges)
    with subprocess.Popen([_FEO_PACK, 'guest-order', mode], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE) as proc:
        # The packer reads to EOF before returning any edits. Stream
        # directly from the existing image rather than concatenating a
        # second text buffer or multiplexing many small writes.
        try:
            proc.stdin.write(header)
            proc.stdin.write(memoryview(img)[:size])
        except BrokenPipeError: pass
        out, error = proc.communicate()
    if proc.returncode:
        raise ValueError(error.decode('utf-8', 'replace').strip() or 'ARM64 ordering failed')
    n, m = struct.unpack_from('<II', out)
    cut = 8 + n * 8
    if len(out) != cut + m * 16: raise ValueError('Invalid ARM64 ordering response')
    data = memoryview(out)
    return struct.iter_unpack('<II', data[8:cut]), struct.iter_unpack('<4I', data[cut:])


def exclusive_order_sites(img, ranges):
    return [o for o, _ in _feo_guest_order(img, ranges, 'order')[0]]


def exclusive_swap_spill_sites(img, ranges):
    return list(_feo_guest_order(img, ranges, 'spill')[1])


def _feo_apply_order(img, ranges):
    ordered, spills = _feo_guest_order(img, ranges, 'both')
    sites = set()
    for offset, value in ordered:
        sites.add(offset)
        struct.pack_into('<I', img, offset, value)
    if sites: stats['exclusive_ordered'] = len(sites)
    for offset, swap, store, clear in spills:
        struct.pack_into('<4I', img, offset, swap, store, clear, 0xD503201F)
        stat('exclusive_swap_spill')
    return sites


ORDERED = _feo_apply_order(IMG, CODE_RANGES)
"#,
    );
    Ok(())
}
