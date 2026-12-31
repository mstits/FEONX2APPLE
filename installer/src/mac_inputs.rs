//! Only the Rust input probe decides what the installed Mac driver prepares.
//! Retain the seed pipeline's argument names and supported file layouts, but
//! never fall back to the separate extractor or its source tree.
use anyhow::{Context, Result, ensure};

fn cut(driver: &mut String, start: &str, end: &str, body: &str) -> Result<()> {
    let mut anchors = driver.match_indices(start);
    let (from, _) = anchors
        .next()
        .with_context(|| format!("Missing Mac input hook {start:?}"))?;
    ensure!(
        anchors.next().is_none(),
        "Ambiguous Mac input hook {start:?}"
    );
    let offset = from + start.len();
    let until = offset
        + driver[offset..]
            .find(end)
            .with_context(|| format!("Missing Mac input boundary {end:?}"))?;
    driver.replace_range(from..until, body);
    Ok(())
}

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    for (start, end, body) in [
        (
            "def find_repo(here):",
            "def parse_args(",
            r#"def find_repo(here):
    root = here.resolve().parent.parent
    if root / 'dm/mac/feo-pack' != _FEO_PACK or not _FEO_PACK.is_file() or not (root / '.engine-id').is_file():
        raise BuildError('Cannot find the installed Mac runtime')
    return root


"#,
        ),
        ("NSP_DIR = ''", "PACKAGE = ''", "NSP_DIR = ''\n"),
        (
            "    ap.add_argument('nsp_dir',",
            "    ap.add_argument('--aoc-dir',",
            "    ap.add_argument('nsp_dir', nargs='?', help='unencrypted NUP v1 file, extracted game folder or existing build')\n",
        ),
        (
            "    ap.add_argument('--romfs-from',",
            "    ap.add_argument('--from-seed',",
            "    ap.add_argument('--romfs-from', action='append', metavar='IMAGE', help='candidate unencrypted RomFS image for --from-seed refresh (repeatable)')\n",
        ),
        (
            "    ap.add_argument('--program',",
            "    ap.add_argument('--allow-shader-regressions',",
            "    ap.add_argument('--program', type=int, default=None, help='program index within a multi-program game')\n    ap.add_argument('--allow-damaged', action='store_true', help='continue when a file signature differs from its extension')\n",
        ),
        (
            "    raw_input = Path(os.path.expanduser(",
            "    nsp_dir = raw_input",
            "    raw_input = Path(os.path.expanduser(args.nsp_dir or NSP_DIR or ask('Game input: ', 'a NUP or folder'))).resolve()\n",
        ),
        (
            "    explicit_work = work_dir(args)\n    if existing:",
            "        requested_work = explicit_work",
            "    if not (nup or dump or existing):\n        raise BuildError('Choose an unencrypted NUP v1 file, an extracted game folder or an existing build')\n    explicit_work = work_dir(args)\n    if existing:\n",
        ),
        (
            "    keys = None if (dump or existing)",
            "    user_icon = icon_file(",
            "    keys = nx = None   # placeholders for the shared build seed protocol\n",
        ),
        ("    nsz, parent_nsz = None, None", "    if nup:", ""),
        (
            "    else:\n        with package_reader(",
            "    force =args.provisional",
            "",
        ),
        (
            "    if nsz is not None and parent_nsz is None: nsz.set_work(",
            "    out_home = ",
            "",
        ),
        (
            "            if nsz is not None: survey_options[",
            "            if requested:",
            "",
        ),
        (
            "    gb = (0 if existing else sum(romfs_sizes.values())",
            "    if free_gb(work)",
            "    gb = sum(romfs_sizes.values()) / 2**30 + 6\n",
        ),
        (
            "    nx = None if (dump or existing) else find_nx_extract(",
            "    dirs = {}",
            "",
        ),
        (
            "                     extract_dump(ex, ver,",
            "    check_formats(dirs)",
            "                     extract_dump(ex, ver, u or b, app, total=romfs_sizes[ver], **dump_extra))\n",
        ),
        ("    def finish_nsz():", "    dlc_roms = sorted(", ""),
        (
            "        discovered = discover_sibling_programs(",
            "        if discovered:",
            "        discovered = discover_sibling_programs(fam, app, b, u, nx, keys, None, env)\n",
        ),
        // Remove obsolete extractor, sidecar and compressed-package routines.
        // The separate directory inventory API never reads file payloads.
        ("NX_EXTRACT = ", "FIRST_START_S = ", ""),
        ("def nx_extract_source_sha(", "def swap_in(", ""),
        ("def nxb_extract(", "def nxb_split(", ""),
        ("KEYS_RED = ", "def name_version(", ""),
        (
            "def extract_flags(",
            "    if fam.get('nup'):\n        n = fam['nup']",
            "def discover_sibling_programs(fam, app, base, upd, nx, keys, log, env):\n",
        ),
        (
            "    memo, key = None, None\n    if repo is not None and cache_dir is not None:",
            "def scan_nsps(",
            "    return {}\n\n\n",
        ),
        ("NSZ_MAIN = ", "def vnum(", ""),
        ("def extract_bytes(", "def same_build(", ""),
        ("def extracted(log):", "def _feo_inputs(", ""),
        (
            "    tmp, dst = work / 'aoc.partial', work / 'aoc';",
            "def _build_reuse(",
            "    raise BuildError('Unsupported add-on source')\n\n\n",
        ),
        (
            "    files = fam.get('nup') or fam.get('dump')",
            "    ups = sorted(fam['updates']",
            "    PROG.plan(1); PROG.stage('build ID lookup', step='reading the code modules')\n",
        ),
        (
            "            if files: code_modules(",
            "            main = tmp / 'ExeFS/main'",
            "            code_modules(fam, upd or fam['base'], tmp / 'ExeFS')\n",
        ),
        (
            "    files = nup or dump or existing",
            "    swap_in(tmp, ex)",
            r#"    PROG.plan(3)
    tmp = work / 'extract.partial'; rmtree(tmp)
    PROG.stage('survey: RomFS manifest')
    say(f'extracting the code modules and a RomFS manifest (no game files written) → {ex}')
    n = (survey_nup(nup, upd or fam['base'], fam['base'], tmp) if nup else
         survey_extracted(upd or fam['base'], tmp) if existing else
         survey_dump(upd or fam['base'], tmp, under=fam.get('under'), siblings=fam.get('sibling_romfs')))
    say(f'  {n:,} RomFS files listed')
"#,
        ),
        (
            "        elif not files:\n            m = re.search(r'display version ",
            "    title = nacp.name(",
            "",
        ),
    ] {
        cut(driver, start, end, body)?;
    }
    for (count, old, new) in [
        (1, "without NSPs or prod.keys ", ""),
        (
            2,
            "<NSP folder>/<title ID>_build/profile,",
            "<input folder>/<title ID>_build/profile,",
        ),
        (1, ", nsz=None, finish_nsz=None", ""),
        (4, ", nsz=None", ""),
        (2, ", nsz=nsz", ""),
        (3, ", **({'nsz': nsz} if nsz is not None else {})", ""),
        (2, "        if finish_nsz is not None: finish_nsz()\n", ""),
    ] {
        ensure!(
            driver.matches(old).count() == count,
            "Unexpected Mac input hook {old:?}"
        );
        *driver = driver.replace(old, new);
    }
    Ok(())
}
