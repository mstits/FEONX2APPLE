"""Bind the Mac host's texture conversions to the Rust format implementation."""
import hashlib
from pathlib import Path

PIN = "60d632e57b6019be4407275f59c4763a348edd7e1b157b28f2cbd5df3591a619"
FIRST = "static int rb_packed_shift(int f) {"
AFTER = "// A zero-copy buffer over [addr, addr + len)"
DECLARATIONS = """extern int rb_packed_shift(int);
extern int rgb3_comp_bytes(int);
extern uint32_t rgb3_alpha_bits(int);
extern void rb_swap_rows(uint8_t *, size_t, size_t, size_t, size_t, size_t, int);
extern void rgb3_expand_rows(uint8_t *, size_t, size_t, size_t, size_t, size_t, int, uint32_t);
extern void rgb3_pack_rows(uint8_t *, size_t, size_t, const uint8_t *, size_t, size_t,
                            size_t, size_t, size_t, int);
"""


def apply(root: Path):
    source = root / "dm/gfx/nvn/nvn_mtl.m"
    raw = source.read_bytes()
    if hashlib.sha256(raw).hexdigest() != PIN:
        raise ValueError("Unexpected Metal renderer revision")
    code = raw.decode()
    first = code.index(FIRST)
    after = code.index(AFTER, first)
    source.write_text(code[:first] + DECLARATIONS + code[after:])
