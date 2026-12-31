//! Bind the installed build to the in-process cache policy. Keep all access
//! to the shared Store under its original Python locks and transactions.
use anyhow::{Context, Result, ensure};

fn replace(script: &mut String, start: &str, stop: &str, body: &str) -> Result<()> {
    ensure!(
        script.matches(start).count() == 1,
        "Unexpected shader cache anchor {start}"
    );
    let begin = script.find(start).context("Missing shader cache anchor")?;
    let end = script[begin..]
        .find(stop)
        .with_context(|| format!("Missing shader cache boundary {stop}"))?;
    script.replace_range(begin..begin + end, body);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    replace(
        script,
        "def shader_key(",
        "CAS_USED =",
        r#"def shader_key(key, name, rec, *, with_rule=False):
    facts = dmsh_facts.row(key, FACTS[key]).encode() if key in FACTS else b'missing'
    result = _feo_shader.cache_key(rec, MAP_ROWS.get(key, b'missing'), MAP_CONFLICT_ROWS.get(key, b''),
        facts, TOOL_FP, CODE_FP.encode(), shader_rule_source(name), PROFILE_ROWS,
        ','.join(sorted(PAIRS.get(key, ()))).encode())
    return result if with_rule else result[0]

def pair_keyed(digest, pixel_digests):
    return _feo_shader('cache', 'pair', digest=digest, pixels=pixel_digests)

_cache_meta, _cache_root, _cache_fields, _cache_omit = _feo_shader('cache', 'layout')
def cache_meta_path(key): return _cache_meta.format(key)
def cache_path(digest): return _cache_root.format(digest)
"#,
    )?;
    replace(
        script,
        "def cache_outputs(",
        "def restore_cache(",
        r#"def cache_outputs(key, digest, cached=False):
    root = cache_path(digest)
    files = {}
    for label in ('mac', 'ios'):
        directory = stage_dir(label)
        if not directory: continue
        prefix = f'{root}/{label}/'
        names = _feo_shader('cache', 'outputs', key=key, label=label, directory=os.fsdecode(directory),
            compile=label in TARGETS, rt=label != 'mac' and dmsh_rt_compile.is_rt_key(key),
            prefix=prefix, entries=list(STORE.names(prefix)) if cached else None)
        if names is None: return None
        files[label] = names
    return root, files

"#,
    )?;
    replace(
        script,
        "f.write(re.sub(rb'(\"chain\"",
        "\n",
        "f.write(_feo_shader.cache_chain(data, CHAIN))",
    )?;
    replace(
        script,
        "        if old and old.get('code_fp')",
        "        PRE_STATS['miss']",
        r#"        previous = {k: old.get(k) for k in _cache_fields[1:]} if old else None
        reason = _feo_shader('cache', 'miss', old=previous, rule=rule_fp, code=code_fp)
"#,
    )?;
    replace(
        script,
        "                    for field in ('fetch', 'vin',",
        "                    STORE.put(",
        r#"                    for field in _cache_omit: value.pop(field, None)
"#,
    )?;
    replace(
        script,
        "        STORE.put(cache_meta_path(key),",
        "\n",
        r#"        metadata = dict(zip(_cache_fields, (digest, rule_fp, code_fp), strict=True))
        STORE.put(cache_meta_path(key), json.dumps(metadata).encode())"#,
    )?;
    replace(
        script,
        "for key in keys: digests[key] = shader_key(",
        "\n",
        "for key in keys: digests[key], rule_fps[key] = shader_key(key, *rec_of(key), with_rule=True)",
    )?;
    replace(
        script,
        "    name = loc[key][0]\n    rule_fps[key] = hashlib.sha256(",
        "    hit, cache_reasons[key]",
        "",
    )?;
    Ok(())
}
