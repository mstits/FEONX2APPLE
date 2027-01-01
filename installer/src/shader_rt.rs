//! Retain the pinned frozen dataclasses, public signatures and docstrings.
//! Rust returns byte ranges into immutable metadata and indices into the
//! caller's records. This keeps opaque bytes and object identity local.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let locate = |text: &str| {
        script
            .find(text)
            .with_context(|| format!("Missing RT marker {text:?}"))
    };
    let import = locate("import struct\n")?;
    let reader = locate("def _require(")?;
    let parse = locate("def parse_module(")?;
    let parse_body = locate("    metadata, code = bytes(metadata), bytes(code)")?;
    let plan = locate("def make_link_plan(")?;
    let plan_body = locate("    ids = tuple(logical_ids)")?;
    ensure!(
        locate("from __future__ import annotations")? < import
            && import < reader
            && reader < parse
            && parse < parse_body
            && parse_body < plan
            && plan < plan_body,
        "Unexpected RT metadata worker layout"
    );
    script.replace_range(
        plan_body..,
        r#"    # Send only the referenced words and fields used by the immutable plan.
    m = dict(fingerprint=list(module.fingerprint), outer_flag=module.outer_flag,
             module_fields=module.module_fields, entry_region_counts=module.entry_region_counts,
             entries=[dict(fields=e.fields) for e in module.entries],
             regions=[vars(r) for r in module.regions],
             resources=[dict(name=r.name, kind=r.kind, size=r.size, data=(0, len(r.data)))
                        for r in module.resources],
             relocations=[vars(r) for r in module.relocations])
    words = [int.from_bytes(module.code[r.instruction_offset:r.instruction_offset+8], 'little')
             for r in module.relocations]
    # JSON does not preserve int subclasses or arbitrary Python objects.
    ids = [i if type(i) is int and i.bit_length() <= 32 else None for i in logical_ids]
    p = _rt('make_link_plan', expected_fingerprint, code_len=len(module.code),
            source_words=words, module=m, ids=ids)
    return LinkPlan(module.fingerprint,
                    tuple(LinkedRegion(i, e, j, module.regions[j]) for i, e, j in p['regions']),
                    tuple(PlannedRelocation(module.relocations[j], i) for j, i in p['relocations']),
                    tuple(PlannedRodataRelocation(module.relocations[j], high)
                          for j, high in p['rodata_relocations']))
"#,
    );
    script.replace_range(parse_body..plan, r#"    metadata, code = bytes(metadata), bytes(code)
    m = _rt('parse_module', expected_fingerprint, code_len=len(code), metadata=metadata.hex())

    def raw(span):
        return metadata[slice(*span)]

    def serialized(r):
        return SerializedRegion(r['name'], tuple(r['fields']), tuple(r['wide_fields']), raw(r['raw']))

    entries = tuple(Entry(e['name'], tuple(e['fields']), raw(e['flags']),
                          tuple(map(serialized, e['regions'])), e['fields_offset'], raw(e['raw']))
                    for e in m['entries'])
    resources = tuple(Resource(r['name'], r['kind'], r['size'], r['alignment'], r['offset'],
                               raw(r['data']), tuple(r['fields']), raw(r['raw']))
                      for r in m['resources'])
    return Module(tuple(m['header']), bytes(m['fingerprint']),
                  tuple(Region(**r) for r in m['regions']), tuple(m['entry_region_counts']),
                  entries, resources, tuple(Relocation(**r) for r in m['relocations']),
                  m['native_module160_bytes'], tuple(m['module_fields']), metadata, code, m['outer_flag'])


"#);
    script.replace_range(
        reader..parse,
        r#"def _rt(action, expected, **fields):
    if expected is not None:
        expected = bytes(expected).hex() if len(expected) == 16 else ''
    try:
        return _feo_shader('rt', action, expected=expected, **fields)
    except ValueError as error:
        raise InvalidModule(str(error)) from None


"#,
    );
    script.replace_range(
        import..import + "import struct\n".len(),
        "from dmsh_abi import _feo_shader\n",
    );
    Ok(())
}
