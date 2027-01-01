//! Dispatch source selection using metadata only. Worker-local byte views
//! and spool handles stay alive for the existing payload equality checks.
use crate::shader_split::section;
use anyhow::Result;

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def _source_tier(",
        "def group(label):",
        r#"def _variation(label):
    return label if '#var' in label else BAHS_VAR.get(label)

def _select(items, registered, merge=False, pairs=False):
    if not items: return {}, set()
    sources = [(key, label, st, bool(registered) and registered.get((key, STAGE_NAME[st])) == label,
                _variation(label) if pairs else None)
               for key, (label, st, _, _) in items]
    owners, checks, variations = _split_plan('merge' if merge else 'unique', sources=sources, pairs=pairs)
    for a, b in checks:
        old, (key, new) = items[a][1], items[b]
        if old is not new and not same_shader(old[2:4], new[2:4]):
            where = f'{new[0]} / {old[0]}' if merge else new[0]
            red(f'key {key} is the same but the control section or code area differs ({where})')
    return dict(items[i] for i in owners), set(map(tuple, variations))

def _checked_programs(found, registered=None, pairs=True):
    return _select([(skey(row[2], row[3]), row) for row in found], registered, pairs=pairs)

def merge_keys(results, registered=None):
    pairs, items = set(), []
    for _, uniq, pr, _ in results:
        pairs.update(pr)
        items.extend(uniq.items())
    keys, _ = _select(items, registered, merge=True)
    return keys, pairs, collections.Counter(group(row[0]) for row in keys.values())

"#,
    )?;
    section(
        script,
        "def var_pairs(found):",
        "def unreadable_why(",
        r#"def var_pairs(found):
    sources = [(skey(c, k), label, st, False, group) for label, st, c, k in found if (group := _variation(label))]
    return set(map(tuple, _split_plan('variations', sources=sources))) if sources else set()

"#,
    )?;
    section(
        script,
        "def uniq_keys(found,",
        "def glslc_play(",
        r#"def uniq_keys(found, registered=None):
    return _checked_programs(found, registered, pairs=False)[0]

"#,
    )?;
    // The common return path used to hash every variation twice. Leave
    // specialized callers that union supplemental pair sets intact.
    for (from, to) in [
        (
            "uniq_keys(found), var_pairs(found),",
            "*_checked_programs(found),",
        ),
        (
            "uniq_keys(shaders), var_pairs(shaders),",
            "*_checked_programs(shaders),",
        ),
        (
            "uniq_keys(found, registered), var_pairs(found),",
            "*_checked_programs(found, registered),",
        ),
    ] {
        *script = script.replace(from, to);
    }
    Ok(())
}
