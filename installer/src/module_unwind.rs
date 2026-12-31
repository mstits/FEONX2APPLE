//! Keep the public Python helpers used by code inspection tools. A rewriter
//! working on one module can request all three views in a single operation.
use anyhow::{Context, Result, ensure};

fn replace(script: &mut String, old: &str, new: &str) -> Result<()> {
    ensure!(
        script.matches(old).count() == 1,
        "Missing or duplicate unwind hook {old:?}"
    );
    *script = script.replacen(old, new, 1);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    // The layout pass still uses _uleb when it relocates a module.
    let first = script.find("def _read(").context("Missing unwind reader")?;
    let end = script.find("def _uleb(").context("Missing ULEB decoder")?;
    ensure!(first < end, "Unexpected unwind reader order");
    script.replace_range(first..end, "");
    let first = script
        .find("def _cie_encodings(")
        .context("Missing CIE decoder")?;
    let end = script
        .find("def data_blocks(")
        .context("Missing data block scanner")?;
    ensure!(first < end, "Unexpected unwind scanner order");
    script.replace_range(
        first..end,
        r#"def _feo_unwind(img, mode='all'):
    # Preserve the module header assertion and avoid a process for absent metadata.
    start, end = eh_frame_hdr(img)
    if start == end == struct.unpack_from('<I', img, 4)[0]: return [], [], {}
    result = subprocess.run([_FEO_PACK, 'module-unwind', mode, str(len(img))],
                            input=memoryview(img), capture_output=True)
    if result.returncode:
        raise ValueError(result.stderr.decode('utf-8', 'replace').strip().removeprefix('Error: '))
    data = memoryview(result.stdout)
    entries, spans, calls = struct.unpack_from('<QQQ', data)
    first, second = 24 + entries * 16, 24 + (entries + spans) * 16
    if second + calls * 24 != len(data): raise ValueError('Incomplete unwind result')
    pads = {}
    for pad, lo, hi in struct.iter_unpack('<qqq', data[second:]):
        pads.setdefault(pad, []).append((lo, hi))
    return (list(struct.iter_unpack('<qq', data[24:first])),
            list(struct.iter_unpack('<qq', data[first:second])), pads)


def fde_table(img):
    return _feo_unwind(img, 'table')[0]


def fde_ranges(img):
    return _feo_unwind(img, 'ranges')[1]


def landing_pads(img):
    return _feo_unwind(img, 'pads')[2]


"#,
    );
    replace(
        script,
        "def data_blocks(img, text_end, md):",
        "def data_blocks(img, text_end, md, *, ranges=None):",
    )?;
    replace(
        script,
        "    for s, e in fde_ranges(img):",
        "    for s, e in (fde_ranges(img) if ranges is None else ranges):",
    )
}

pub(crate) fn adapt_rewriter(script: &mut String) -> Result<()> {
    replace(
        script,
        "starts = sorted({pc for pc, _ in nso_code.fde_table(IMG) if pc < TEXT_END})",
        "_feo_table, _feo_ranges, _feo_pads = nso_code._feo_unwind(IMG)\nstarts = sorted({pc for pc, _ in _feo_table if pc < TEXT_END})\ndel _feo_table",
    )?;
    replace(
        script,
        "DATA_BLOCKS = nso_code.data_blocks(IMG, TEXT_END, md)",
        "DATA_BLOCKS = nso_code.data_blocks(IMG, TEXT_END, md, ranges=_feo_ranges)",
    )?;
    replace(
        script,
        "solved, entries_in, pad_starts, pads_at = {}, {}, [], {}",
        "solved, entries_in, pad_starts, pads_at = {}, {}, [], _feo_pads\ndel _feo_pads",
    )?;
    replace(
        script,
        "pads_at.update(nso_code.landing_pads(IMG)); pad_starts = sorted(pads_at)",
        "pad_starts = sorted(pads_at)",
    )?;
    replace(
        script,
        "function_ends = dict(nso_code.fde_ranges(IMG))",
        "function_ends = dict(_feo_ranges)\ndel _feo_ranges",
    )
}
