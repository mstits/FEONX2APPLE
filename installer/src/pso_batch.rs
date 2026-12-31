//! Dispatch compiler calls from one Rust retry planner per affected batch.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(script: &mut String) -> Result<()> {
    let start = script
        .find("def isolate(items, run,")
        .context("Missing Metal retry API")?;
    let body = start
        + script[start..]
            .find('\n')
            .context("Incomplete Metal retry API")?;
    let end = body
        + script[body..]
            .find("def publish(src, dst):")
            .context("Missing Metal publication boundary")?;
    ensure!(
        script[body..end].contains("def search(sub, why, tested=False):"),
        "Unexpected Metal isolation algorithm"
    );
    script.replace_range(body..end,r#"
    """Keep the compiler and its temporary outputs here. Rust chooses the retries."""
    kb = known_bad if known_bad is not None else set()
    ec = ever_clean if ever_clean is not None else set()
    first = None
    if items and not (item_fns and kb and any(fn in kb for it in items for fn in item_fns(it))):
        # With no suspects, try the whole batch before starting a retry worker.
        first = run(list(items))
        if first is None:
            if item_fns: ec.update(fn for item in items for fn in item_fns(item))
            return []

    ids = {}
    rows = [[ids.setdefault(fn, len(ids)) for fn in item_fns(item)] if item_fns else [] for item in items]
    names = list(ids)
    batch = dict(functions=rows, first=first, limits=_fail_limits(len(items), max_failed, max_total),
                 known=[ids[fn] for fn in names if fn in kb], clean=[ids[fn] for fn in names if fn in ec],
                 save=bool(save_piece), merge=bool(merge_pieces), recover=bool(recover))
    bad, pieces = [], []
    with subprocess.Popen([_FEO_PACK, 'pso-batch'], stdin=subprocess.PIPE, stdout=subprocess.PIPE) as proc:
        def send(value):
            proc.stdin.write(json.dumps(value, separators=(',', ':')).encode() + b'\n')
            proc.stdin.flush()
        try:
            send(batch)
            for line in proc.stdout:
                op, *args = json.loads(line)
                if op == 'run': send(run([items[i] for i in args[0]]))
                elif op == 'recover': send(recover(items[args[0]], args[1]) is None)
                elif op == 'save': pieces.append(save_piece())
                elif op == 'merge': merge_pieces(pieces)
                elif op == 'start':
                    if on_start: on_start(args[0])
                elif op == 'clean':
                    clean = [names[j] for j in args[0]]
                    ec.update(clean)
                    kb.difference_update(clean)
                elif op == 'bad':
                    i, why, added = args
                    bad.append((items[i], why))
                    if on_bad: on_bad(items[i], why)
                    kb.update(names[j] for j in added)
                elif op == 'failed': raise IsolateFailed(args[0])
                elif op == 'done':
                    if proc.wait() == 0: return bad
                    break
                else: raise IsolateFailed('Unexpected Metal retry operation')
            raise IsolateFailed('Incomplete Metal retry session')
        finally:
            # The compiler, archiver or caller may abort during a callback.
            if proc.poll() is None: proc.kill()


"#);
    Ok(())
}
