//! Replace CLI decisions after the pinned driver has its Mac-only options
//! and _driver_plan bridge. Leave Python's console, signal and environment
//! object lifetimes with the interpreter.
use anyhow::{Context, Result, ensure};

const CONSOLE: &str = r#"def _cli(action, **fields):
    return _driver_plan('cli', action=action, **fields)


def progress_mode(want):
    terminal = want == 'auto' and (in_ipython() or (sys.stdout and sys.stdout.isatty()))
    return _cli('progress', want=want, terminal=bool(terminal))


"#;

const PROMPT: &str = r#"def ask(prompt, what):
    streaming = PROG.mode == 'json'
    keyboard = not streaming and (in_ipython() or (sys.stdin and sys.stdin.isatty()))
    _cli('prompt', what=what, json=streaming, keyboard=bool(keyboard))
    return os.path.expanduser(_cli('input', line=input(prompt)))


"#;

const FOLDERS: &str = r#"def _cli_folders(overlay, cli, setting=None, env=None):
    names = _cli('folders', cli=cli, setting=setting, env=env)
    # Resolve and validate in priority order. A later unresolved ~user must
    # never mask an earlier missing directory.
    return ':'.join(_cli('folder', overlay=overlay, path=str(Path(name).expanduser().resolve()))
                    for name in names)


def resolve_exefs_patches(cli_dirs, setting_spec='', env_spec=None):
    return _cli_folders(False, cli_dirs, setting_spec, env_spec)


def resolve_romfs_overlays(cli_dirs):
    return _cli_folders(True, cli_dirs)


"#;

const PARSE: &str = r#"def parse_args(argv):
    from argparse import Namespace
    argv = list(sys.argv[1:] if argv is None else argv)
    fields = _cli('parse', argv=argv, platform=PLATFORM)
    if fields is not None: return Namespace(**fields)
    return _cli_usage(argv)


def _cli_usage(argv):
    # Preserve argparse's version-dependent diagnostics and help formatting.
"#;

const OUTCOME: &str = r#"def _cli_error(reason, **fields):
    PROG.close(ok=False)
    code, message = _cli(reason, **fields)
    if message is not None: PROG.say(message)
    return code


def cli(argv):
    global BUILD_STARTED
    environ = dict(os.environ)
    # Restore the embedding interpreter's handlers and environment even on
    # parser exits. Worker threads cannot install Python signal handlers.
    main_thread = threading.current_thread() is threading.main_thread()
    saved = {s: signal.signal(s, _sigterm) for s in STOPS} if main_thread else {}
    try:
        BUILD_STARTED = obsolete_stamp(); BUILD_FOLDERS.clear()
        main(parse_args(argv))
        for w in sorted(BUILD_FOLDERS): empty_obsolete(w)
        if NSP_FOLDER:
            names = [w.name for w in NSP_FOLDER.glob('*-work') if w.name.isascii()]
            for name in _cli('work', names=names): tree_tar.pack_quiet(NSP_FOLDER / name, say)
    except (BuildError, nso.Error, pack_nup.Error, pack_dump.Error) as e:
        return _cli_error('error', message=str(e))
    except KeyboardInterrupt:
        return _cli_error('interrupt')
    except Stopped as e:
        return _cli_error('stop', name=signal.Signals(e.sig).name, number=int(e.sig))
    except Exception as e:
        streaming = PROG.mode == 'json'
        _cli_error('unexpected', json=streaming, kind=type(e).__name__, message=str(e) if streaming else '')
        raise
"#;

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, stop, body) in [
        ("def progress_mode(want):", "def tree_size(", CONSOLE),
        ("def ask(prompt, what):", "def run(cmd,", PROMPT),
        (
            "def resolve_exefs_patches(",
            "def warn_unmatched_exefs_patches(",
            FOLDERS,
        ),
        ("def parse_args(argv):", "    import argparse\n", PARSE),
        (
            "def cli(argv):",
            "    finally:\n        for s, h in saved.items()",
            OUTCOME,
        ),
    ] {
        let mut starts = driver.match_indices(start);
        let (at, _) = starts
            .next()
            .with_context(|| format!("Missing CLI hook {start}"))?;
        ensure!(starts.next().is_none(), "Ambiguous CLI hook {start}");
        let to = at
            + driver[at..]
                .find(stop)
                .with_context(|| format!("Missing CLI boundary {stop}"))?;
        driver.replace_range(at..to, body);
    }
    // A pin or earlier Mac adapter may have introduced a new option. Do
    // not silently drop it from the native grammar or help diagnostics.
    let first = driver
        .find("    ap.add_argument('nsp_dir'")
        .context("Missing CLI arguments")?;
    let end = first
        + driver[first..]
            .find("    return ap.parse_args(argv)")
            .context("Missing CLI result")?;
    ensure!(
        crate::hash(&driver.as_bytes()[first..end])
            == "b6dc5baa678d4071d47fa8e112b35dd734927af1633d6235177e83091e5eec40",
        "Mac CLI options changed"
    );
    driver.replace_range(
        first..end,
        r#"    for names, fields in _cli('grammar', platform=PLATFORM):
        if fields.get('action') == 'boolean': fields['action'] = argparse.BooleanOptionalAction
        if fields.get('type') == 'int': fields['type'] = int
        ap.add_argument(*names, **fields)
"#,
    );
    let digest = crate::hash(include_bytes!("../../packer/src/driver_cli.rs"));
    driver.push_str(&format!("\n# feo driver CLI {digest}\n"));
    Ok(())
}
