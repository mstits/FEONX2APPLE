//! Keep the original language helper API for the driver and its fixtures.
//! A build resolves both control files, seed fallback and choice in one call.
use anyhow::{Context, Result, ensure};

pub(crate) fn adapt(driver: &mut String) -> Result<()> {
    let start = driver
        .find("\nLANG_NEAR = ")
        .context("Missing language choices")?;
    let end = start
        + driver[start..]
            .find("\ndef ask(")
            .context("Missing language boundary")?;
    driver.replace_range(
        start..end,
        r#"
def language_code(s):
    return _driver_plan('language', op='code', input=s)


def language_list(codes):
    return _driver_plan('language', op='list', codes=list(codes))


def _feo_languages(want, asked, seed, *dirs):
    source, have, picked = _driver_plan('language', op='select', want=want, asked=bool(asked),
                                         seed=json.dumps(list(seed)), dirs=[list(os.fsencode(p)) for p in dirs])
    return (dirs[source] / 'control.nacp' if dirs else None), have, picked


def game_language(want, asked, have):
    return _feo_languages(want, asked, have)[2]


def languages_control(*dirs):
    return _feo_languages('en-US', False, [], *dirs)[0]

"#,
    );
    let old = r#"    control = languages_control(game, base)
    have_langs = nacp.languages(control) or list(seed_meta.get('langs_available') or [])
    lang = game_language(want_lang, bool(lang_in), have_langs)"#;
    ensure!(
        driver.matches(old).count() == 1,
        "Missing build language selection"
    );
    let new = "    control, have_langs, lang = _feo_languages(want_lang, bool(lang_in), seed_meta.get('langs_available') or [], game, base)";
    *driver = driver.replacen(old, new, 1);
    Ok(())
}
