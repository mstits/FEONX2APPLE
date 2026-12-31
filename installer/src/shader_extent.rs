//! Keep table I/O, memo storage and worker scheduling in the pinned scripts.
//! A single Rust call computes all proofs for a shader in either worker.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("MAX = 65536")
        .context("Missing uniform extent scan")?;
    let end = script
        .find("def memo_row(path):")
        .context("Missing extent memo worker")?;
    script.replace_range(
        start..end,
        r#"from dmsh_abi import _feo_shader


def uses_of(source, name):
    return tuple(_feo_shader('extent', 'uses', src=source, name=name))


def _table(action, source, **data):
    return _feo_shader('extent', action, src=source, cbuf=abi.KIND_CBUF, sbuf=abi.KIND_SBUF, **data)


def extents(source, bindings):
    return dict(_table('extents', source, bindings=bindings))


def unwritten(source, bindings):
    return _table('unwritten', source, bindings=bindings)


def tokens(reflection, metal):
    if reflection is None or metal is None: return ""
    try:
        row, source = text_of(reflection), text_of(metal)
    except UnicodeDecodeError:
        return ""
    return _table('tokens', source, reflection=row)


"#,
    );
    Ok(())
}

pub(crate) fn adapt_guard(script: &mut String) -> Result<()> {
    let start = script
        .find("ASSIGNED = re.compile(")
        .context("Missing integer tokenizer")?;
    let end = script
        .find("def c1_span(json_path):")
        .context("Missing shader span")?;
    let output = script[start..end]
        .lines()
        .find(|line| line.starts_with("OUTPUT = "))
        .context("Missing shader output pattern")?
        .to_owned();
    script.replace_range(
        start..end,
        &format!("{output}\nfrom dmsh_abi import _feo_shader\n\n\n"),
    );
    let start = script
        .find("def definitions_of(source):")
        .context("Missing integer definitions")?;
    let end = script
        .find("class Definitions:")
        .context("Missing lazy definitions")?;
    script.replace_range(
        start..end,
        r#"class Interval:
    def __init__(self, definitions):
        self.definitions, self.memo = definitions, {}

    def expression(self, text):
        definitions = self.definitions
        if isinstance(definitions, Definitions):
            definitions = definitions.all() if re.search(r'\b_\d+\b', text) else {}
        low, high, updates = _feo_shader('extent', 'expression', expr=text, definitions=definitions, memo=self.memo)
        self.memo.update((key, tuple(value)) for key, value in updates.items())
        return low, high


def definitions_of(source):
    return {name: tuple(row) for name, row in _feo_shader('extent', 'definitions', src=source).items()}


"#,
    );
    let start = script
        .find("def c1_span_of(data):")
        .context("Missing c1 read scan")?;
    let end = script
        .find("def unproven(job):")
        .context("Missing c1 memo worker")?;
    script.replace_range(
        start..end,
        r#"def _reflection(data):
    try: return text_of(data) if data is not None else None
    except UnicodeDecodeError: return None


def c1_span_of(data):
    return _feo_shader('extent', 'span', reflection=_reflection(data))


def unproven_in(source, reflection):
    return _feo_shader('extent', 'unproven', src=source, reflection=_reflection(reflection))


"#,
    );
    Ok(())
}
