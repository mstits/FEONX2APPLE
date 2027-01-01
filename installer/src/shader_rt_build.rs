//! Preserve the frozen Python dataclasses and their fresh, ordered projections.
//! The same Rust planner serves the worker and the inspection helpers.
use anyhow::{Context, Result, ensure};

const BRIDGE: &str = r#"def _plan(action, **fields):
    try:
        return _feo_shader('rt_build', action, **fields)
    except ValueError as error:
        raise InvalidModule(str(error)) from None


def _wire_key(value):
    # Keep JSON from coercing bool, unbounded integers or invalid Unicode.
    if (type(value) is int and value.bit_length() <= 64) or (isinstance(value, str) and value.isascii()):
        return value


def _key(value) -> int:
    return _plan('key', key=_wire_key(value))


def _bytes(value, label: str) -> bytes:
    _require(isinstance(value, (bytes, bytearray, memoryview)), f'RT {label} must contain bytes')
    return bytes(value)


def _record(control, code, checked):
    start, end = _plan('record', control=bytes(control).hex(), size=len(code), checked=checked)
    return parse_module(control[start:end], code)


def _parse_record(control: bytes, code: bytes) -> Module:
    return _record(control, code, False)


def _module(control: bytes, code: bytes) -> Module:
    return _record(control, code, True)


def _rows(records):
    def payload(data):
        if isinstance(data, (bytes, bytearray, memoryview)):
            return bytes(data).hex()

    for row in records:
        if not isinstance(row, Mapping) or not all(k in row for k in ('key', 'control', 'code')):
            yield None
            return
        yield [_wire_key(row['key']), payload(row['control']), payload(row['code'])]


def _dedupe(records: Iterable[Mapping]) -> dict[int, tuple[bytes, bytes]]:
    rows = list(_rows(records))
    return {key: (bytes.fromhex(rows[i][1]), bytes.fromhex(rows[i][2]))
            for key, i in _plan('dedupe', records=rows)}


def group_records(records: Iterable[Mapping]) -> tuple[dict[bytes, list[dict]], list[tuple[int, str]]]:
    """Partition by opaque fingerprint and retain per-module parse failures."""
    rows = list(_rows(records))
    groups, errors = _plan('group', records=rows)
    return {bytes(fp): [dict(key=key, control=bytes.fromhex(rows[i][1]), code=bytes.fromhex(rows[i][2]))
                        for key, i in members] for fp, members in groups}, list(map(tuple, errors))


def _resources(rows):
    return tuple(ResourceLayout(*columns, bytes(data), tuple(fields)) for *columns, data, fields in rows)


def _layout(module: Module) -> tuple[ResourceLayout, ...]:
    rows = [dict(name=r.name, kind=r.kind, size=r.size, alignment=r.alignment, offset=r.offset,
                 data=list(r.data), fields=r.fields) for r in module.resources]
    return _resources(_plan('layout', resources=rows))


def make_job(records: Iterable[Mapping]) -> BuiltJob:
    """Build one immutable, key-ordered job from matching stage-8 records."""
    code, modules, moves, layout, fp, local, stack, targets, constants = _plan('job', records=list(_rows(records)))
    planned = tuple(PlannedModule(*columns, tuple(PlannedEntry(*e) for e in entries))
                    for *columns, entries in modules)
    return BuiltJob(bytes.fromhex(code), planned, tuple(PlannedMove(*m) for m in moves),
                    _resources(layout), bytes(fp), local, stack,
                    tuple(PlannedRodataTarget(*t) for t in targets),
                    tuple(PlannedRodataMove(*m) for m in constants))
"#;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let imports = "import re\nimport struct\n";
    let from = script.find(imports).context("Missing RT planner imports")?;
    ensure!(
        script[..from].contains("from __future__ import annotations"),
        "Unexpected RT planner preamble"
    );
    script.replace_range(
        from..from + imports.len(),
        "from dmsh_abi import _feo_shader\n",
    );
    let constants = script
        .find("_U64_MAX = ")
        .context("Missing RT planner limits")?;
    let end = script[constants..]
        .find("\n\n")
        .context("Missing RT dataclass boundary")?;
    script.replace_range(constants..constants + end, "");
    let at = script
        .find("def _key(value) -> int:")
        .context("Missing RT key validation")?;
    ensure!(
        script[at..].contains("def group_records(") && script[at..].contains("def make_job("),
        "Missing RT planning functions"
    );
    script.replace_range(at.., BRIDGE);
    Ok(())
}
