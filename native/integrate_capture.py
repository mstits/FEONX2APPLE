"""Replace portable input processing in a pinned, staged host. No device access."""

from hashlib import sha256
from pathlib import Path

PIN = "c8df2fe973b949694fae149c869de8392cb74840e91902d4d96854be1f61b859"

ABI = """
// C owns stream lifetimes, permissions, notifications and the writer fence.
// Rust sees only pinned non-owning views during the callback or one read.
typedef struct {
    double rate, next_output;
    uint64_t frame;
    float previous;
    uint32_t initialized;
} feo_capture_clock;
static feo_capture_clock capture_clock;

typedef struct {
    int16_t *samples;
    uint32_t capacity, mask;
    _Atomic uint32_t *head, *tail;
} feo_ring;
typedef struct {
    feo_ring ring;
    _Atomic int *state;
    _Atomic uint32_t *gain, *user_gain;
    _Atomic uint64_t *captured, *dropped;
} feo_capture_view;

_Static_assert(sizeof(feo_capture_clock) == 32 && sizeof(input_level_window) == 32, "capture clock and levels");
_Static_assert(sizeof(feo_ring) == 32 && sizeof(feo_capture_view) == 72, "capture stream view");
_Static_assert(_Alignof(_Atomic uint32_t) == 4 && _Alignof(_Atomic uint64_t) == 8, "ring alignment");
_Static_assert(INPUT_MAX == 8 && INPUT_MAX_FRAMES == 96000 && INPUT_STARTED == 2 && DM_AUDIO_INPUT_RATE == 48000, "capture ABI");
static feo_ring feo_stream_ring(dm_audio_input_stream *s) {
    return (feo_ring){s->samples, s->capacity, s->sample_mask, &s->head, &s->tail};
}

uint32_t feo_capture_read(const feo_ring *, void *, uint32_t);
void feo_capture_process(feo_capture_clock *, const float *const *, uint32_t, uint32_t, double,
                         const feo_capture_view *, input_level_window *, uint32_t);

"""

PROCESS = """    feo_capture_view views[INPUT_MAX];
    uint32_t used = 0;
    for (int i = 0; i < INPUT_MAX; i++) {
        dm_audio_input_stream *s = atomic_load_explicit(&input_streams[i], memory_order_seq_cst);
        if (!s) continue;
        streams[used] = s;
        views[used++] = (feo_capture_view){feo_stream_ring(s), &s->state, &s->gain_bits, &s->user_gain_bits, &s->captured, &s->dropped};
    }
    feo_capture_process(&capture_clock, channels, (uint32_t)channel_count, frames, sample_rate, views, levels, used);
    for (uint32_t i = 0; i < used; i++) {
        dm_audio_input_stream *s = streams[i];
"""

READ = """    if (s->muted || dm_audio_input_state(s) != INPUT_STARTED ||
        atomic_exchange_explicit(&s->reader_active, 1, memory_order_acquire)) {
        memset(dst, 0, (size_t)frames * sizeof(int16_t));
        return 0;
    }
    feo_ring ring = feo_stream_ring(s);
    uint32_t n = feo_capture_read(&ring, dst, (uint32_t)frames);
    atomic_store_explicit(&s->reader_active, 0, memory_order_release);
"""


def apply(tree: Path):
    path = tree / "dm/host/audio_input.c"
    raw = path.read_bytes()
    if path.is_symlink() or sha256(raw).hexdigest() != PIN:
        raise ValueError("Unexpected input source. Check the pinned capture ABI.")
    text = raw.decode()
    for first, after, replacement in (
        ("// Resampler state", "typedef struct {", ""),
        ("static void level_add(", "static void atomic_max_u32(", ABI),
        ("static float soft_limit(", "static float dbfs(", ""),
        ("    input_rate = 0;", "}\n\nstatic int input_start_capture_locked", "    capture_clock = (feo_capture_clock){0};\n"),
        ("    memset(dst, 0, (size_t)frames", "    atomic_fetch_add_explicit(&s->read_requests", READ),
        ("static void input_push_sample(", "void dm_audio_input_process(", ""),
        ("    for (int i = 0; i < INPUT_MAX; i++) streams[i]", "        if (!s || !levels[i].samples)", PROCESS),
        ("    input_rate = 0.0;", "    pthread_mutex_unlock(&input_lock);", "    capture_clock = (feo_capture_clock){0};\n"),
    ):
        start = text.index(first)
        text = text[:start] + replacement + text[text.index(after, start):]
    # A second or recursive producer must never alias the mutable resampler
    # or publish to the SPSC queue. The callback never spins or takes a lock.
    text = text.replace("    atomic_fetch_add_explicit(&input_writers, 1, memory_order_seq_cst);",
                        """    uint32_t idle = 0;
    if (!atomic_compare_exchange_strong_explicit(&input_writers, &idle, 1,
                                                  memory_order_seq_cst, memory_order_seq_cst)) return;""")
    # Only purge, a control operation, can wait for an active reader to
    # finish copying. Publish its new head after the copy, never during it.
    text = text.replace("_Atomic uint32_t head, tail;", "_Atomic uint32_t head, tail, reader_active;")
    text = text.replace("atomic_init(&s->head, 0);", "atomic_init(&s->reader_active, 0); atomic_init(&s->head, 0);")
    text = text.replace("void dm_audio_input_purge(dm_audio_input_stream *s) {\n    if (!s) return;",
                        """void dm_audio_input_purge(dm_audio_input_stream *s) {
    if (!s) return;
    while (atomic_exchange_explicit(&s->reader_active, 1, memory_order_acquire)) sched_yield();""")
    text = text.replace("    atomic_store_explicit(&s->head, tail, memory_order_release);",
                        """    atomic_store_explicit(&s->head, tail, memory_order_release);
    atomic_store_explicit(&s->reader_active, 0, memory_order_release);""")
    path.write_text(text)
