// The Python harness extracts the pinned renderer's original static functions
// into a disposable header. Compare against those exact functions.
#import <Metal/Metal.h>
#include "nvn.h"
#include "nvn_fmt_mtl.h"
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

#define rb_packed_shift ref_rb_packed_shift
#define rgb3_alpha_bits ref_rgb3_alpha_bits
#define rgb3_comp_bytes ref_rgb3_comp_bytes
#define rb_swap_rows ref_rb_swap_rows
#define rgb3_expand_rows ref_rgb3_expand_rows
#define rgb3_pack_rows ref_rgb3_pack_rows
#include "original.h"
#undef rb_packed_shift
#undef rgb3_alpha_bits
#undef rgb3_comp_bytes
#undef rb_swap_rows
#undef rgb3_expand_rows
#undef rgb3_pack_rows
#include "replacement.h"

static uint32_t seed=0xccbb8221;
static unsigned word(void) {
    seed=seed*1664525u+1013904223u;
    return seed;
}

#define CHECK(a) do {if (!(a)) {fprintf(stderr,"failure at line %d, pass %u: %s\n",__LINE__,pass,#a);exit(1);}} while(0)
static void trial(unsigned pass){
    int f=0x19+pass%12;
    int c=rgb3_comp_bytes(f);
    uint32_t alpha=rgb3_alpha_bits(f);
    size_t width=1+(pass%211),rows=1+(word()%7),depth=1+(word()%4);
    size_t pitch=(width+pass%3)*4*c,image=rows*pitch+16;
    size_t dpitch=width*3*c+16,dimage=rows*dpitch+16;
    size_t n=image*depth+32;
    uint8_t *a=malloc(n),*b=malloc(n),*src=malloc(n);
    CHECK(a && b && src);
    for(size_t i=0;i<n;i++) src[i]=(uint8_t)(word()>>16);
    memcpy(a,src,n);memcpy(b,src,n);
    ref_rgb3_expand_rows(a,width,rows,depth,pitch,image,c,alpha);
    rgb3_expand_rows(b,width,rows,depth,pitch,image,c,alpha);
    CHECK(!memcmp(a,b,n));
    size_t bytes=dimage*depth+32;
    uint8_t *p=calloc(1,bytes), *q=calloc(1,bytes);
    CHECK(p && q);
    ref_rgb3_pack_rows(p+1,dpitch,dimage,a,pitch,image,width,rows,depth,c);
    rgb3_pack_rows(q+1,dpitch,dimage,b,pitch,image,width,rows,depth,c);
    CHECK(!memcmp(p,q,bytes));
    for(size_t z=0;z<depth;z++)for(size_t y=0;y<rows;y++)
        CHECK(!memcmp(q+1+z*dimage+y*dpitch,src+z*image+y*pitch,3*width*c));

    int shift=(int[]){4,10,11}[pass%3];
    ref_rb_swap_rows(a,2*width,rows,depth,pitch,image,shift);
    rb_swap_rows(b,2*width,rows,depth,pitch,image,shift);
    CHECK(!memcmp(a,b,n));
    free(p);free(q);free(src);free(a);free(b);
}
enum { W=512,H=128,N=200,PAIRS=7 };
static uint64_t measure(int c,int rust,uint8_t *a,uint8_t *b){
    size_t stride=W*4*c,bytes=stride*H;
    uint64_t start=clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    for(int i=0;i<N;i++){
        if (rust){
            rgb3_expand_rows(a,W,H,1,stride,bytes,c,1);
            rgb3_pack_rows(b,stride,bytes,a,stride,bytes,W,H,1,c);
        } else {
            ref_rgb3_expand_rows(a,W,H,1,stride,bytes,c,1);
            ref_rgb3_pack_rows(b,stride,bytes,a,stride,bytes,W,H,1,c);
        }
        uint8_t *tmp=a;a=b;b=tmp;
    }
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW)-start;
}
static int compare(const void *a,const void *b){
    uint64_t x=*(const uint64_t *)a,y=*(const uint64_t *)b;
    return (x>y)-(x<y);
}
static void benchmark(int c){
    size_t bytes=W*4*c*H;
    uint8_t *a=malloc(bytes),*b=malloc(bytes),*p=calloc(1,bytes),*q=calloc(1,bytes);
    if (!a || !b || !p || !q)exit(1);
    for(size_t i=0;i<bytes;i++)a[i]=b[i]=(uint8_t)(word()>>16);
    uint64_t timings[2][PAIRS];
    for(int i=0;i<PAIRS;i++){
        for (int j=0;j<2;j++) {
            int rust=(i+j)%2;
            timings[rust][i]=measure(c,rust,rust?b:a,rust?q:p);
        }
        if(memcmp(a,b,bytes)||memcmp(p,q,bytes))exit(1);
    }
    for(int i=0;i<2;i++)qsort(timings[i],PAIRS,sizeof(uint64_t),compare);
    double old=timings[0][PAIRS/2]*1e-6,rust=timings[1][PAIRS/2]*1e-6;
    printf("RGB%d: %d pairs of %d round trips at 512x128, median C %.2f ms / Rust %.2f ms (%.2fx)\n",
           c*8,PAIRS,N,old,rust,old/rust);
    free(a);free(b);free(p);free(q);
}
int main(void){
    for(unsigned pass=0;pass<256;pass++){
        CHECK(rb_packed_shift(pass)==ref_rb_packed_shift(pass));
        CHECK(rgb3_comp_bytes(pass)==ref_rgb3_comp_bytes(pass));
        CHECK(rgb3_alpha_bits(pass)==ref_rgb3_alpha_bits(pass));
    }
    for(unsigned pass=0;pass<2400;pass++)trial(pass);
    puts("2400 seeded RGB conversion trials matched");
    benchmark(1);benchmark(2);benchmark(4);
}
