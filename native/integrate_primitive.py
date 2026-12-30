"""Expose Rust draw and index assembly to the exported Mac host."""
from hashlib import sha256
from pathlib import Path

PINS = {
    "nvn_primitive.h": "866a50c15724bfd7de372cc0a650b86174c053899891f5cc0b8617a47a81838c",
    "nvn_geometry.h": "ddd0abcd79e5cb0b28375313659a8f5184b72ad7bd8f2f833b25790a479dab26",
}

def apply(root: Path):
    folder = root / "dm/gfx/nvn"
    for name, digest in PINS.items():
        path = folder / name
        if path.is_symlink() or sha256(path.read_bytes()).hexdigest() != digest:
            raise ValueError("Unexpected primitive assembly revision " + name)
    primitive = folder / "nvn_primitive.h"
    text = primitive.read_text()
    primitive.write_text(text[:text.index("static inline size_t nvn_quad_strip_triangles")] + """extern size_t nvn_quad_strip_triangles(size_t);
extern void nvn_quad_strip_emit(uint32_t *, uint32_t, uint32_t, uint32_t, uint32_t);
extern uint32_t nvn_expand_primitive(uint32_t *, const uint8_t *, uint32_t, unsigned, unsigned, int, uint32_t);
""")
    geometry = folder / "nvn_geometry.h"
    text = geometry.read_text()
    text = text[:text.index("static int nvn_geo_topology")] + """extern int nvn_geo_topology(int);
extern int nvn_geo_width(int);
extern size_t nvn_geo_assemble(int, const uint32_t *, size_t, int, uint32_t, uint32_t *, size_t);
""" + text[text.index("// One ordered compaction"):]
    geometry.write_text(text[:text.index("static size_t nvn_geo_capture_runs")] + """extern size_t nvn_geo_capture_runs(const uint32_t *, size_t);
extern int nvn_geo_compact_map(const uint32_t *, size_t, uint32_t, const uint32_t *, size_t, uint32_t *);
""" + text[text.index("typedef struct { uint64_t dst, pad;"):])
