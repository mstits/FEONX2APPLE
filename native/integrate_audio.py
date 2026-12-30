"""Link audio DSP calls in an exported, pinned engine tree to the Rust host."""

import hashlib
from pathlib import Path

PINS = {
    "hle_audio.c": "98b0dd9bbde7cff979954715cdf3ff223534802990bc0cc48efd2c4873f0fbb3",
    "hle_audren.c": "6ec76b6b1695782c92e511042b139b9243406d8f2810a4a1466febd6927a5779",
}

DEVICE_ABI = """
_Static_assert(DM_AUDIO_SINK_CHANNELS == 8, "Rust sink frame width");
void feo_audio_route(const int16_t *, int16_t *, size_t, uint32_t);
void feo_audio_fold(const int16_t *, int16_t *, size_t);
void feo_audio_gain(int16_t *, size_t, float);
void feo_audio_pcm(const float *, int16_t *, size_t);
"""

SINK_ABI = """
_Static_assert(FRAME_MAX == 1024 && DM_AUDIO_SINK_CHANNELS == 8, "Rust renderer dimensions");
uint32_t feo_audio_sink(const int32_t *const *, uint32_t, uint32_t, uint32_t,
                        int32_t *, uint32_t *, int16_t *, uint32_t *);
uint32_t feo_audio_resample(int32_t *, uint32_t *, const int32_t *, uint32_t, int32_t *, uint32_t);

// The layout tests exercise other interleaved widths through the same FIR.
static inline uint32_t up_3_2(ar_t *a, const int32_t *in, uint32_t n, int32_t *out, int nch) {
    return feo_audio_resample(a->up_buf, &a->up_pos, in, n, out, (uint32_t)nch);
}
"""


def replace_range(source, first, after, replacement):
    start = source.index(first)
    end = source.index(after, start)
    return source[:start] + replacement + source[end:]


def device(source):
    source = source.replace('#include "hle.h"', '#include "hle.h"\n' + DEVICE_ABI)
    source = replace_range(source, "        for (uint64_t i = 0; i < ns;", "    }\n    if (released)",
                           "        feo_audio_gain(s16, ns, v);\n")
    source = replace_range(source, "            for (unsigned i = 0; i < n; i++) {\n                const int16_t *src = scratch",
                           "            frames -= n;",
                           "            feo_audio_route(scratch, out, n, channels);\n"
                           "            out += n * channels;\n")
    source = source.replace("BLOCK = 128, CF = 32768, CC = 23167, CL = 8224, CB = 23167", "BLOCK = 128")
    source = replace_range(source, "        for (uint64_t i = 0; i < n; i++) {\n            const int16_t *p = scratch",
                           "        frames -= n;",
                           "        feo_audio_fold(scratch, out, n);\n        out += n * 2;\n")
    source = source.replace(", off = ch == 6 ? 0 : 6;", ";")
    source = replace_range(source, "        for (size_t i = 0; i < n; i++)\n            memcpy(buf + i * ch,",
                           "        fwrite(buf,", "        feo_audio_route(src, buf, n, ch);\n")
    return replace_range(source, "        const float *in = data;\n        for (size_t i = 0; i < n; i++)",
                         "    } else memcpy(k->pcm", "        feo_audio_pcm(data, k->pcm, n);\n")


def renderer(source):
    source = replace_range(source, "enum { RS_T = 16 };", "static int capture(", SINK_ABI)
    source = source.replace("            const uint8_t *b = c + sink_body();",
                            "            if (!mix || size < sink_body() + (g_sink4 ? (g_sink5 ? 0x130 : 0x12a) : 0x140)) return 0;\n"
                            "            const uint8_t *b = c + sink_body();")
    return replace_range(source, "            for (uint32_t j = 0; j < k; j++) ch[j] = mix",
                         "            atomic_fetch_add(&a->frames", """            uint32_t planes;
            memcpy(&planes, cl + 0x10, sizeof planes);
            for (uint32_t j = 0; j < k; j++) {
                if (in[j] < 0 || (planes && (uint32_t)in[j] >= planes)) return 0;
                ch[j] = mix + (size_t)in[j] * samples;
            }
            uint32_t loud = 0;
            uint32_t nout = feo_audio_sink(ch, k, samples, rate, a->up_buf, &a->up_pos, dst, &loud);
""")


def apply(root: Path):
    host = root / "dm" / "host"
    modified = {}
    for name, transform in (("hle_audio.c", device), ("hle_audren.c", renderer)):
        path = host / name
        original = path.read_bytes()
        if path.is_symlink() or hashlib.sha256(original).hexdigest() != PINS[name]:
            raise ValueError(f"Unexpected engine source {name}. Check the engine pin and audio ABI.")
        modified[path] = transform(original.decode())
    for path, text in modified.items():
        path.write_text(text)
