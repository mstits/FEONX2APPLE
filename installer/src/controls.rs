//! Bind the pinned controller and game-profile interfaces to the Rust host.
//! The C side still owns synchronization and discovery of profile files.
use crate::pinned;
use anyhow::{Context, Result, bail, ensure};
use std::{fs, path::Path};

const SLOTS: &str = "dbb53e2ad133bf0c0106ddc415ab800d64e477e9f5241f2393eb008f99ffa31d";
const TOUCH: &str = "4f6116f578aa83efc8dbba962f17462eae32d8fd1b1308607d66558324818893";
const MAPPING: &str = "2cc6defb370424f2c814ea1fe0f6558d485a17c06f6fc35d6e0eb907a6e4183b";
const PROFILE: &str = "5d9e718b206aceaaf1e6993de0c4be2a01be9b092e5084c8350c753dd599719b";
const PROFILE_HEADER: &str = "e8a9d7d96e71129c6966e269c65db467492185a6c9e7a1da5276fab7b4554f5d";

pub fn apply(tree: &Path, unit: &str) -> Result<()> {
    let host = tree.join("dm/host");
    match unit {
        "controls" => {
            let slots = host.join("pad_slots.h");
            let touch = host.join("hle_touch.c");
            // Validate both files before changing either.
            let slots_text = slot_header(&pinned(&slots, SLOTS)?)?;
            let touch_text = touch_source(pinned(&touch, TOUCH)?)?;
            fs::write(slots, slots_text)?;
            fs::write(touch, touch_text)?;
        }
        "mapping" => {
            let path = host.join("input_map.h");
            fs::write(&path, map_header(&pinned(&path, MAPPING)?)?)?;
        }
        "profile" => {
            let path = host.join("game_profile.c");
            pinned(&host.join("game_profile.h"), PROFILE_HEADER)?;
            fs::write(&path, profile_source(pinned(&path, PROFILE)?)?)?;
        }
        _ => bail!("Unknown controller or profile adapter {unit}"),
    }
    Ok(())
}

// Derive declarations from the pin so the C compiler still sees the host's
// actual argument types. All functions selected here have one-line signatures.
fn declarations(text: &str, names: &[&str]) -> Result<String> {
    let mut result = String::new();
    for name in names {
        let signature = text
            .lines()
            .find_map(|line| {
                let line = line.strip_prefix("static ")?;
                let line = line.strip_prefix("inline ").unwrap_or(line);
                let (sig, _) = line.split_once(" {")?;
                let (head, _) = sig.split_once('(')?;
                (head.split_ascii_whitespace().last() == Some(*name) && sig.ends_with(')'))
                    .then_some(sig)
            })
            .with_context(|| format!("Missing C signature for {name}"))?;
        result.push_str("extern ");
        result.push_str(signature);
        result.push_str(";\n");
    }
    Ok(result)
}

fn position(text: &str, needle: &str) -> Result<usize> {
    text.find(needle)
        .with_context(|| format!("Missing host source anchor {needle:?}"))
}

// Replace [first, after) within the given section. Limit the end search to
// the rest of that section's text because mutex and loop statements repeat.
fn splice(text: &mut String, section: &str, first: &str, after: &str, code: &str) -> Result<()> {
    let base = position(text, section)?;
    let start = base + position(&text[base..], first)?;
    let end = start + position(&text[start..], after)?;
    text.replace_range(start..end, code);
    Ok(())
}

fn slot_header(text: &str) -> Result<String> {
    const CHECKS: &str = r#"
_Static_assert(DM_PLAYERS == 8 && sizeof(pad_slots) == 704 &&
               __builtin_offsetof(pad_slots, last) == 64 &&
               __builtin_offsetof(pad_slots, held) == 576, "Controller slot ABI");
"#;
    let exports = declarations(
        text,
        &[
            "pad_slot_of",
            "pad_slots_reset",
            "pad_slot_hold_until_release",
            "pad_slot_ready",
            "pad_slot_take",
            "pad_slot_take_lowest",
            "pad_slot_free",
            "pad_slot_mask",
        ],
    )?;
    let prefix = &text[..position(text, "static int pad_slot_of")?];
    Ok(format!("{prefix}{CHECKS}{exports}"))
}

fn touch_source(mut text: String) -> Result<String> {
    const BRIDGE: &str = r#"
_Static_assert(sizeof(dm_touch)==12 && sizeof(g_f[0])==28 && sizeof(g_gf[0])==16 &&
               F_EMPTY==0 && F_DOWN==1 && F_LIFTED==2, "Touch ABI");
extern int feo_touch_mode_change(void *, void *);
extern void feo_touch_apply(void *, void *, const dm_touch *, int);
extern int feo_touch_sample(void *, uint8_t *, int, uint64_t);
static void touch_apply(const dm_touch *t, int n) {
    pthread_mutex_lock(&g_tl);
    feo_touch_apply(g_f, g_gf, t, n);
    pthread_mutex_unlock(&g_tl);
}
"#;
    splice(
        &mut text,
        "",
        "static void touch_apply",
        "// The front ends' touches",
        BRIDGE,
    )?;
    splice(
        &mut text,
        "int touch_fill_n(",
        "    int k = 0;",
        "    pthread_mutex_unlock",
        "    int k = points ? feo_touch_sample(g_f, o + 0x10, max, (uint64_t)dt) : 0;\n",
    )?;
    splice(
        &mut text,
        "void dm_touch_mode_change",
        "    int down = 0;",
        "    if (!down)",
        "    int down = feo_touch_mode_change(g_f, g_gf);\n",
    )?;
    Ok(text)
}

fn map_header(text: &str) -> Result<String> {
    const BRIDGE: &str = r#"
_Static_assert(IM_KEYS == 128 && IM_PAD_N == 27 && IM_N == 27 && IM_BUTTONS == 16, "input map dimensions");
_Static_assert(sizeof(key_state) == 132 && sizeof(key_map) == 128 && sizeof(pad_map) == 27, "map ABI");
_Static_assert(DM_BTN_GL == (1ull << 61) && DM_BTN_GR == (1ull << 62) && DM_BTN_SHAKE == (1ull << 63), "pad flags");
_Static_assert(DM_BTN_RSL == (1u << 26) && DM_BTN_RSR == (1u << 27) && DM_STICK_MAX == 32767, "key flags");
typedef void (*feo_map_report)(const char *, size_t);
extern int feo_parse_keys(key_map *, const char *, feo_map_report);
extern int feo_parse_pad(pad_map *, const char *, feo_map_report);
static inline void feo_bad_entry(const char *s, size_t n) {
    fprintf(stderr, "[dm] [RED] input map: '%.*s' is not <name>=<value>, left out\n", (int)(n > 128 ? 128 : n), s);
}
static inline int key_map_parse(key_map *m, const char *s) { return feo_parse_keys(m, s, feo_bad_entry); }
static inline int pad_map_parse(pad_map *m, const char *s) { return feo_parse_pad(m, s, feo_bad_entry); }
"#;
    let (prefix, functions) = text.split_at(position(text, "static inline int im_name(")?);
    let exports = declarations(
        functions,
        &[
            "key_code_modifier",
            "key_code_bindable",
            "key_modifier_down",
            "key_map_default",
            "pad_map_default",
            "input_map_valid",
            "key_map_fn",
            "key_state_clear",
            "key_state_event",
            "key_state_buttons",
            "key_state_sticks",
            "pad_map_target",
            "pad_map_apply_back",
            "pad_map_apply",
            "pad_map_is_default",
        ],
    )?;
    // The separate app wrapper also includes this header but does not link
    // our host archive. Preserve its standalone definitions in the other arm.
    Ok(format!(
        "{prefix}#ifdef FEO_HOST\n{exports}{BRIDGE}#else\n{functions}\n#endif\n"
    ))
}

fn profile_source(mut text: String) -> Result<String> {
    const BRIDGE: &str = r#"
_Static_assert(sizeof(dm_game_t)==2456 && offsetof(dm_game_t,modules)==40 &&
               offsetof(dm_game_t,romfs_marker)==2240 && offsetof(dm_game_t,mem_39bit)==2328 &&
               offsetof(dm_game_t,nvn_api_minor)==2448 && DM_GAME_MAX_PROGS==16, "profile ABI");
extern int feo_profile(char *, size_t, dm_game_t *);
static int parse_text_locked(char **owner, const char *source) {
    if (!*owner) return 0;
    dm_game_t programs[DM_GAME_MAX_PROGS];
    for (int i=0; i<DM_GAME_MAX_PROGS; ++i) dm_game_default_fill(&programs[i]);
    int count = feo_profile(*owner, strlen(*owner), programs);
    if (count <= 0 || count > DM_GAME_MAX_PROGS) {
        fprintf(stderr, "[RED] game_profile: %s:%d: invalid or incomplete program data\n",
                source ? source : "<profile>", -count);
        return 0;
    }
    free(g_profile_text);
    g_profile_text = *owner;
    *owner = NULL;
    memcpy(g_progs, programs, (size_t)count * sizeof *programs);
    g_nprogs = count;
    g_loaded = g_loaded_from_file = 1;
    return 1;
}
"#;
    for (first, after, code) in [
        ("typedef struct {", "static dm_game_t g_progs", ""),
        (
            "static prof_pool_t",
            "void dm_game_default_fill",
            "static char *g_profile_text;\n",
        ),
        ("static int is_hex16", "static char *read_file_text", ""),
        (
            "static int parse_text_locked",
            "static const dm_game_t *resolve_cur_locked",
            BRIDGE,
        ),
    ] {
        splice(&mut text, "", first, after, code)?;
    }
    // The Rust parser returns views into the original, owned text buffer.
    // A successful load transfers ownership. A failed reload keeps the last
    // published profile and leaves cleanup of the new buffer to its caller.
    for (old, new, uses) in [
        (
            "parse_text_locked(text, path)",
            "parse_text_locked(&text, path)",
            2,
        ),
        (
            "pool_free(&g_pool);",
            "free(g_profile_text); g_profile_text = NULL;",
            1,
        ),
        (
            "if (!buf) { fclose(f); abort(); }",
            "if (!buf) { fclose(f); return NULL; }",
            1,
        ),
        (
            "    buf[got] = 0;",
            "    if (got != (size_t)sz || memchr(buf, 0, got)) { free(buf); return NULL; }\n    buf[got] = 0;",
            1,
        ),
    ] {
        ensure!(
            text.matches(old).count() == uses,
            "Unexpected profile source near {old:?}"
        );
        text = text.replace(old, new);
    }
    Ok(text)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn declarations_match_complete_function_names() {
        let sample =
            "static int test_one(void) { return 0; }\nstatic inline int test(int n) { return n; }";
        assert_eq!(
            declarations(sample, &["test"]).unwrap(),
            "extern int test(int n);\n"
        );
        assert!(declarations(sample, &["test_missing"]).is_err());
    }
    #[test]
    fn replacement_is_scoped_to_the_named_function() {
        let mut text = "A:old/end B:old/end".to_owned();
        splice(&mut text, "B:", "old", "/end", "new").unwrap();
        assert_eq!(text, "A:old/end B:new/end");
        assert!(splice(&mut text, "B:", "old", "/end", "other").is_err());
    }
}
