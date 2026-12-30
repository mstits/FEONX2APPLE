// Differential check for the layout ABI. Build via layout.sh.
// The reference object is compiled from the locally synced, unmodified engine.
#include "nvn_tex.h"
#include <inttypes.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define REFERENCE(name) extern __typeof__(name) ref_##name
REFERENCE(g_nvn_fmt_lut);
REFERENCE(nvn_tex_layout);
REFERENCE(nvn_tex_data_size);
REFERENCE(nvn_tex_storage_class);
REFERENCE(nvn_tex_level_gobs);
REFERENCE(nvn_tex_level_offset);
REFERENCE(nvn_tex_level_tiles);
REFERENCE(nvn_tex_sparse_tiles);
REFERENCE(nvn_tbuf_rows);

static uint32_t state=0xa12c9e4b;
static uint32_t random_word(void) {
    state ^= state<<13;
    state ^= state>>17;
    state ^= state<<5;
    return state;
}
#define PICK(a) a[random_word()%(sizeof(a)/sizeof(*a))]

static nvn_texdesc input(unsigned i) {
    static const int flags[] = {0, 4, 8, 16, 0x20, 0x28, 0x40, 0x44, 0x200, 0x2000, 0x2200, 0x208};
    static const int samples[] = {0, 1, 2, 4, 8};
    // Includes zero-sized layers and partially packed resources. Keep shifts
    // and products representable in the C oracle.
    nvn_texdesc d={0};
    d.target=(int)(random_word()%11);
    d.format=(int)(i%260)-2;
    d.flags=PICK(flags);
    d.samples=PICK(samples);
    d.width=random_word()%16385;
    d.height=random_word()%8193;
    d.depth=random_word()%513;
    d.levels=random_word()%16;
    if (i%3==0) d.pkg_layout=(uint16_t)(1+(random_word()&0xfff));
    if (i%5==0) d.stride=random_word()%32768;
    if (i%7==0) d.height=0;
    if (i%11==0) d.depth=0;
    if (i%17==0) d.width=0;
    d.gob_order=i&1;
    return d;
}

#define REQUIRE(condition) do { if (!(condition)) { \
    fprintf(stderr,"trial %u level %u: %s (target %d fmt %d flags %x samples %d %ux%ux%u levels %u stride %u package %x)\n", \
        i,l,#condition,d.target,d.format,d.flags,d.samples,d.width,d.height,d.depth,d.levels,d.stride,d.pkg_layout); \
    exit(1); \
} } while(0)

static void check(unsigned i) {
    nvn_texdesc d=input(i);
    unsigned l=0;
    nvn_texlayout a,b;
    nvn_tex_layout(&d,&a);
    ref_nvn_tex_layout(&d,&b);
    REQUIRE(a.size==b.size && a.layer_size==b.layer_size);
    REQUIRE(a.align==b.align && a.layers==b.layers && a.bpb==b.bpb);
    REQUIRE(a.tileH==b.tileH && a.tileD==b.tileD);
    REQUIRE(nvn_tex_data_size(&a)==ref_nvn_tex_data_size(&b));
    for (int gen=0;gen<2;gen++)
        REQUIRE(nvn_tex_storage_class(&d,gen)==ref_nvn_tex_storage_class(&d,gen));

    uint32_t u[3],v[3];
    REQUIRE(nvn_tex_sparse_tiles(&d,u,u+1,u+2)==ref_nvn_tex_sparse_tiles(&d,v,v+1,v+2));
    REQUIRE(memcmp(u,v,sizeof u)==0);
    for (l=0;l<=d.levels;l++) {
        REQUIRE(nvn_tex_level_gobs(&d,l)==ref_nvn_tex_level_gobs(&d,l));
        REQUIRE(nvn_tex_level_offset(&d,l)==ref_nvn_tex_level_offset(&d,l));
        nvn_tex_level_tiles(&d,l,u,u+1);
        ref_nvn_tex_level_tiles(&d,l,v,v+1);
        REQUIRE(u[0]==v[0] && u[1]==v[1]);
    }
    const uint64_t n=random_word();
    const uint32_t align=random_word()%257;
    REQUIRE(nvn_tbuf_rows(n,a.bpb,align,u,u+1,u+2)==ref_nvn_tbuf_rows(n,b.bpb,align,v,v+1,v+2));
    REQUIRE(memcmp(u,v,sizeof u)==0);
}

// Measure identical lookup work on synthetic mip chains. Compare medians of
// alternating runs to reduce order bias from frequency changes.
enum { BATCH=1024, REPEATS=200, PAIRS=9 };
static nvn_texdesc bench[BATCH];
static volatile uint64_t sink;
static double measure(int rust, int layout_only) {
    uint64_t sum=0;
    const uint64_t start=clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    for (unsigned pass=0;pass<REPEATS;pass++) {
        for (unsigned i=0;i<BATCH;i++) {
            const nvn_texdesc *d=bench+i;
            unsigned level=(pass+i)%d->levels;
            nvn_texlayout layout;
            uint32_t h,z;
            if (rust) {
                nvn_tex_layout(d,&layout);
                if (!layout_only) {
                    nvn_tex_level_tiles(d,level,&h,&z);
                    sum+=h+z+nvn_tex_level_gobs(d,level)+nvn_tex_level_offset(d,level);
                }
            } else {
                ref_nvn_tex_layout(d,&layout);
                if (!layout_only) {
                    ref_nvn_tex_level_tiles(d,level,&h,&z);
                    sum+=h+z+ref_nvn_tex_level_gobs(d,level)+ref_nvn_tex_level_offset(d,level);
                }
            }
            sum+=layout.size;
        }
    }
    sink=sum;
    return (double)(clock_gettime_nsec_np(CLOCK_UPTIME_RAW)-start)/(REPEATS*BATCH);
}
static int compare(const void *a,const void *b) {
    double x=*(const double *)a,y=*(const double *)b;
    return (x>y)-(x<y);
}
static void benchmark(int layout_only) {
    double c[PAIRS],rust[PAIRS];
    for (unsigned i=0;i<PAIRS;i++) {
        double first=measure(i%2,layout_only);
        uint64_t prior=sink;
        double second=measure(1-i%2,layout_only);
        if (prior!=sink) { fputs("benchmark checksum mismatch\n",stderr); exit(1); }
        c[i]=(i%2)?second:first;
        rust[i]=(i%2)?first:second;
    }
    qsort(c,PAIRS,sizeof(double),compare);
    qsort(rust,PAIRS,sizeof(double),compare);
    printf("layout%s, %u pairs of %u calls, median C %.2f ns, Rust %.2f ns, %.2fx\n",
        layout_only?"":" + level queries",PAIRS,REPEATS*BATCH,c[PAIRS/2],rust[PAIRS/2],c[PAIRS/2]/rust[PAIRS/2]);
}
int main(void) {
    if (memcmp(g_nvn_fmt_lut,ref_g_nvn_fmt_lut,sizeof g_nvn_fmt_lut)) return 1;
    for (unsigned i=0;i<100000;i++) check(i);
    puts("layout: all 256 formats and 100000 descriptors matched");
    static const int formats[]={1,0x25,0x33,0x41,0x49,0x50,0x7d,0x8b,0x9c};
    static const int targets[]={1,1,1,2,4,8};
    static const int flags[]={0,0,0,0x8,0x20,0x200};
    for(unsigned i=0;i<BATCH;i++){
        nvn_texdesc *d=bench+i;
        d->target=PICK(targets);
        d->format=PICK(formats);
        d->flags=PICK(flags);
        d->width=32u<<(random_word()%8);
        d->height=32u<<(random_word()%8);
        d->depth=1u<<(random_word()%6);
        d->levels=1+random_word()%12;
    }
    benchmark(1);
    benchmark(0);
    return 0;
}
