// Compare the linked Rust routines to the pinned C routines on synthetic data.
// Build with texture.sh. No games, Metal device, or private inputs are needed.
#include "nvn_deswizzle.h"
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define REF(f) extern __typeof__(f) ref_##f
REF(nvn_deswizzle);
REF(nvn_deswizzle_from);
REF(nvn_deswizzle_region);
REF(nvn_deswizzle_pick);
REF(nvn_deswizzle_geom);
REF(nvn_deswizzle_visit);
REF(nvn_deswizzle_tile);
REF(nvn_deswizzle_tile_3d);
REF(nvn_swizzle);
REF(nvn_bl_offset);

static uint32_t state = 0x1767912;
static uint32_t next(void) {
    state ^= state << 13;
    state ^= state >> 17;
    state ^= state << 5;
    return state;
}
static void fill(uint8_t *p, size_t len) {
    for (size_t i = 0; i < len; ++i) p[i] = next();
}
static void match(uint8_t *a, uint8_t *b, size_t len) {
    assert(!memcmp(a, b, len));
    memset(a, 0xcd, len);
    memset(b, 0xcd, len);
}

struct visits { const uint8_t *base; size_t count, trace, stop; };
static int visit(const uint8_t *p, size_t len, void *data) {
    struct visits *v = data;
    v->trace = v->trace * 31 + (size_t)(p - v->base) * 17 + len;
    return ++v->count == v->stop;
}

static void trial(unsigned i) {
    const int formats[] = {1,10,0x19,0x25,0x29,0x42,0x4d,0x50,0x8b};
    nvn_texdesc d = {
        .target = i % 3 + 1, .format = formats[next() % 9],
        .flags = (i & 4) ? 0x20 : 0, .gob_order = i & 1,
        .width = 1 + next() % 483, .height = 1 + next() % 189,
        .depth = 1 + next() % 5, .levels = 1 + next() % 4,
        .pkg_layout = (i & 8) ? 1 + next() % 4 : 0
    };
    if (d.target == 3) d.target = 4; // array
    nvn_texlayout layout;
    nvn_tex_layout(&d, &layout);
    unsigned level = next() % d.levels, layer = next() % layout.layers;
    uint32_t r[6], g[6];
    uint64_t rb, base;
    assert(!ref_nvn_deswizzle_geom(&d,level,layer,r,r+1,r+2,&rb,r+3,r+4,r+5));
    assert(!nvn_deswizzle_geom(&d,level,layer,g,g+1,g+2,&base,g+3,g+4,g+5));
    assert(base == rb && !memcmp(r,g,sizeof(g)));
    uint32_t w=g[0], h=g[1], nz=g[2], th=g[3], td=g[4];
    size_t pitch=w+next()%25, image=pitch*h, capacity=image*nz+48;
    size_t storage=layout.size+48;
    uint8_t *src=malloc(storage), *lin=malloc(capacity);
    size_t n=capacity>storage?capacity:storage;
    if (n<65584) n=65584;
    uint8_t *a=malloc(n), *b=malloc(n);
    assert(a && b && src && lin);
    fill(src,storage); fill(lin,capacity);
    memset(a,0xcd,n); memset(b,0xcd,n);
    assert(!ref_nvn_swizzle(&d,level,layer,lin+1,pitch,a+3));
    assert(!nvn_swizzle(&d,level,layer,lin+1,pitch,b+3));
    match(a,b,n);
    assert(!ref_nvn_deswizzle(&d,level,layer,src+1,a+3,pitch));
    assert(!nvn_deswizzle(&d,level,layer,src+1,b+3,pitch));
    match(a,b,n);
    assert(!ref_nvn_deswizzle_from(&d,level,layer,src+base,base,a,pitch));
    assert(!nvn_deswizzle_from(&d,level,layer,src+base,base,b,pitch));
    match(a,b,n);
    uint32_t x=next()%w, y=next()%h, z=next()%nz;
    uint32_t rw=1+next()%(w-x), rh=1+next()%(h-y), rz=1+next()%(nz-z);
    assert(!ref_nvn_deswizzle_region(&d,level,layer,src,x,y,z,rw,rh,rz,a,pitch,image));
    assert(!nvn_deswizzle_region(&d,level,layer,src,x,y,z,rw,rh,rz,b,pitch,image));
    match(a,b,n);
    assert(ref_nvn_bl_offset(x,y,z,w,h,th,td,d.gob_order)==nvn_bl_offset(x,y,z,w,h,th,td,d.gob_order));
    struct visits one={src,0,0,i%7}, two=one;
    assert(ref_nvn_deswizzle_visit(&d,level,layer,src,visit,&one)==nvn_deswizzle_visit(&d,level,layer,src,visit,&two));
    assert(one.count==two.count && one.trace==two.trace);
    unsigned step=1+next()%7, nx=w/g[5]/step+1, ny=h/step+1;
    // An extra sample on each edge exercises the clamp without overflowing output.
    if ((size_t)nx*ny*g[5]<=n) {
        assert(ref_nvn_deswizzle_pick(&d,level,layer,src,step,a,nx,ny)==nvn_deswizzle_pick(&d,level,layer,src,step,b,nx,ny));
        match(a,b,n);
    }
    if (th+td<=7) {
        uint8_t tile[65536]; fill(tile,sizeof(tile));
        uint32_t tw=8192>>(th+td), tpl=tw*(8<<th), tx=x/tw, ty=y/(8<<th), tz=z/(1<<td);
        if(d.target==2){
            assert(!ref_nvn_deswizzle_tile_3d(&d,level,tx,ty,tz,tile,a,tw,tpl,r,r+1,r+2));
            assert(!nvn_deswizzle_tile_3d(&d,level,tx,ty,tz,tile,b,tw,tpl,g,g+1,g+2));
            assert(r[2]==g[2]);
        } else {
            assert(!ref_nvn_deswizzle_tile(&d,level,tx,ty,tile,a,tw,r,r+1));
            assert(!nvn_deswizzle_tile(&d,level,tx,ty,tile,b,tw,g,g+1));
        }
        assert(r[0]==g[0] && r[1]==g[1]);
        match(a,b,n);
    }
    free(src);free(lin);free(a);free(b);
}

static void invalid(void) {
    nvn_texdesc d={.target=1,.format=0x25,.width=32,.height=32,.levels=1};
    uint8_t src[4096]={0}, dst[4096]={0};
    uint32_t w,h;
    assert(nvn_deswizzle(&d,0,0,src,dst,SIZE_MAX)==-1);
    assert(nvn_deswizzle(&d,0,0,NULL,dst,128)==-1);
    assert(nvn_deswizzle(NULL,0,0,src,dst,128)==-1);
    assert(nvn_deswizzle_region(&d,0,0,src,UINT32_MAX,0,0,9,3,1,dst,128,0)==-1);
    assert(nvn_deswizzle_from(&d,0,0,src,1,dst,128)==-1);
    assert(nvn_deswizzle_visit(&d,0,0,src,NULL,NULL)==-1);
    assert(!nvn_deswizzle_tile(&d,0,UINT32_MAX,0,src,dst,128,&w,&h) && !w && !h);
    assert(nvn_bl_offset(0,0,0,32,8,32,0,0)==UINT64_MAX);
    assert(nvn_bl_offset(0,0,UINT32_MAX,UINT32_MAX,UINT32_MAX,15,15,0)==UINT64_MAX);
    assert(nvn_deswizzle(&d,0,0,src,src,128)==-1);
    assert(nvn_swizzle(&d,0,0,src,128,src+32)==-1);
    assert(nvn_deswizzle_pick(&d,0,0,src,1,dst,UINT32_MAX,UINT32_MAX)==-1);
    assert(nvn_deswizzle_pick(&d,0,0,src,1,src+8,1,1)==-1);
    assert(nvn_deswizzle(&d,0,0,(void *)(UINTPTR_MAX-32),dst,128)==-1);
    assert(nvn_deswizzle(&d,0,0,src,(void *)(UINTPTR_MAX-32),128)==-1);
    d.target=2;
    d.depth=2;
    assert(nvn_deswizzle_region(&d,0,0,src,0,0,0,16,4,2,dst,16,63)==-1);
    assert(nvn_deswizzle_region(&d,0,0,src,0,0,0,16,4,2,dst,16,SIZE_MAX)==-1);
    d.levels=UINT32_MAX;
    assert(nvn_deswizzle(&d,0,0,src,dst,128)==-1);
}

static int compare(const void *a,const void *b) {
    uint64_t x=*(const uint64_t*)a,y=*(const uint64_t*)b;
    return (x>y)-(x<y);
}
enum { N=200 };
static void bench(int width, int height, unsigned order) {
    nvn_texdesc d={.target=1,.format=0x25,.width=width,.height=height,.levels=1,.gob_order=order};
    nvn_texlayout l; nvn_tex_layout(&d,&l);
    size_t bytes=width*height*4;
    uint8_t *src=malloc(l.size), *dst=malloc(bytes);
    assert(src && dst); fill(src,l.size);
    uint64_t ns[2][N];
    for(int i=-8;i<N;++i) for(int j=0;j<2;++j) {
        int rust=(i+j)&1;
        uint64_t before=clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
        int err=(rust?nvn_deswizzle:ref_nvn_deswizzle)(&d,0,0,src,dst,width*4);
        uint64_t elapsed=clock_gettime_nsec_np(CLOCK_UPTIME_RAW)-before;
        assert(!err);
        if(i>=0) ns[rust][i]=elapsed;
    }
    for(int j=0;j<2;++j) qsort(ns[j],N,sizeof(uint64_t),compare);
    printf("RGBA8 %dx%d order %u, %d paired iterations, median C %.2f us, Rust %.2f us, %.2fx\n",
           width,height,order,N,ns[0][N/2]/1e3,ns[1][N/2]/1e3,(double)ns[0][N/2]/ns[1][N/2]);
    free(src);free(dst);
}
int main(void) {
    invalid();
    for(unsigned i=0;i<400;++i) trial(i);
    puts("400 deterministic texture transfer trials passed");
    bench(1920,1080,0); bench(1920,1080,1); bench(1024,1024,0); bench(253,129,1);
}
