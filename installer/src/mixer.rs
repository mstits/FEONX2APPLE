// SPDX-License-Identifier: MIT
//! Connect the pinned audren:u service's voice records and device frames.
use crate::pinned;
use anyhow::{Context, Result};
use std::{fs, path::Path};

const SOURCE: &str = "16f007ca66f2b5d6477518642118fb0825d5eade24580e7dfef4f7651c7dfd82";
const ABI: &str = r#"_Static_assert(MIXBUF == 24 && FRAME_MAX == 1024 && OUT_RATE == 48000, "service frame ABI");
_Static_assert(MIX_IN == 0x930 && FX_IN == 0xc0 && SINK_IN == 0x140, "service records");
_Static_assert(CR_IN == 0x70 && V_IN == 0x170 && sizeof(sv_voice) == 464 &&
               __builtin_offsetof(sv_voice, played) == 408 && __builtin_offsetof(sv_voice, cur) == 436,
               "service voice ABI");
extern void feo_mixer_render(sv_rnd *, sv_voice *, int, const uint8_t *, int, int,
                             const uint8_t *, int, const uint8_t *, int,
                             const uint8_t *, int, float *, int, int16_t *,
                             void *(*)(uint64_t), void (*)(sv_rnd *, unsigned, const char *, int));
extern void feo_mixer_output(const int16_t *, int, int, double *, float *, int16_t *);
"#;

fn splice(source: &mut String, first: &str, after: &str, body: &str) -> Result<()> {
    let start = source
        .find(first)
        .with_context(|| format!("Missing service mixer anchor {first:?}"))?;
    let end = source[start..]
        .find(after)
        .with_context(|| format!("Missing service mixer anchor {after:?}"))?;
    source.replace_range(start..start + end, body);
    Ok(())
}

pub fn apply(tree: &Path) -> Result<()> {
    let file = tree.join("dm/host/hle_audren_sv.c");
    let mut source = pinned(&file, SOURCE)?;
    // Keep the service update's bounds check unsigned before indexing a mix.
    source = source.replace("(int)mid < r->nmix", "mid < (uint32_t)r->nmix");
    // The upstream service tests inspect dirty mix volumes through rdf.
    source = source.replace("static float rdf(", "static inline float rdf(");
    // The service update still uses wb_of and sv_consume for queue flushes.
    splice(
        &mut source,
        "static void adpcm_ctx(",
        "static void sv_consume(",
        "",
    )?;
    splice(
        &mut source,
        "// Start the wave buffer at",
        "static void sv_render(",
        ABI,
    )?;
    splice(
        &mut source,
        "    int S = r->samples;",
        "\n}\n\n// ---------- the update",
        "    feo_mixer_render(r, r->voice, r->nvoice, r->cr, r->ncr, r->rate,
                     r->mix, r->nmix, r->fx, r->nfx, r->sink, r->nsink,
                     r->mb, r->samples, dst, sv_ptr, sv_red);",
    )?;
    splice(
        &mut source,
        "    int n = sv_out_frames(r);",
        "\n}\nstatic void sv_render_main(",
        "    feo_mixer_output(r->frame, r->samples, r->rate, &r->up_pos, r->up_last, dst);",
    )?;
    fs::write(file, source)?;
    Ok(())
}
