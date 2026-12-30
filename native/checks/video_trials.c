// C reference functions come from the synchronized, unmodified host at test time.
#include <arm_neon.h>
#include <assert.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>
#include "hle_movie_yuv.h"
#include "reference.h"

enum { RUNS=200 };
static uint32_t seed=197;
static uint32_t next(void) { return seed=1664525*seed+1013904223; }

static vpx_image_t image(unsigned w, unsigned h, unsigned padding) {
    vpx_image_t im = {.d_w=w,.d_h=h,.fmt=VPX_IMG_FMT_I420};
    for (int i=0;i<3;i++) {
        im.stride[i] = (i ? (w+1)/2 : w)+padding;
        size_t size=im.stride[i]*(i ? (h+1)/2 : h);
        im.planes[i] = malloc(size);
        assert(im.planes[i]);
        for (size_t j=0;j<size;j++) im.planes[i][j]=(uint8_t)(next()>>24);
    }
    return im;
}
static void release(vpx_image_t *im) {
    for (int i=0;i<3;i++) free(im->planes[i]);
}

static void trial(unsigned n, unsigned full, unsigned cs) {
    int sw = 1+next()%179, sh = 1+next()%129;
    int w = n<36 ? n+1 : 1+next()%225, h = n%20==0 ? 720 : 1+next()%157;
    if (n%5==0) {sw=w;sh=h;}
    vpx_image_t im=image(sw,sh,n%17);
    im.cs=cs; im.range=full;
    feo_picture pic=feo_movie_view(&im,h);
    int pitch=4*w+n%41;
    size_t bytes=(size_t)pitch*h+64;
    uint8_t *ref=malloc(bytes),*actual=malloc(bytes),*strided=malloc(bytes);
    assert(ref&&actual&&strided);
    memset(ref,0x42,bytes); memset(actual,0x42,bytes); memset(strided,0x42,bytes);
    ref_rgba(&im,ref,w,h);
    md_rgba(&im,actual,w,h);
    assert(!memcmp(actual,ref,bytes));
    feo_video_rgba(&pic,strided,w,h,pitch);
    for (int y=0;y<h;y++) {
        assert(!memcmp(strided+y*pitch,ref+y*w*4,w*4));
        for(int i=4*w;i<pitch;i++) assert(strided[y*pitch+i]==0x42);
    }
    memset(ref,0x42,bytes); memset(actual,0x42,bytes); memset(strided,0x42,bytes);
    if (!(w%2 || h%2)) ref_nv12(&im,ref,w,h);
    else {
        // The original vector path can write a partial UV pair past odd
        // widths. Model complete pairs only and neutralize trailing bytes.
        memset(ref,16,w*h); memset(ref+w*h,128,w*h/2);
        for(int y=0;y<h&&y<sh;y++) memcpy(ref+y*w,im.planes[0]+y*im.stride[0],sw<w?sw:w);
        for(int y=0;y<h/2&&y<(sh+1)/2;y++)
            for(int x=0;x<w/2&&x<(sw+1)/2;x++)
                for(int c=1;c<=2;c++)
                    ref[w*h+y*w+2*x+c-1]=im.planes[c][y*im.stride[c]+x];
    }
    md_nv12(&im,actual,w,h);
    assert(!memcmp(actual,ref,bytes));
    feo_video_nv12(&pic,strided,strided+w*h+16,w,h);
    assert(!memcmp(strided,ref,w*h));
    assert(!memcmp(strided+w*h+16,ref+w*h,w*h/2));
    for(int i=0;i<16;i++) assert(strided[w*h+i]==0x42);
    release(&im); free(ref); free(actual); free(strided);
}

static int cmp(const void *a,const void *b){
    uint64_t x=*(const uint64_t*)a,y=*(const uint64_t*)b;
    return (x>y)-(x<y);
}

static void benchmark(int rgba, unsigned padding) {
    const int w=1920,h=1080;
    vpx_image_t im=image(w,h,padding);
    uint64_t times[2][RUNS];
    size_t size=rgba?w*h*4:w*h*3/2;
    uint8_t *outputs[]={malloc(size),malloc(size)};
    for(int i=0;i<RUNS;i++) {
        for(int j=0;j<2;j++) {
            int r=j^(i&1);
            uint64_t start=clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
            if(rgba) (r?md_rgba:ref_rgba)(&im,outputs[r],w,h);
            else (r?md_nv12:ref_nv12)(&im,outputs[r],w,h);
            times[r][i]=clock_gettime_nsec_np(CLOCK_UPTIME_RAW)-start;
        }
    }
    assert(!memcmp(outputs[0],outputs[1],size));
    for(int i=0;i<2;i++){
        qsort(times[i],RUNS,sizeof(uint64_t),cmp);
        free(outputs[i]);
    }
    printf("1080p %s, padding %u, 200 alternating pairs, median us/frame C %.2f Rust %.2f\n",
           rgba?"RGBA":"NV12",padding,times[0][RUNS/2]/1000.,times[1][RUNS/2]/1000.);
    release(&im);
}

static void check_edges(void) {
    vpx_image_t im=image(31,5,4);
    feo_picture p=feo_movie_view(&im,5);
    uint8_t rgba[31*5*4], upside[31*5*4];
    md_rgba(&im,rgba,31,5);
    for(int j=0;j<3;j++) {
        p.planes[j]+=p.stride[j]*(j==0?4:2);
        p.stride[j]=-p.stride[j];
    }
    uint8_t uv[31*5/2+2],y[31*5];
    memset(uv,0x42,sizeof uv);
    feo_video_nv12(&p,y,uv,31,5);
    for(int j=0;j<5;j++) assert(!memcmp(y+j*31,im.planes[0]+(4-j)*im.stride[0],31));
    assert(uv[sizeof uv-1]==0x42 && uv[sizeof uv-2]==0x42);
    feo_video_rgba(&p,upside,31,5,31*4);
    assert(!memcmp(upside,rgba+31*4*4,31*4));
    p.stride[1]=8;
    memset(upside,0x42,sizeof upside);
    feo_video_rgba(&p,upside,31,5,31*4);
    for(size_t i=0;i<sizeof upside;i++) assert(upside[i]==0x42);
    release(&im);
}

int main(void) {
    check_edges();
    for(unsigned full=0;full<2;full++)
        for(unsigned cs=0;cs<3;cs++)
            for(unsigned i=0;i<RUNS;i++) trial(i,full,cs);
    puts("1200 YUV conversion and row-padding trials passed");
    benchmark(1,32); benchmark(0,32); benchmark(0,0);
}
