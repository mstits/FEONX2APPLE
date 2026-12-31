//! Stage the pinned Mac host interfaces to the Rust media kernels.
use crate::pinned;
use anyhow::{Context, Result, bail};
use std::{fs, path::Path};

pub fn apply(tree: &Path, unit: &str) -> Result<()> {
    let host = tree.join("dm/host");
    match unit {
        "audio" => audio(&host, true),
        "video" => video(&host),
        _ => bail!("Unknown media unit {unit}"),
    }
}

// Keep the closing anchor in place. Resolve all anchors and pins for a
// unit before writing the first output, even in multi-file adaptations.
fn splice(source: &mut String, first: &str, after: &str, body: &str) -> Result<()> {
    let start = source
        .find(first)
        .with_context(|| format!("Missing media anchor {first:?}"))?;
    let len = source[start..]
        .find(after)
        .with_context(|| format!("Missing media anchor {after:?} after {first:?}"))?;
    source.replace_range(start..start + len, body);
    Ok(())
}

fn replace(source: &mut String, anchor: &str, body: &str) -> Result<()> {
    anyhow::ensure!(source.contains(anchor), "Missing media anchor {anchor:?}");
    *source = source.replace(anchor, body);
    Ok(())
}

const DEVICE_ABI: &str = r#"
_Static_assert(DM_AUDIO_SINK_CHANNELS == 8, "Rust sink frame width");
void feo_audio_route(const int16_t *, int16_t *, size_t, uint32_t);
void feo_audio_fold(const int16_t *, int16_t *, size_t);
void feo_audio_gain(int16_t *, size_t, float);
void feo_audio_pcm(const float *, int16_t *, size_t);
"#;

const SINK_ABI: &str = r#"
_Static_assert(FRAME_MAX == 1024 && DM_AUDIO_SINK_CHANNELS == 8, "Rust renderer dimensions");
uint32_t feo_audio_sink(const int32_t *const *, uint32_t, uint32_t, uint32_t,
                        int32_t *, uint32_t *, int16_t *, uint32_t *);
uint32_t feo_audio_resample(int32_t *, uint32_t *, const int32_t *, uint32_t, int32_t *, uint32_t);

// The layout tests exercise other interleaved widths through the same FIR.
static inline uint32_t up_3_2(ar_t *a, const int32_t *in, uint32_t n, int32_t *out, int nch) {
    return feo_audio_resample(a->up_buf, &a->up_pos, in, n, out, (uint32_t)nch);
}
"#;

const VIDEO_ABI: &str = r#"
typedef struct {
    const uint8_t *planes[3];
    int32_t stride[3];
    uint32_t width, height;
    int32_t full, bt709;
} feo_picture;
_Static_assert(sizeof(feo_picture) == 56, "Rust I420 picture view");
extern void feo_video_rgba(const feo_picture *, uint8_t *, int, int, size_t);
extern void feo_video_nv12(const feo_picture *, uint8_t *, uint8_t *, int, int);
static inline feo_picture feo_movie_view(const vpx_image_t *im, int h) {
    return (feo_picture){{im->planes[0], im->planes[1], im->planes[2]},
                         {im->stride[0], im->stride[1], im->stride[2]}, im->d_w, im->d_h,
                         im->range == VPX_CR_FULL_RANGE,
                         im->cs == VPX_CS_BT_709 || (im->cs == VPX_CS_UNKNOWN && h >= 720)};
}
"#;

const MOVIE_CONVERTERS: &str = r#"void md_nv12(const vpx_image_t *im, uint8_t *dst, int w, int h) {
    if (!im || !dst || w <= 0 || h <= 0) return;
    feo_picture pic = feo_movie_view(im, h);
    feo_video_nv12(&pic, dst, dst + (size_t)w * h, w, h);
}
void md_rgba(const vpx_image_t *im, uint8_t *dst, int w, int h) {
    if (!im || !dst || w <= 0 || h <= 0) return;
    feo_picture pic = feo_movie_view(im, h);
    feo_video_rgba(&pic, dst, w, h, (size_t)w * 4);
}
"#;

pub(crate) fn device(tree: &Path) -> Result<()> {
    audio(&tree.join("dm/host"), false)
}

fn audio(host: &Path, compare_renderer: bool) -> Result<()> {
    let device_path = host.join("hle_audio.c");
    let mut device = pinned(
        &device_path,
        "98b0dd9bbde7cff979954715cdf3ff223534802990bc0cc48efd2c4873f0fbb3",
    )?;
    let include = r#"#include "hle.h""#;
    replace(&mut device, include, &format!("{include}\n{DEVICE_ABI}"))?;
    splice(
        &mut device,
        "        for (uint64_t i = 0; i < ns;",
        "    }\n    if (released)",
        "        feo_audio_gain(s16, ns, v);\n",
    )?;
    splice(
        &mut device,
        "            for (unsigned i = 0; i < n; i++) {\n                const int16_t *src = scratch",
        "            frames -= n;",
        "            feo_audio_route(scratch, out, n, channels);\n            out += n * channels;\n",
    )?;
    replace(
        &mut device,
        "BLOCK = 128, CF = 32768, CC = 23167, CL = 8224, CB = 23167",
        "BLOCK = 128",
    )?;
    splice(
        &mut device,
        "        for (uint64_t i = 0; i < n; i++) {\n            const int16_t *p = scratch",
        "        frames -= n;",
        "        feo_audio_fold(scratch, out, n);\n        out += n * 2;\n",
    )?;
    replace(&mut device, ", off = ch == 6 ? 0 : 6;", ";")?;
    splice(
        &mut device,
        "        for (size_t i = 0; i < n; i++)\n            memcpy(buf + i * ch,",
        "        fwrite(buf,",
        "        feo_audio_route(src, buf, n, ch);\n",
    )?;
    splice(
        &mut device,
        "        const float *in = data;\n        for (size_t i = 0; i < n; i++)",
        "    } else memcpy(k->pcm",
        "        feo_audio_pcm(data, k->pcm, n);\n",
    )?;
    // The old renderer is adapted only for the reference comparison.
    if !compare_renderer {
        fs::write(device_path, device)?;
        return Ok(());
    }
    let renderer_path = host.join("hle_audren.c");
    let mut renderer = pinned(
        &renderer_path,
        "6ec76b6b1695782c92e511042b139b9243406d8f2810a4a1466febd6927a5779",
    )?;
    splice(
        &mut renderer,
        "enum { RS_T = 16 };",
        "static int capture(",
        SINK_ABI,
    )?;
    replace(
        &mut renderer,
        "            const uint8_t *b = c + sink_body();",
        "            if (!mix || size < sink_body() + (g_sink4 ? (g_sink5 ? 0x130 : 0x12a) : 0x140)) return 0;
            const uint8_t *b = c + sink_body();",
    )?;
    splice(
        &mut renderer,
        "            for (uint32_t j = 0; j < k; j++) ch[j] = mix",
        "            atomic_fetch_add(&a->frames",
        "            uint32_t planes;
            memcpy(&planes, cl + 0x10, sizeof planes);
            for (uint32_t j = 0; j < k; j++) {
                if (in[j] < 0 || (planes && (uint32_t)in[j] >= planes)) return 0;
                ch[j] = mix + (size_t)in[j] * samples;
            }
            uint32_t loud = 0;
            uint32_t nout = feo_audio_sink(ch, k, samples, rate, a->up_buf, &a->up_pos, dst, &loud);
",
    )?;
    fs::write(device_path, device)?;
    fs::write(renderer_path, renderer)?;
    Ok(())
}

fn video(host: &Path) -> Result<()> {
    let header_path = host.join("hle_movie_yuv.h");
    let movie_path = host.join("hle_movie.c");
    let codec_path = host.join("hle_codec_video.c");
    let mut header = pinned(
        &header_path,
        "088a5f25d4c3b48093a1e7ba6074e5cf403646ed1f8855a001969a436a553c90",
    )?;
    let mut movie = pinned(
        &movie_path,
        "f921c590e3f21a392ed2ed55585cdc99dc7b9b5aec3acd1605c91598de5b17c6",
    )?;
    let mut codec = pinned(
        &codec_path,
        "b5bd11dacfba64746ee299339fd5e1731427cd688fb69bff91053708061fed38",
    )?;
    header.push_str(VIDEO_ABI);
    splice(
        &mut movie,
        "void md_nv12(",
        "// decode one packet into output",
        MOVIE_CONVERTERS,
    )?;
    splice(
        &mut codec,
        "    if (stride == (uint32_t)p->w * 4)",
        "\n}",
        "    feo_picture pic = feo_movie_view(im, p->h);
    feo_video_rgba(&pic, dst, p->w, p->h, stride);",
    )?;
    splice(
        &mut codec,
        "    if ((uint8_t *)uvdst ==",
        "    return 0;\n}",
        "    feo_picture pic = feo_movie_view(im, h);
    feo_video_nv12(&pic, ydst, uvdst, w, h);
",
    )?;
    fs::write(header_path, header)?;
    fs::write(movie_path, movie)?;
    fs::write(codec_path, codec)?;
    Ok(())
}
