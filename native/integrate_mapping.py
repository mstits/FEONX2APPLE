"""Use the Rust keyboard and controller engine only in the Mac game host."""

from hashlib import sha256
from pathlib import Path
import re

PIN = "2cc6defb370424f2c814ea1fe0f6558d485a17c06f6fc35d6e0eb907a6e4183b"
SYMBOLS = """
key_code_modifier key_code_bindable key_modifier_down key_map_default pad_map_default
input_map_valid key_map_fn key_state_clear key_state_event key_state_buttons key_state_sticks
pad_map_target pad_map_apply_back pad_map_apply pad_map_is_default
""".split()

BRIDGE = r"""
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
"""


def apply(tree: Path):
    path = tree / "dm/host/input_map.h"
    original = path.read_bytes()
    if path.is_symlink() or sha256(original).hexdigest() != PIN:
        raise ValueError("Unexpected input_map.h. Check the pinned keyboard and gamepad ABI.")
    text = original.decode()
    prefix, functions = text.split("static inline int im_name(", 1)
    declarations = []
    for name in SYMBOLS:
        signature = re.search(r"(?m)^static inline ([^\n{]*?\b" + name + r"\([^\n{]*\)) \{", functions)
        if not signature:
            raise ValueError(f"Missing host declaration for {name}")
        declarations.append(f"extern {signature.group(1)};\n")
    path.write_text(prefix + "#ifdef FEO_HOST\n" + "".join(declarations) + BRIDGE
                    + "#else\nstatic inline int im_name(" + functions + "\n#endif\n")
