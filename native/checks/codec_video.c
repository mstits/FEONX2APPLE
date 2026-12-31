// SPDX-License-Identifier: MIT
// Public ABI comparison. Each side sees the same typed calls, including
// indirect results, generation handles by value, and arguments after x7.
#include "hle.h"
#include "hle_movie_vt.h"
#include "hle_movie_yuv.h"
#include "vpx/vp8dx.h"
#include <arm_neon.h>
#include <assert.h>
#include <stdatomic.h>
#include <stdbool.h>
#include "movie.inc"
#include "frames.inc"
typedef struct { uint16_t w,h; uint32_t fmt,mode,magic,pad[2]; } cv_pref;
typedef struct { uint32_t magic,dec,idx,gen; } cv_sync;
#define FEO(cb,s,r,t,args) static t (*cb) args;
#include "entries.inc"
#undef FEO
_Static_assert(sizeof(vpx_codec_ctx_t)==56 && offsetof(vpx_image_t,planes)==48 &&
               offsetof(vpx_image_t,stride)==80 && offsetof(vpx_image_t,d_w)==24,"vpx ABI");
extern void dm_codec_video_stop_all(void), dm_codec_video_teardown_post(void);
extern uint32_t dm_native_image_blank(uint32_t,uint32_t);
extern void dm_native_image_blank_free(uint32_t);
extern int dm_native_image(uint32_t,uint8_t **,uint64_t *,uint32_t *,uint32_t *,uint32_t *);
__thread _Atomic int dm_host_work;
// Alternate between a simulated guest stack and direct host calls.
// ASan manages its own stacks, so keep that run on the direct path.
static _Thread_local int guest_stack;
int dm_guest_as_contains(uintptr_t p) {
    if (!guest_stack || __has_feature(address_sanitizer)) return 0;
    pthread_t thread=pthread_self();
    uintptr_t top=(uintptr_t)pthread_get_stackaddr_np(thread);
    return p<top && p>=top-pthread_get_stacksize_np(thread);
}
uint64_t now_ns(void) { return 7; }
void dm_host_helper_qos(qos_class_t q) { assert(q == QOS_CLASS_USER_INITIATED); }
static atomic_int pictures, stops;
void dm_movie_picture(const void *d,const char *lib,int64_t ts,int hz,uint64_t ns) {
    assert(d && !strcmp(lib,"nn::codec") && !hz && !ns);
    atomic_fetch_add(&pictures,1);
}
void dm_movie_stopped(const void *d) { assert(d); atomic_fetch_add(&stops,1); }
void hle_bind_system_event(void *p,int automatic) { assert(!automatic); atomic_init((_Atomic int *)p,0); }
void hle_signal_system_event(void *p) { atomic_store((_Atomic int *)p,1); }
void hle_clear_system_event(void *p) { atomic_store((_Atomic int *)p,0); }
static uint32_t status(void *p) { return 0x100 | atomic_load((_Atomic int *)p); }
static void holder(void **out,void *e) { *out=e; }
void *guest_sym(const char *s) {
    if (!strcmp(s,"_ZN2nn2os18DestroySystemEventEPNS0_15SystemEventTypeE")) return hle_clear_system_event;
    if (!strcmp(s,"_ZN2nn2os18TryWaitSystemEventEPNS0_15SystemEventTypeE")) return status;
    if (!strcmp(s,"_ZN2nn2os25InitializeMultiWaitHolderEPNS0_19MultiWaitHolderTypeEPNS0_15SystemEventTypeE")) return holder;
    abort();
}
static void *lookup(const char *symbol,const char *reason) {
    unsigned long len;
    const hle_force_ent *e=(const void *)getsectiondata(DM_HOST_IMAGE,"__DATA","swforce",&len);
    assert(e && len==101*sizeof(*e));
    for (int i=0;i<101;i++) if (!strcmp(symbol,e[i].name)) {
        assert(e[i].fn && !e[i].to && !strcmp(reason,e[i].why));
        return e[i].fn;
    }
    abort();
}
static uint64_t hash(const uint8_t *p,size_t n) {
    uint64_t h=1;
    for(size_t i=0;i<n;i++) h=h*31+p[i];
    return h;
}
static void wait_for(const cv_sync *s) {
    for (int k=0;!h_gs_trywait(s);k++) { assert(k<50000); usleep(100); }
}
#define INVALID (0x6fU | 2004U<<9)
#define NONE (0x6fU | 3604U<<9)
#define BUSY (0x6fU | 3603U<<9)
#define CALL(codec,op,...) h_cv_##codec##op(__VA_ARGS__)
#define DO(op,...) (kind==0?CALL(vp8,op,__VA_ARGS__):kind==1?CALL(vp9,op,__VA_ARGS__):kind==2?CALL(h264,op,__VA_ARGS__):CALL(av1,op,__VA_ARGS__))
#define SIMPLE(c) do { \
    switch (mode) { \
    case 0: assert(!CALL(c,init,d,NULL,0,0,w,h,1,1,3,NULL,0)); break; \
    case 1: assert(!CALL(c,init2,d,0,w,h,1,1,3,NULL,0)); break; \
    case 2: assert(!CALL(c,rm19,d,0,0,w,h,1,1,3)); break; \
    case 3: assert(!CALL(c,rm,d,0,w,h,1,1,3,0)); break; \
    default: assert(!CALL(c,tm,d,NULL,0,0,w,h,1,1,3,0)); break; \
    } \
} while(0)
static void trial(unsigned k) {
    _Alignas(16) uint8_t d[0x400]={0},p[0x40]={0},e[0x80]={0};
    unsigned kind=k%4,mode=k/4%6,dim=kind<2?16:64;
    unsigned w=dim+(k/8%6)*2,h=dim+2*(k/7%3);
    unsigned i=k*17%32,j=(k/3)%3;
    const uint8_t *data[]={vp8,vp9,h264,av1};
    size_t sizes[]={sizeof vp8,sizeof vp9,sizeof h264,sizeof av1};
    uint64_t size,align,id=0;
    uint32_t idx,cs=7;
    assert(!DO(work,&size,&align,0,w,h) && size==4096 && align==size);
    cv_pref pref=(k%3==0?h_cv_pref(w,h,3,0):k%3==1?h_cv_pref19(0xffff0000|w,h,3,1):h_cv_pref22(w,0xffff0000|h,3,2));
    assert(pref.w==w && pref.h==h && pref.magic==0x56436d44 && pref.mode==k%3);
    assert(!h_cv_poolsize(&size,&align,&pref,3) && align==0x4000);
    uint8_t *mem=malloc(size); assert(mem); memset(mem,0x47,size);
    assert(!(k%2?h_cv_pool(p,mem,size,&pref,3,0):h_cv_pool22(p,mem,size,&pref,3)));
    uint32_t handle=h_cv_native(p,j),nw,nh,ns;
    uint8_t *nm; uint64_t nz;
    assert(handle && !h_cv_native(p,3) && dm_native_image(handle,&nm,&nz,&nw,&nh,&ns));
    assert(nm==mem+j*nz && nw==w && nh==h && ns%64==0 && ns>=w*4);
    switch(kind) {
    case 0:SIMPLE(vp8);break;
    case 1:SIMPLE(vp9);break;
    case 3:SIMPLE(av1);break;
    case 2:
        switch(mode){
        case 0: assert(!h_cv_h264init(d,NULL,0,0,w,h,1,1,3,h264,33)); break;
        case 1: assert(!h_cv_h264init2(d,0,w,h,1,1,3,h264,33));break;
        case 2: assert(!h_cv_h264rm19(d,0,0,w,h,1,1,3,h264,33));break;
        case 3: assert(!h_cv_h264rm(d,0,w,h,1,1,3,0,h264,33));break;
        case 4: assert(!h_cv_h264tm(d,NULL,0,0,w,h,1,1,3,0,h264,33));break;
        default:assert(!h_cv_h264init3(d,NULL,0,0,w,h,1,1,3,0,h264,33));break;
        }
        break;
    }
    void *ev,*holder_event;
    assert(!DO(event,&ev,d) && ev==d+0x100 && ev==DO(ev22,d) && status(ev)==257);
    hle_clear_system_event(ev);
    assert(!DO(start,d) && status(ev)==257 && DO(enc)==INVALID);
    assert(!h_spt_create(e)); h_spt_holder(&holder_event,e); assert(holder_event==e);
    assert(DO(reg,d,32,p,j)==INVALID && !DO(reg,d,i,p,j));
    cv_sync s;
    assert(!DO(acq,&idx,&s,d) && idx==i && s.gen==1 && !h_gs_trywait(&s));
    assert(DO(acq,&idx,&s,d)==NONE);
    assert(!h_spt_request(e,&s) && !h_spt_trywait(e));
    int64_t time=1000033LL*(1+k),ts;
    uint16_t a,b,c,f; bool eos=false;
    assert(DO(props,&a,&b,&c,&f,&ts,&eos,d,i)==NONE);
    unsigned skip=(kind==2 && k%8==2)?33:0;
    assert(!DO(submit,&id,d,data[kind]+skip,sizes[kind]-skip,time,true) && id==1);
    wait_for(&s);
    assert(h_spt_trywait(e));
    assert(!DO(props19,&a,&b,&c,&f,&cs,&ts,&eos,d,i));
    assert(!cs && a==dim && b==dim && c==a && f==b && eos && ts==(kind==2?time/1000*1000:time));
    h_spt_cancel(e); assert(!h_spt_trywait(e));
    assert(!h_spt_request(e,&s) && h_spt_trywait(e));
    size_t n=w*h;
    uint8_t rgba[80*80*4],y[80*80],uv[80*80/2];
    assert(!h_cv_rgba(p,j,0,0,w,h,rgba,w*4,n*4));
    assert(!h_cv_nv12(p,j,0,0,w,h,y,w,n,uv,w,n/2));
    for(unsigned row=0;row<h;row++) assert(!memcmp(rgba+row*w*4,nm+row*ns,w*4));
    printf("%u %u %lld %llu %llu %llu %llu\n",k,s.gen,ts,hash(rgba,n*4),hash(y,n),hash(uv,n/2),hash(mem,size));
    assert(!h_cv_rgbahdr(p,j,0,0,w,h,rgba,w*4,n*4));
    assert(rgba[3]==0);
    DO(rel,d,i,s);
    assert(!DO(acq,&idx,&s,d) && idx==i && s.gen==2 && !h_gs_trywait(&s));
    if(k%3==0) h_cv_poolfin(p);
    assert(!DO(submit,&id,d,NULL,0,-1000,true) && id==2);
    wait_for(&s);
    assert(!DO(props,&a,&b,&c,&f,&ts,&eos,d,i) && eos && !a && !b && ts>0);
    assert(!DO(unreg,d,i) && !h_gs_trywait(&s));
    assert(!DO(flush,d) && !DO(stop,d));
    h_spt_destroy(e);
    assert(!DO(fin,d) && !DO(fin,d) && h_gs_trywait(&s));
    h_cv_poolfin(p); assert(!dm_native_image(handle,&nm,&nz,&nw,&nh,&ns));
    free(mem);
}
static void limits(void) {
    _Alignas(16) uint8_t d[0x400]={0};
    uint64_t id;
    assert(!h_cv_vp9init2(d,0,16,16,1,1,3,NULL,0));
    for(int i=0;i<12;i++) assert(!h_cv_vp9submit(&id,d,vp9,sizeof vp9,9000+i,false));
    assert(h_cv_vp9submit(&id,d,vp9,sizeof vp9,9012,false)==BUSY && id==12);
    void *event=h_cv_vp9ev22(d);
    assert(status(event)==256);
    for(unsigned i=0;i<12;i++) {
        uint32_t idx; cv_sync s;
        assert(!h_cv_vp9reg(d,i,NULL,0) && !h_cv_vp9acq(&idx,&s,d) && i==idx);
        wait_for(&s);
        uint16_t w,h;int64_t ts;bool eos;
        assert(!h_cv_vp9props(&w,&h,&w,&h,&ts,&eos,d,i) && ts==9000+i && !eos);
        assert(status(event)==(i<8?256:257));
    }
    for(unsigned i=0;i<10;i++) assert(!h_cv_vp9reg(d,i,NULL,0));
    cv_sync s;uint32_t idx;
    for(unsigned i=0;i<8;i++) assert(!h_cv_vp9acq(&idx,&s,d) && idx==i && s.gen==2);
    assert(h_cv_vp9acq(&idx,&s,d)==NONE);
    assert(!h_cv_vp9fin(d));
    uint32_t blanks[32];
    for(unsigned i=0;i<32;i++) assert((blanks[i]=dm_native_image_blank(i+1,i+7)));
    assert(!dm_native_image_blank(80,80));
    uint8_t *mem;uint64_t size;uint32_t w,h,stride;
    for(unsigned i=0;i<32;i++) {
        assert(dm_native_image(blanks[i],&mem,&size,&w,&h,&stride));
        assert(w==i+1 && h==i+7 && (stride%64)==0 && stride>=w*16 && !mem[0] && !mem[size-1]);
        if(i%2)dm_native_image_blank_free(blanks[i]);
    }
    assert(!h_cv_vp8init2(d,0,16,16,1,1,3,NULL,0));
    dm_codec_video_stop_all();
    dm_codec_video_teardown_post();
    for(unsigned i=0;i<32;i++) assert(!dm_native_image(blanks[i],&mem,&size,&w,&h,&stride));
}
int main(void){
    alarm(90);
#define FEO(cb,s,r,t,args) cb=lookup(s,r);
#include "entries.inc"
#undef FEO
    assert(!h_cv_init());
    for(unsigned k=0;k<1024;k++) { guest_stack=(k/4)%2; trial(k); }
    assert(pictures==1024 && stops==2048);
    limits();
    assert(!h_cv_fin() && !dm_host_work);
    return 0;
}
