//! Preserve profile selection, import API and CLI of the pinned facts tool.
use anyhow::{Context, Result};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def load():\n")
        .context("Missing shader facts loader")?;
    script.replace_range(
        start..,
        r#"def load():
    return json.loads(_feo_shader('facts', 'load', path=os.fsdecode(TABLE)))


def row(key, facts):
    # Transport numeric literals without a lossy round trip through binary64.
    return _feo_shader('facts', 'row', key=key, data=json.dumps(facts, ensure_ascii=False))


if __name__ == '__main__':
    if sys.argv[1:]: sys.exit('usage: see the file header')
    print(_feo_shader('facts', 'summary', path=os.fsdecode(TABLE)))
"#,
    );
    Ok(())
}
