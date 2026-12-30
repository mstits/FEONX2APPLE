#include "nvn_geometry.h"
#include <stdio.h>
#include <stdlib.h>
#include <time.h>
#define REF(name) extern __typeof__(name) ref_##name
REF(nvn_expand_primitive);
REF(nvn_quad_strip_emit);
REF(nvn_quad_strip_triangles);
REF(nvn_geo_topology);
REF(nvn_geo_width);
REF(nvn_geo_assemble);
REF(nvn_geo_compact_map);
REF(nvn_geo_capture_runs);

static uint32_t random_word(void) {
    static uint32_t state=45273;
    state^=state<<13;
    state^=state>>17;
    state^=state<<5;
    return state;
}
enum { TRIALS=200, MAX=512, CAP=4*MAX+8 };
static unsigned pass;
#define CHECK(x) do { if (!(x)) { fprintf(stderr,"pass %u: %s at line %d\n",pass,#x,__LINE__); exit(1); } } while(0)

static void trial(unsigned trial){
    size_t n=trial<12?trial:random_word()%MAX;
    uint32_t input[MAX],ids[MAX],map[MAX],a[CAP],b[CAP];
    uint8_t raw[sizeof(input)+1];
    uint32_t marker=trial%31;
    for(size_t i=0;i<n;i++) {
        input[i]=(random_word()%6)?random_word():marker;
        ids[i]=i*2+(i/17);
    }
    memset(a,0x55,sizeof a);
    memset(b,0x55,sizeof b);
    CHECK(nvn_quad_strip_triangles(n)==ref_nvn_quad_strip_triangles(n));
    nvn_quad_strip_emit(a,1,3,7,11);
    ref_nvn_quad_strip_emit(b,1,3,7,11);
    CHECK(!memcmp(a,b,sizeof a));
    CHECK(nvn_geo_capture_runs(ids,n)==ref_nvn_geo_capture_runs(ids,n));
    for (size_t i=0;i<n;i++) map[i]=ids[random_word()%n]-marker;
    if(n && trial%3==0)map[n/2]=UINT32_MAX-marker;
    CHECK(nvn_geo_compact_map(map,n,marker,ids,n,a)==ref_nvn_geo_compact_map(map,n,marker,ids,n,b));
    CHECK(!memcmp(a,b,sizeof a));
    for(int restart=0;restart<=1;restart++){
        for(int prim=-1;prim<=13;prim++){
            CHECK(nvn_geo_topology(prim)==ref_nvn_geo_topology(prim));
            CHECK(nvn_geo_width(prim)==ref_nvn_geo_width(prim));
            size_t expected=ref_nvn_geo_assemble(prim,input,n,restart,marker,NULL,0);
            CHECK(expected==nvn_geo_assemble(prim,input,n,restart,marker,NULL,0));
            if (expected && expected!=SIZE_MAX){
                memset(a,0xaa,sizeof a);memset(b,0xaa,sizeof b);
                CHECK(nvn_geo_assemble(prim,input,n,restart,marker,a,expected-1)==SIZE_MAX);
                CHECK(!memcmp(a,b,sizeof a));
            }
            CHECK(nvn_geo_assemble(prim,input,n,restart,marker,a,CAP)==expected);
            CHECK(ref_nvn_geo_assemble(prim,input,n,restart,marker,b,CAP)==expected);
            CHECK(!memcmp(a,b,sizeof a));
        }
        for (int bytes=0;bytes<=4;bytes=bytes?bytes*2:1){
            if(bytes)for(size_t i=0;i<n;i++)memcpy(raw+1+i*bytes,&input[i],bytes);
            const uint8_t *src=bytes?raw+1:NULL;
            for(unsigned prim=4;prim<=8;prim++){
                memset(a,0x21,sizeof a);memset(b,0x21,sizeof b);
                CHECK(nvn_expand_primitive(a,src,n,bytes,prim,restart,marker)==
                      ref_nvn_expand_primitive(b,src,n,bytes,prim,restart,marker));
                CHECK(!memcmp(a,b,sizeof a));
            }
        }
    }
}
enum { N=8192, ROUNDS=7 };
static uint64_t time_run(int rust,const uint32_t *input,uint32_t *out){
    uint64_t t=clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
    for (unsigned i=0;i<TRIALS;i++){
        int prim=(int[]){2,3,5,6,7,8,11}[i%7];
        size_t n=rust?nvn_geo_assemble(prim,input,N,i%2,UINT32_MAX,out,4*N)
                     :ref_nvn_geo_assemble(prim,input,N,i%2,UINT32_MAX,out,4*N);
        CHECK(n!=SIZE_MAX);
    }
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW)-t;
}
static int compare(const void *a,const void *b){
    uint64_t x=*(const uint64_t *)a,y=*(const uint64_t *)b;
    return (x>y)-(x<y);
}
int main(void){
    for(pass=0;pass<TRIALS;pass++)trial(pass);
    CHECK(nvn_geo_assemble(6,NULL,SIZE_MAX,0,0,NULL,0)==SIZE_MAX);
    CHECK(nvn_geo_assemble(7,NULL,123,1,0,NULL,0)==SIZE_MAX);
    puts("200 passes, 6000 geometry draws, 8000 expansions and 200 compact maps matched");
    static uint32_t input[N],a[4*N],b[4*N];
    for (int i=0;i<N;i++) input[i]=(i%127)?random_word():UINT32_MAX;
    uint64_t times[2][ROUNDS];
    for(int i=0;i<ROUNDS;i++){
        for(int j=0;j<2;j++){
            int rust=(i+j)%2;
            times[rust][i]=time_run(rust,input,rust?b:a);
        }
        CHECK(!memcmp(a,b,sizeof a));
    }
    for(int i=0;i<2;i++) qsort(times[i],ROUNDS,sizeof(uint64_t),compare);
    double c=times[0][ROUNDS/2]*1e-6,rust=times[1][ROUNDS/2]*1e-6;
    printf("%d pairs of %d draws (%d indices each): median C %.2f ms, Rust %.2f ms (%.2fx)\n",ROUNDS,TRIALS,N,c,rust,c/rust);
}
