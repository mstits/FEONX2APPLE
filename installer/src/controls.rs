use crate::pinned;
use anyhow::{Context, Result, bail};
use std::{fs, path::Path};

const SLOTS: &str = "dbb53e2ad133bf0c0106ddc415ab800d64e477e9f5241f2393eb008f99ffa31d";
const MAPPING: &str = "2cc6defb370424f2c814ea1fe0f6558d485a17c06f6fc35d6e0eb907a6e4183b";

pub fn apply(tree: &Path, unit: &str) -> Result<()> {
    let host = tree.join("dm/host");
    match unit {
        "controls" => {
            let path = host.join("pad_slots.h");
            fs::write(&path, slot_header(&pinned(&path, SLOTS)?)?)?;
        }
        "mapping" => {
            let path = host.join("input_map.h");
            fs::write(&path, map_header(&pinned(&path, MAPPING)?)?)?;
        }
        _ => bail!("Unknown controller adapter {unit}"),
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
