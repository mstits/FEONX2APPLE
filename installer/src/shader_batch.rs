//! Schedule Mac shader translation without changing the tool lock, shared
//! cache, or the spawn lock protecting pipes in the Python Metal workers.
use anyhow::{Context, Result, ensure};

fn section(script: &mut String, start: &str, end: &str, replacement: &str) -> Result<()> {
    let begin = script
        .find(start)
        .with_context(|| format!("Missing shader stage {start}"))?;
    let len = script[begin..]
        .find(end)
        .with_context(|| format!("Missing shader boundary {end}"))?;
    ensure!(
        script.matches(start).count() == 1,
        "Ambiguous shader stage {start}"
    );
    script.replace_range(begin..begin + len, replacement);
    Ok(())
}

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    section(
        script,
        "def build_keys(",
        "def partner_inputs(",
        r#"def build_keys(want, locations, pairs):
    return _feo_shader('batch', 'select', want=list(want), locations=list(locations),
                       pairs={k: list(pairs[k]) for k in want if k in pairs})

"#,
    )?;
    section(script, "BATCH = 4 * NJ", "\n", "")?;
    section(
        script,
        "NMISS = sum(",
        "def restored(",
        r#"# Hold only indices for queued batches. Two bits describe each shader.
NMISS, batches = _feo_shader('batch', 'schedule', workers=NJ,
    flags=[(k in PAIRS) | ((k in cache_hits) << 1) for k in keys])
xerr = {}
def xlate_errors(r):
    if r.stderr:
        xerr.update(_feo_shader('batch', 'errors', stderr=r.stderr))

def translate(plan):
    _, misses, lanes, _ = plan
    wb = tempfile.mkdtemp(prefix='batch_', dir=w)
    for i in misses:
        k = keys[i]
        jobs[k], c1s[k] = job_for(k, loc[k][0], rec_of(k)[1], wb)
    def xl(item):
        index, lane = item
        jp = os.path.join(wb, f'job_{index}.json')
        with open(jp, 'x') as stream:
            json.dump([jobs[keys[i]] for i in lane], stream)
        return dmsh_pch.spawn_run([XLATE, jp, wb], capture_output=True, text=True)
    for result in _feo_pool.map(xl, enumerate(lanes)):
        xlate_errors(result)
    return wb

"#,
    )?;
    section(script, "batches = [b[i:i + BATCH]", "res, busy =", "")?;
    section(
        script,
        "            if px: px.shutdown(cancel_futures=True)",
        "            shutil.rmtree(w, ignore_errors=True)",
        r#"            # Stop prefetch and finish workers before deleting their workspace.
            tx.shutdown(cancel_futures=True)
            (px or ex).shutdown(cancel_futures=True)
"#,
    )?;
    section(
        script,
        "    with cf.ThreadPoolExecutor(1) as tx,",
        "        collect(0)\nexcept cf.process.",
        r#"    # Create the translator pool after the finish workers fork. Reuse it
    # across batches and keep it alive until the last prefetch is complete.
    with cf.ThreadPoolExecutor(NJ) as _feo_pool, cf.ThreadPoolExecutor(1) as tx, cf.ThreadPoolExecutor(NJ) as ex:
        nxt = tx.submit(translate, batches[0]) if batches else None
        for i, (indices, _, _, barrier) in enumerate(batches):
            wb = nxt.result()
            nxt = tx.submit(translate, batches[i + 1]) if i + 1 < len(batches) else None
            if barrier: collect(0)
            busy.append((wb, submit([keys[j] for j in indices], wb)))
            collect(1)
"#,
    )?;
    Ok(())
}
