//! Adapt the pinned NVN splitter after the Maxwell decoder. Share raw bytes
//! with the archive readers and retain the spool and table headers. The
//! pairing pass sends only metadata, pixel maps and existing pair rows.
use anyhow::{Context, Result, ensure};

pub(crate) fn section(script: &mut String, from: &str, to: &str, text: &str) -> Result<()> {
    ensure!(
        script.matches(from).count() == 1,
        "Missing or ambiguous splitter section {from}"
    );
    let start = script.find(from).context("Missing shader split stage")?;
    let len = script[start..]
        .find(to)
        .with_context(|| format!("Missing splitter boundary {to}"))?;
    script.replace_range(start..start + len, text);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    crate::ryu_decode::adapt_split(script)?;
    crate::split_scan::adapt(script)?;
    crate::split_aplib::adapt(script)?;
    crate::split_archives::adapt(script)?;
    crate::split_bnd::adapt(script)?;
    crate::split_decomp::adapt(script)?;
    crate::split_effects::adapt(script)?;
    crate::split_falcom::adapt(script)?;
    crate::split_godot::adapt(script)?;
    crate::split_indexed::adapt(script)?;
    crate::split_loose::adapt(script)?;
    crate::split_lzx::adapt(script)?;
    crate::split_mt::adapt(script)?;
    crate::split_networks::adapt(script)?;
    crate::split_nlg::adapt(script)?;
    crate::split_nvn::adapt(script)?;
    crate::split_package::adapt(script)?;
    crate::split_phyre::adapt(script)?;
    crate::split_programs::adapt(script)?;
    crate::split_noire::adapt(script)?;
    crate::split_rdhs::adapt(script)?;
    crate::split_bsa::adapt(script)?;
    crate::split_resources::adapt(script)?;
    crate::split_retro::adapt(script)?;
    crate::split_snows::adapt(script)?;
    crate::split_snvn::adapt(script)?;
    crate::split_sources::adapt(script)?;
    crate::split_ue3::adapt(script)?;
    crate::split_unity::adapt(script)?;
    crate::split_unreal::adapt(script)?;
    section(
        script,
        "def pixel_input_cover(shaders):",
        "SINGLE_STAGE = (",
        r#"def _split_plan(action, **fields):
    from dmsh_abi import _feo_shader
    try:
        return _feo_shader('split', action, **fields)
    except ValueError as e:
        if str(e) == 'index out of range': raise IndexError(str(e)) from None
        raise


def _pixel_inputs(ctl, code):
    if isinstance(ctl, SpoolRef): return list(ctl.pix_reads)
    at = 0x18 if nvn2_ctl(ctl) else 0x48
    return code[at:at+32].hex()


def pixel_input_cover(shaders):
    return _split_plan('cover', pixels=[(k, _pixel_inputs(c, d)) for k, (c, d) in shaders.items()])


"#,
    )?;
    section(
        script,
        "def separable_pairs(keys, paired=()):",
        "SMASH_ARC = ",
        r#"def _pair_text(pairs):
    return '\n'.join(map('\t'.join, pairs))


def _split_pairs(action, keys, pairs, **extra):
    shaders = [(key, label, stage, _pixel_inputs(ctl, code) if stage == 'ps' else None)
               for key, (label, stage, ctl, code) in keys.items()]
    return _split_plan(action, shaders=shaders, pairs=_pair_text(pairs), single=SINGLE_STAGE, **extra)


def separable_pairs(keys, paired=()):
    pairs, cover = _split_pairs('separable', keys, paired)
    return set(map(tuple, pairs)), cover


"#,
    )?;
    section(
        script,
        "        pairs.update(pair for pair in mod_pairs",
        "        rows, facts, stat = write_packages(pkg, keys)",
        r#"        split = _split_pairs('tables', keys, pairs, mods=_pair_text(mod_pairs), played=_pair_text(play_pairs))
        cover = split['cover']
        if cover: print(f"single-stage programs: {split['vertices']:,} vertex shaders are paired with a cover of {len(cover)} pixel shader(s) ({' '.join(cover)})")
"#,
    )?;
    section(
        script,
        "        kinds = ' / '.join(k for k, hit in",
        "        f.write(f'# kind: evidence  {NOTE}",
        "        kinds = split['kinds']\n",
    )?;
    for (start, end, name) in [
        (
            "            for a, b in sorted(pairs): f.write(",
            "    if psopairsout:",
            "variation",
        ),
        (
            "            for a, b in sorted(prog): f.write(",
            "    if pairsout:   # beside",
            "program",
        ),
        (
            "            for a, b in sorted(geo): f.write(",
            "        with open(os.path.join(os.path.dirname(os.path.abspath(pairsout)), 'mesh_pairs.tsv')",
            "geometry",
        ),
        (
            "            for a, b, c in sorted(mesh): f.write(",
            "    print(f'shaders: {len(rows)}",
            "mesh",
        ),
    ] {
        section(
            script,
            start,
            end,
            &format!("            f.write(split['{name}'])\n"),
        )?;
    }
    section(
        script,
        "f'; variation pairs {len(pairs)}'",
        " if pairsout else ''))",
        r#"f"; variation pairs {split['pairs']}" + (f" (+ {split['extra']} cover)" if split['extra'] else '')"#,
    )
}
