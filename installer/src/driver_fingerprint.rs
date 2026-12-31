//! Apply after fingerprints, shader_keys and driver_build. Python supplies
//! repr, live RomFS providers, profile callbacks and tool version probes.
use anyhow::{Context, Result, ensure};

const STAMPS: &str = r#"    return _driver_plan('fingerprint', op='items', items=request)


def reused(keyfile, key):
    return _driver_plan('fingerprint', op='reused', path=keyfile, key=key)


def last_note(keyfile):
    return _driver_plan('fingerprint', op='last_note', path=keyfile)


"#;

const SPLIT: &str = r#"def _split_tables(g, write_tables, tables_dir=None):
    if write_tables:
        return dict(kind='generated', folder=g.dir if tables_dir is None else tables_dir,
                    names=tool_inputs.SPLIT_GENERATED_TABLES)
    return dict(kind='registered', side=[(n, g.table(n)) for n in SPLIT_SIDE_TABLES], tables_dir=tables_dir)


def split_cache_valid(pkg, g, key, *, write_tables=True, tables_dir=None, key_file=None,
                      output_key_file=None, require_all_tables=True):
    result = _driver_plan('fingerprint', op='cache', pkg=pkg, key=key,
                          tables=_split_tables(g, write_tables, tables_dir),
                          key_file=key_file, output_key_file=output_key_file, require_all_tables=require_all_tables)
    return tuple(result) if result is not None else (None, None)


"#;

const CHAIN: &str = r#"def chain_files(repo):
    tools = python_tool_files(repo, 'dm/gfx/tools/dmsh_build.py', ('dm/gfx/tools', 'dm/ios/tools', 'dm/games'))
    return list(map(Path, _driver_plan('fingerprint', op='chain', repo=repo, files=tools, loader=PROFILE_LOADER)))


"#;

const OUTPUT: &str = r#"def split_output_key(pkg, g, pkg_key=None, *, write_tables=True):
    return _driver_plan('fingerprint', op='output', pkg=pkg, pkg_key=pkg_key, tables=_split_tables(g, write_tables))


def package_key(pkg):
    return _driver_plan('fingerprint', op='package', pkg=pkg)


def profile_files(g):
    paths = _driver_plan('fingerprint', op='profile', root=g.dir, generated=[name for name, _, _ in CHAIN_TABLES])
    return list(map(Path, paths))


"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (begin, end, body) in [
        (
            "    try:\n        with subprocess.Popen([_FEO_PACK, 'fingerprints'],",
            "def translator_key(",
            STAMPS,
        ),
        (
            "def _shader_key(mode, *args):",
            "PROFILE_LOADER = tool_inputs.PROFILE_LOADER",
            SPLIT,
        ),
        (
            "def chain_files(repo):",
            "SPLIT_TABLES = tool_inputs.SPLIT_TABLES",
            CHAIN,
        ),
        ("def split_output_key(pkg, g,", "# ---- Steps ----", OUTPUT),
    ] {
        ensure!(
            driver.matches(begin).count() == 1 && driver.matches(end).count() == 1,
            "Unexpected stage fingerprint boundaries for {begin}"
        );
        let start = driver.find(begin).unwrap();
        let stop = start
            + driver[start..]
                .find(end)
                .context("Reordered stage fingerprint boundaries")?;
        driver.replace_range(start..stop, body);
    }
    for input in [
        include_bytes!("../../packer/src/driver_fingerprint.rs").as_slice(),
        include_bytes!("../../packer/src/fingerprints.rs").as_slice(),
        include_bytes!("../../packer/src/shader_keys.rs").as_slice(),
    ] {
        driver.push_str(&format!(
            "\n# Rust stage fingerprint {}\n",
            crate::hash(input)
        ));
    }
    Ok(())
}
