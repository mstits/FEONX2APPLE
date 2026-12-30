"""Replace inline timing decisions in a staged Metal host with Rust calls."""
from hashlib import sha256
from pathlib import Path
import re

PINS = {
    'nvn_pace.h': ('7c0927f0a84f5938a20ba39908d575f42708f8a13bba0d8042872d2183aa2b33',
                   2, 'sizeof(nvn_pacer) == 8'),
    'nvn_link_latch.h': ('f61b7765f11f7e3c7fa12a5f83328e21c7844048d93437dbe28922eb4f339e39',
                         6, 'sizeof(nvn_link_latch_health) == 12'),
    'nvn_link_drain.h': ('f701fe5c5c760ce50ecc62e23adb400a29b06965a77d097cdffb560f4745ec1f',
                         3, 'sizeof(nvn_link_drain) == 72 && __builtin_offsetof(nvn_link_drain, drains) == 56'),
}


def apply(root):
    directory = Path(root) / 'dm/gfx/nvn'
    edits = {}
    for name, (digest, count, abi) in PINS.items():
        path = directory / name
        if path.is_symlink() or sha256(path.read_bytes()).hexdigest() != digest:
            raise ValueError('Unexpected pacing ABI in ' + name)
        text = path.read_text()
        decls = re.findall(r'^static inline (.*? nvn_\w+\([^\n]*?\)) \{', text, re.M)
        if len(decls) != count:
            raise ValueError('Pacing declaration mismatch in ' + name)
        for signature in decls:
            start = text.index('static inline ' + signature)
            end = start + len('static inline ' + signature + ' {')
            depth = 1
            while depth:
                depth += (text[end] == '{') - (text[end] == '}')
                end += 1
            text = text[:start] + 'extern ' + signature + ';' + text[end:]
        edits[path] = text + f'\n_Static_assert({abi}, "Unexpected Metal timing layout");\n'
    for path, text in edits.items():
        path.write_text(text)
