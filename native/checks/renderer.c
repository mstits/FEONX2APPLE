// The original inline functions are compiled with a separate prefix.
#include "nvn_present_history.h"
#include "nvn_aniso.h"
#include "reference.h"
#include <assert.h>
#include <stdio.h>

typedef struct { size_t from, real, len, relative; } feo_alias;
extern int feo_rows_plan(uintptr_t, size_t, size_t, size_t, size_t, feo_alias *);

static uint32_t seed=0x75837452;
static unsigned random_u32(void) {
    seed ^= seed<<13; seed ^= seed>>17; seed ^= seed<<5;
    return seed;
}

static void history(void) {
    nvn_present_history x=NVN_PRESENT_HISTORY_INIT, y=NVN_PRESENT_HISTORY_INIT;
    for (int i=0;i<4096;i++) {
        // Late callbacks, re-used tickets and stale generations.
        uint64_t ticket=random_u32()%5096;
        double time=i%11==0?-2:i%17==0?-1:i/120.0;
        nvn_link_time msg={ticket,time,(double)i,(double)(i/2),i%4};
        ref_nvn_present_history_put(&x,ticket,time);
        nvn_present_history_put(&y,ticket,time);
        ref_nvn_link_history_put(&x,msg);
        nvn_link_history_put(&y,msg);
        ref_nvn_queue_history_put(&x,ticket,0.5*i);
        nvn_queue_history_put(&y,ticket,0.5*i);
        uint64_t n=i%7?ticket:random_u32()%5096;
        uint64_t since=random_u32()%5096;
        assert(ref_nvn_present_history_get(&x,n)==nvn_present_history_get(&y,n));
        double before,after,prev,next;
        ref_nvn_present_history_pacing(&x,n,since,&before,&prev);
        nvn_present_history_pacing(&y,n,since,&after,&next);
        assert(before==after && prev==next);
        nvn_link_time a={0},b={0};
        assert(ref_nvn_link_history_get(&x,n,&a)==nvn_link_history_get(&y,n,&b));
        assert(a.n==b.n && a.target==b.target && a.lead_ms==b.lead_ms && a.gap_ms==b.gap_ms && a.ticks==b.ticks);
        assert(ref_nvn_queue_history_get(&x,n,&before)==nvn_queue_history_get(&y,n,&after));
        assert(before==after);
    }
    assert(!pthread_mutex_destroy(&x.mutex));
    assert(!pthread_mutex_destroy(&y.mutex));
}

static void sampling(void) {
    for (unsigned i=0;i<256;i++) {
        unsigned mode=random_u32()%6,mag=random_u32()%2,cmp=i%5==0,reduction=i%7==0;
        float lo=(int)(random_u32()%8)-3, hi=random_u32()%12, aniso=i%17;
        unsigned floor=i%19, levels=random_u32()%8;
        assert(ref_nvn_aniso_floor(mode,mag,cmp,reduction,lo,hi,aniso,floor)
               ==nvn_aniso_floor(mode,mag,cmp,reduction,lo,hi,aniso,floor));
        assert(ref_nvn_aniso_tex(levels)==nvn_aniso_tex(levels));
        size_t pg=i%2?16384:4096, length=1+random_u32()%1048576, off=random_u32()%length;
        size_t need=1+random_u32()%1048576, from=4096*pg;
        feo_alias plan;
        assert(feo_rows_plan(from,length,off,need,pg,&plan));
        size_t low=(off/pg)*pg, gap=off-low;
        size_t real=((length-low+pg-1)/pg)*pg, len=((gap+need+pg-1)/pg)*pg;
        assert(plan.from==from+low && plan.len==len && plan.relative==gap);
        assert(plan.real==(real<len?real:len));
    }
}

int main(void) {
    for (int i=0;i<200;i++) {history(); sampling();}
    const char *inputs[]={NULL,"","-2","  +16","\v8","8x","2 ","00002","0x10","1234567890123456789012345","17","16","1"};
    for(unsigned i=0;i<sizeof inputs/sizeof *inputs;i++)
        assert(ref_nvn_aniso_env(inputs[i])==nvn_aniso_env(inputs[i]));
    feo_alias plan;
    assert(!feo_rows_plan(0,1,0,1,4096,&plan));
    assert(!feo_rows_plan(1,100,0,2,4096,&plan));
    assert(!feo_rows_plan(4096,100,100,2,4096,&plan));
    assert(!feo_rows_plan(4096,100,3,SIZE_MAX,4096,&plan));
    assert(!feo_rows_plan(4096,SIZE_MAX,0,2,4096,&plan));
    assert(!feo_rows_plan(UINTPTR_MAX-4095,4096,0,1,4096,&plan));
    assert(!feo_rows_plan(4096,100,0,1,0,&plan));
    assert(!feo_rows_plan(4096,100,0,1,3,&plan));
    printf("200 renderer sequences passed: 819200 frame records and 51200 sampler and row plans\n");
}
