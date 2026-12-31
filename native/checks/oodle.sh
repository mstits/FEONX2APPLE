#!/bin/sh
# Only synthetic module images and codec callbacks. The original implementation
# runs in the same binary under separate names for protocol and ABI comparison.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
host=engine/dm/host
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac

{
    cat <<'C'
#define dm_oodle_job_maybe reference_job
#define dm_oodle_serve_maybe reference_serve
#include "hle_oodle.c"
#undef dm_oodle_job_maybe
#undef dm_oodle_serve_maybe
_Static_assert(sizeof(module_t) == 2616 && _Alignof(module_t) == 8 &&
    offsetof(module_t, name) == 0 && offsetof(module_t, base) == 24 &&
    offsetof(module_t, size) == 32 && offsetof(module_t, guest_size) == 40 &&
    offsetof(module_t, text_end) == 64 && offsetof(module_t, ro_off) == 72 &&
    offsetof(module_t, data_off) == 80, "module layout");
int rust_silence(module_t *, uint64_t);
uint64_t rust_find(void);
int64_t rust_run(oodle_fn, lzd_size_fn, lzd_create_fn, lzd_destroy_fn, lzd_some_fn,
    const uint8_t *, size_t, uint8_t *, size_t, int);
C
    sed -e '/^#include "..\/hle_oodle.c"/d' -e '/^void \*module_sym(/d' \
        -e 's/oodle_silence_printf(/rust_silence(/g' \
        -e 's/^int main(void)/void upstream(void)/' "$host/tests/t_oodle.c"
    cat <<'C'

static int32_t lz(const void *c, void *r, int32_t cl, int32_t rl) {
    if (cl == 0) return -1;
    for (int j=0; j<rl; ++j) ((uint8_t *)r)[j] = ((const uint8_t *)c)[j%cl] ^ j;
    return rl;
}

static int exported;
void *module_sym(module_t *m, const char *name) {
    assert(m == g_mod && !strcmp(name, "LZ5_decompress_safe"));
    return exported ? (void *)lz : NULL;
}
void use_lz(void) {
    exported = 1;
    strcpy(g_mod->name, "main");
    g_mod->base = (uint8_t *)((uintptr_t)lz - 0x120);
}

static int64_t direct(const void *c, int64_t cl, void *r, int64_t rl, int64_t fuzz,
                      int64_t crc, int64_t verb, void *base, int64_t len,
                      void *cb, void *data, void *scratch, int64_t n, int64_t phase) {
    assert(!crc && !verb && !base && !len && !cb && !data && phase == 3);
    assert(scratch && n == 256);
    memset(r, (int)fuzz, rl);
    return cl ? rl : -1;
}
static int32_t needed(int32_t comp, int64_t len) {
    return len%19 ? comp*16 : 0;
}
static void *create(int32_t comp, int64_t len, void *p, int64_t n) {
    assert(p && n == comp*16 + 64);
    *(uint8_t *)p = comp;
    return len%17 ? p : NULL;
}
static int live;
static void destroy(void *p) { assert(p); ++live; }
static int32_t some(void *p, int32_t *out, void *r, int64_t pos, int64_t size, int64_t avail,
                    const void *c, int64_t left, int64_t fuzz, int64_t crc, int64_t verb, int64_t phase) {
    assert(c && size == pos+avail && fuzz == 1 && !crc && !verb && phase == 3);
    if (!left || size%23 == 0) return 0;
    if (size%29 == 0) return 1;
    out[0] = avail < 7 ? (int)avail : 7;
    out[1] = 1;
    memset((uint8_t *)r + pos, *(uint8_t *)p ^ *(const uint8_t *)c, out[0]);
    return 1;
}

static void ref(uint8_t *b, unsigned pc, unsigned target, unsigned reg, unsigned distance) {
    put32(b,pc,enc_adrp(reg,pc,target));
    put32(b,pc+distance*4,enc_add_imm(reg,reg,target & 0xfff));
}

void compare(unsigned i) {
    uint8_t *b = make_mod(g_mod);
    unsigned reg = i%30, pc = (i%3 ? FN_DEC : FN_HELP) + (i%64)*4;
    unsigned slot = DATA_OFF + 0x400 + 8*i;
    if (i%2) g_mod->guest_size = 0;
    put64(b,slot,(uintptr_t)(b+(i%13 ? FN_PRTF : DATA_OFF)));
    put32(b,pc,enc_adrp(reg,pc,slot));
    put32(b,pc+4,enc_ldr_uimm(reg,reg,slot & 4095));
    put32(b,pc+8,enc_cbz(reg,pc+8,pc+(i%11 ? 48 : 8)));
    ref(b,pc+12,STR_CPP,reg,1+i%9);
    int expected = oodle_silence_printf(g_mod,FN_DEC);
    uint64_t after;
    memcpy(&after,b+slot,8);
    put64(b,slot,(uintptr_t)(b+(i%13 ? FN_PRTF : DATA_OFF)));
    assert(expected == rust_silence(g_mod,FN_DEC));
    assert(!memcmp(b+slot,&after,8));

    // Direct decoder discovery, including non-adjacent ADD instructions.
    strcpy((char *)b+0x4400,"OodleLZ_Decompress");
    ref(b,FN_DEC+0x800,0x4400,reg,1+i%7);
    if (i%2) {
        b[EH_OFF+3] = i%4 == 1 ? 0x3b : 0x1b;
        for (unsigned j=0;j<3;j++) {
            unsigned off = EH_OFF+12+j*8;
            put32(b,off,(j+1)*0x1000 - (i%4 == 1 ? EH_OFF : off));
        }
    }
    assert(oodle_find(g_mod) == rust_find());
    munmap(b,MOD_SIZE);

    // Without the one-shot export, the two source references surround
    // Create and Destroy. Exercise both 4- and 8-byte unwind table entries.
    b = make_mod(g_mod);
    unsigned legacy = 0x4500, last = 0x2400 + i*4;
    strcpy((char *)b+legacy, "OODLE ERROR : OodleLZ_Decompress: asked to decode Legacy compressor");
    b[EH_OFF+3] = i%2 ? 4 : 3;
    put32(b,EH_OFF+8,4);
    unsigned entries[] = {FN_DEC, 0x1400, FN_HELP, last};
    for (unsigned j=0;j<4;j++) {
        if (i%2) {
            put64(b,EH_OFF+12+j*16,entries[j]);
            put64(b,EH_OFF+20+j*16,0);
        } else {
            put32(b,EH_OFF+12+j*8,entries[j]);
            put32(b,EH_OFF+16+j*8,0);
        }
    }
    ref(b,FN_DEC,STR_CPP,reg,1+i%7);
    ref(b,FN_DEC+0x40,legacy,reg,1+i%7);
    ref(b,last,STR_CPP,reg,1+i%7);
    assert(lzd_find(g_mod) == rust_find());
    munmap(b,MOD_SIZE);

    uint8_t input[64], a[256], z[256], scratch[256];
    for (unsigned k=0;k<64;k++) input[k] = i+k;
    input[0] = i%15 ? 0x8c : 1;
    input[1] = (uint8_t[]){6,10,12,5,99,134,138,140}[i%8];
    int cl = i%64;
    g_lzd = (typeof(g_lzd)){needed,create,destroy,some};
    for (int j=0;j<4;j++) {
        g_dec.oodle = (j&1) ? direct : NULL;
        memset(a,0,sizeof a);
        memset(z,0,sizeof z);
        live=0;
        int64_t got = dec_run(input,cl,a,i,scratch,256,j>>1);
        int count = live;
        live=0;
        assert(rust_run(g_dec.oodle,needed,create,destroy,some,input,cl,z,i,j>>1) == got);
        assert(count == live && !memcmp(a,z,sizeof a));
    }
}
C
} >"$work/check.c"
"${CC:-clang}" -mcpu="$cpu" -O2 $san -I"$host" -Wall -Werror -Wno-unused-function \
    -c "$work/check.c" -o "$work/check.o"

# Append test-only entry points inside the module to exercise private helpers.
cat native/oodle.rs >"$work/check.rs"
cat >>"$work/check.rs" <<'RS'

unsafe extern "C" {
    fn upstream();
    fn use_lz();
    fn compare(i: u32);
    fn reference_job();
    fn reference_serve(late: i32);
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rust_silence(m: *const Module, start: usize) -> i32 {
    let image = unsafe { Image::load(m) };
    image.silence(start, &image.strings(SOURCE, false)).into()
}

#[unsafe(no_mangle)]
extern "C" fn rust_find() -> usize {
    Decoder::find("synthetic").1
}

#[unsafe(no_mangle)]
unsafe extern "C" fn rust_run(
    f: Option<Oodle>,
    size: Size,
    create: Create,
    destroy: Destroy,
    some: DecodeSome,
    c: *const u8,
    cl: usize,
    r: *mut u8,
    rl: usize,
    legacy: i32,
) -> i64 {
    let decoder = f.map_or(Decoder::Stream(size, create, destroy, some), Decoder::Oodle);
    let input = unsafe { slice::from_raw_parts(c, cl) };
    let output = unsafe { slice::from_raw_parts_mut(r, rl) };
    decoder.run(input, output, &mut [0; 256], legacy != 0)
}

fn main() {
    if let Some(side) = env::args().nth(1) {
        unsafe { use_lz() };
        if side == "rust" {
            dm_oodle_serve_maybe(0);
            dm_oodle_serve_maybe(1);
            dm_oodle_job_maybe();
        } else {
            unsafe {
                reference_serve(0);
                reference_serve(1);
                reference_job()
            };
        }
        panic!("expected worker to exit");
    }
    unsafe { upstream() };
    for i in 0..256 {
        unsafe { compare(i) };
    }
    for failed in [false, true] {
        let mut job = File::create(format!("job-{failed}")).unwrap();
        let mut stream = File::create(format!("stream-{failed}")).unwrap();
        job.write_all(b"DMOJ").unwrap();
        job.write_all(&256u32.to_le_bytes()).unwrap();
        for i in 0..256u32 {
            let cl = if failed && i % 17 == 0 { 0 } else { 1 + i % 97 };
            let rl = if failed && i % 23 == 0 {
                0
            } else {
                1 + (i * 29) % 1021
            };
            let legacy = failed && i % 19 == 0;
            let data: Vec<_> = (0..cl).map(|k| (k + i) as u8).collect();
            job.write_all(&cl.to_le_bytes()).unwrap();
            job.write_all(&rl.to_le_bytes()).unwrap();
            job.write_all(&data).unwrap();
            stream.write_all(&u64::from(cl).to_le_bytes()).unwrap();
            stream
                .write_all(&(u64::from(rl) | u64::from(legacy) << 63).to_le_bytes())
                .unwrap();
            stream.write_all(&data).unwrap();
        }
    }
}
RS
rustc "$@" --edition=2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
    "$work/check.rs" -Clink-arg="$work/check.o" -o "$work/check"
cd "$work"
env -i PATH=/usr/bin:/bin ./check 2>log || { tail -15 log; exit 1; }
for failed in false true; do
    expected=0
    if [ "$failed" = true ]; then expected=1; fi
    for side in reference rust; do
        code=0
        env -i PATH=/usr/bin:/bin DM_OODLE_JOB="job-$failed" ./check "$side" 2>"$side.job.log" || code=$?
        test "$code" = "$expected" || { cat "$side.job.log"; exit 1; }
        mv "job-$failed.out" "$side.job"
        code=0
        env -i PATH=/usr/bin:/bin DM_OODLE_SERVE=1 ./check "$side" <"stream-$failed" >"$side.stream" 2>"$side.stream.log" || code=$?
        test "$code" = "$expected" || { cat "$side.stream.log"; exit 1; }
    done
    for file in job job.log stream stream.log; do
        cmp "reference.$file" "rust.$file"
    done
done
echo 'Oodle: 512 images, 1024 codec calls, 512 job and 512 stream records matched C'
