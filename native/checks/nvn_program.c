// SPDX-License-Identifier: MIT
// Program ownership and deferred stage metadata with synthetic inputs.
#include <assert.h>
#include <stdarg.h>
#include <stdatomic.h>
#include <CoreFoundation/CoreFoundation.h>
#define DM_LOG_IMPL
#include "dm.h"
#include "nvn_protos.h"
#include "nvn_obj.h"

static pthread_mutex_t g_sub_mu = PTHREAD_MUTEX_INITIALIZER;
static uint64_t serial;
static int g_log, backend, port;
static unsigned trial;
static unsigned char trace[32768];
static size_t cursor, limit;

static void record(const void *p, size_t n) {
    assert(cursor+n <= sizeof trace);
    if (port) {
        if (cursor+n > limit || memcmp(trace+cursor, p, n)) {
            fprintf(stderr, "NVN program trial %u at byte %zu\n",trial,cursor);
            abort();
        }
    } else memcpy(trace+cursor,p,n);
    cursor += n;
}
#define EVENT(...) do { const uint64_t e_[] = {__VA_ARGS__}; record(e_,sizeof e_); } while(0)
void dm_log(const char *fmt, ...) {
    char line[512];
    va_list ap;
    va_start(ap,fmt);
    int n=vsnprintf(line,sizeof line,fmt,ap);
    va_end(ap);
    assert(n>0 && (size_t)n < sizeof line);
    record(line,n+1);
}
void *feo_nvn_submit_mutex(void) { return &g_sub_mu; }
int feo_nvn_logging(void) { return g_log; }
uint64_t nvn_new_serial(void) { return ++serial; }
void dm_backtrace(uint64_t fp) { (void)fp; EVENT(1); }
void feo_nvn_backtrace(void) { EVENT(1); }
void mtl_prog_forget(const prog_t *p) {
    assert(pthread_mutex_trylock(&g_sub_mu)==EBUSY);
    EVENT(2,p->serial);
}
void mtl_prog_release(prog_t *p) {
    assert(pthread_mutex_trylock(&g_sub_mu)==EBUSY);
    EVENT(3,p->serial);
}
const prog_t *own_prog_record(const prog_t *p) {
    EVENT(4,p->serial,p->nstage,p->depth);
    return p;
}
void mtl_prog_prefetch(const prog_t *p) { EVENT(5,p->serial); }
int mtl_rt_program_set(prog_t *p,int n,const NVNshaderData *s,uint32_t trace_depth,uint32_t callable,uint32_t flags) {
    assert(pthread_mutex_trylock(&g_sub_mu)==EBUSY);
    EVENT(6,n,(uintptr_t)s,trace_depth,callable,flags);
    if (backend==2) p->serial = nvn_new_serial();
    return backend!=0;
}
void mtl_rt_group_handle(const prog_t *p,const int32_t indices[3],void *out) {
    assert(pthread_mutex_trylock(&g_sub_mu)==EBUSY);
    memcpy(out,indices,12);
    memcpy((uint8_t *)out+12,&p->serial,4);
}
void nvn_ctl_lens(const void *c,uint32_t *bytes,uint32_t *code) {
    *bytes=32;
    memcpy(code,(const uint8_t *)c+12,4);
}
int feo_nvn_shader_id(const NVNshaderData *stage,int mapped,uint8_t *out) {
    EVENT(7,stage->data,mapped);
    if (!stage->control || (mapped && !(stage->data & 1))) return 0;
    memcpy(out,stage->control,8);
    return 1;
}
#define keys_hash feo_nvn_shader_id
#define prog_key ref_key
#define prog_code_len ref_len
#define NVN(name,ret,...) extern ret h_##name(__VA_ARGS__); static ret ref_##name(__VA_ARGS__)
#define NVN_NOPROTO NVN
#include "reference.inc"
#undef prog_key
#undef prog_code_len
extern void feo_nvn_reset_programs(void);
static void reset(void) {
#include "cleanup.inc"
}

static union { uint64_t align; NVNprogram program; } guest;
static dev_t_ device;
static uint8_t control[6][32];
static NVNshaderData stages[6];
static shader_data_ext extended[6];
static void *copies[24];
static size_t copy_count;
static void snapshot(NVNprogram *p,int retain) {
    prog_t obj;
    memcpy(&obj,p,sizeof obj);
    for (int i=0; i<6; ++i) {
        const void *c=obj.sd[i].control;
        if (c && c!=control[i]) {
            if (!port && retain && i<obj.nstage) {
                assert(copy_count < 24);
                copies[copy_count++]=(void *)c;
            }
            record(c,32);
            obj.sd[i].control=control[i];
            EVENT(8);
        }
    }
    record(&obj,sizeof obj);
    record((uint8_t *)p+sizeof obj,sizeof *p-sizeof obj);
}
static void queries(const prog_t *p) {
    for (unsigned st=0; st<=7; ++st) {
        uint8_t bytes[8]={0x99};
        EVENT(port ? prog_code_len(p,st) : ref_len(p,st));
        EVENT(port ? prog_key(p,st,bytes) : ref_key(p,st,bytes));
        record(bytes,8);
    }
}
#define CALL(name, ...) (port ? h_nvnProgram##name : ref_nvnProgram##name)(__VA_ARGS__)
static void exercise(void) {
    cursor=0;
    serial=trial*7;
    g_log=trial&1;
    backend=trial%3;
    memset(&guest,(uint8_t)trial,sizeof guest);
    NVNprogram *p=&guest.program;
    for (int i=0;i<6;i++) {
        for (int k=0;k<32;k++) control[i][k]=(uint8_t)(k+1+i*7+(i?trial:0));
        stages[i]=(NVNshaderData){trial+i,(trial+i)%11 ? control[i] : NULL};
        extended[i]=(shader_data_ext){stages[i].data,stages[i].control,trial+i};
    }
    device.depth_mode=(trial>>1)&1;
    EVENT(CALL(Initialize,p,trial&4 ? NULL : (NVNdevice *)&device));
    snapshot(p,0);
    CALL(SetDebugLabel,p,"synthetic");
    EVENT(CALL(SetSampleShading,p,trial));
    EVENT(CALL(GetScratchBytesPerWarp,p));
    int n=(int)(trial%9)-1;
    EVENT(CALL(SetShaders,p,n,stages));
    snapshot(p,1);
    prog_t by_value=*(prog_t *)p;
    memset(control,0x7d,sizeof control);
    queries(&by_value);
    queries(&by_value);
    device.depth_mode ^= 1;
    EVENT(CALL(SetShadersExt,p,6-n,extended));
    snapshot(p,6-n>=0 && 6-n<=6);
    queries((prog_t *)p);
    CALL(Finalize,p);
    snapshot(p,0);
    queries(&by_value);
    by_value.serial=0;
    queries(&by_value);
    prog_builder_t b={(NVNdevice *)&device, trial&8 ? stages : NULL, trial&16 ? stages : NULL,
        trial&32 ? n : 0, trial&64 ? (int)(trial%5)-1 : 0, trial*3,trial*7,trial};
    int ok=CALL(InitializeFromBuilder,p,&b);
    EVENT(ok);
    snapshot(p,ok && b.n>0);
    uint8_t out[32];
    memset(out,0x5e,sizeof out);
    CALL(GetShaderGroupHandle,p,((nvn_rt_group){{-1,trial,trial+7}}),out);
    record(out,sizeof out);
    CALL(Finalize,p);
    if (port) { feo_nvn_reset_programs(); assert(cursor==limit); }
    else {
        reset();
        while (copy_count) free(copies[--copy_count]);
        limit=cursor;
    }
}
int main(void) {
    for (trial=0;trial<256;++trial) {
        port=0; exercise();
        port=1; exercise();
    }
    puts("NVN programs matched 256 initialization, stage ownership and teardown rounds");
    return 0;
}
