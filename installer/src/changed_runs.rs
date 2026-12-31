//! The final module is already on disk. Stream only its original text and
//! the sparse records for copied code, without another whole-image copy.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def changed_runs():")
        .context("Missing changed-word scan")?;
    let end = start
        + script[start..]
            .find("with open(P('obs.tsv'),")
            .context("Missing end of changed-word map")?;
    script.replace_range(start..end, r#"def _feo_changed_runs():
    from array import array
    spans = list(win_spans)
    for group in spin_regions:
        for addr in group['R']:
            node = group['nodes'][addr]
            start = addr - 4 * node.get('pre', 0)
            spans.append((start, start + 4 * len(node['ins'])))
    # Apple silicon stores unsigned ints in little-endian order. A final
    # partial word may have extra bytes from the next segment of IMG.
    extent = min(len(IMG), (TEXT_END + 3) & ~3)
    header = array('I', (TEXT_END, extent, len(ORDERED), len(spans)))
    header.extend(ORDERED)
    header.extend(offset for span in spans for offset in span)
    with subprocess.Popen([_FEO_PACK, 'changed-runs', P('patched.bin'), BUILD_ID], stdin=subprocess.PIPE) as child:
        with child.stdin as stream:
            stream.write(header)
            stream.write(ORIG_TEXT)
        if child.wait(): sys.exit('[RED] cannot create changed-word map')


_feo_changed_runs()
"#);
    Ok(())
}
