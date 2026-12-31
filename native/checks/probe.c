// The only addresses exposed to the hooks are fixture-owned data. No thread
// is started or stopped, no executable pages, signal handlers or Mach reads.
#define DM_LOG_IMPL
#include "dm.h"
#include "nvn_dirty.h"
#include <assert.h>
#include <dlfcn.h>
#include <libkern/OSCacheControl.h>
#include <mach/mach.h>
#include <mach/mach_vm.h>
#include <pthread.h>
#include <signal.h>
#include <stdarg.h>
#include <stddef.h>
#include <stdatomic.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <sys/ucontext.h>
#include <sys/wait.h>
#include <unistd.h>

_Static_assert(sizeof(module_t) == 2616 && offsetof(module_t, base) == 24 && offsetof(module_t, size) == 32, "loader");
_Static_assert(offsetof(ucontext_t, uc_mcontext) == 48 && sizeof(_STRUCT_MCONTEXT64) == 816, "ucontext");
_Static_assert(offsetof(_STRUCT_MCONTEXT64, __ss) == 16 && offsetof(_STRUCT_MCONTEXT64, __ns) == 288, "machine");
_Static_assert(offsetof(arm_thread_state64_t, __fp) == 232 && offsetof(arm_thread_state64_t, __lr) == 240 &&
               offsetof(arm_thread_state64_t, __sp) == 248 && offsetof(arm_thread_state64_t, __pc) == 256, "registers");
_Static_assert(ARM_THREAD_STATE64 == 6 && ARM_THREAD_STATE64_COUNT == 68, "thread state");
_Static_assert(VM_REGION_BASIC_INFO_64 == 9 && VM_REGION_BASIC_INFO_COUNT_64 == 9, "region");
_Static_assert(VM_INHERIT_NONE == 2 && VM_FLAGS_ANYWHERE == 1 && (MAP_ANON | MAP_PRIVATE) == 0x1002, "VM flags");

enum { PG=0x4000 };
enum { TRAPS, RAW, FRAME, EMPTY, TRACE, WATCH, NO_ALIAS, POLL, MATCH, FAIL };
static _Alignas(PG) uint8_t image[PG * 4], slots[PG];
static module_t modules[2];
module_t *g_mod = modules;
int g_nmod = 2;
uint64_t g_t0_ns = 40;
static uint64_t frame;
static int test, protected_page, configured, samples, dumps, snapshots, kept, cleaned;
static int (*trap)(ucontext_t *);
static int (*fault)(void *, int, void *);
static int trace_prot;
static void *(*worker)(void *);
static uint32_t ports[] = {1,2,3,4,5};
static _STRUCT_MCONTEXT64 mc;
static ucontext_t ctx = {.uc_mcontext = &mc};
static void watch_cases(void);
static void put(int offset, uint64_t value) { memcpy(image+offset,&value,8); }
static uint64_t addr(int offset) { return (uintptr_t)(image+offset); }
void dm_log(const char *fmt, ...) {
    va_list args;
    va_start(args,fmt);
    vfprintf(stderr,fmt,args);
    va_end(args);
    fputc('\n',stderr);
    if (strstr(fmt,"FATAL")) {
        assert(test >= FAIL);
        _exit(0); // Trap expected parse errors before abort.
    }
}
uint64_t now_ns(void) { return 987654361; }
uint32_t thr_cur_handle(void) { return 0x32; }
uint64_t dm_guest_frame(void) { return frame; }
void dm_backtrace(uint64_t fp) { fprintf(stderr,"trace %llx\n",fp); }
void dm_guest_heap_range(uint64_t *base, size_t *size) { *base = configured++ ? addr(PG) : 0; }
void svc_alias_range(uint8_t **base, size_t *size) { *base = configured++ ? image+PG : NULL; }
void svc_thread_dump(void) { ++dumps; }
void crash_set_trap_hook(int (*f)(ucontext_t *)) { assert(!trap); trap = f; }
void dm_fault_hook_register(int (*f)(void *,int,void *)) { assert(!fault); fault = f; }
void dm_guest_write_prep_register(void (*f)(void *,size_t)) { assert(f); }
module_t *module_of(const void *p) {
    return (uintptr_t)p-addr(0) < PG ? modules : (uintptr_t)p-addr(3*PG)<PG ? modules+1 : NULL;
}
int fake_dladdr(void *p,Dl_info *info) {
    if ((uintptr_t)p != 0x1122) return 0;
    info->dli_sname="test_symbol"; info->dli_saddr=(void *)0x1100; return 1;
}
void *fake_mmap(void *p,size_t n,int prot,int flags,int fd,int64_t offset) {
    assert(!p && n==PG && prot==3 && flags==0x1002 && fd==-1 && !offset);
    return slots;
}
int fake_mprotect(void *p,size_t n,int prot) {
    assert(n%PG==0 && (uintptr_t)p%PG==0);
    if (test==TRACE && p==image) { assert(n==PG); trace_prot=prot; return 0; }
    if (test==TRACE) return ((uintptr_t)p/PG)%7==1 ? -1 : 0;
    assert(p==image || p==image+PG || p==image+3*PG || p==slots);
    assert(prot==1 || prot==3 || prot==5);
    if (prot==1) protected_page=1;
    return test==FAIL+8 ? -1 : 0;
}
void fake_sys_icache_invalidate(void *p,size_t n) {
    assert((n==PG && p==slots) || n==4);
}
int fake_pthread_create(pthread_t *t,const pthread_attr_t *a,void *(*f)(void *),void *arg){
    assert(!worker && !a && !arg); worker=f; *t=(pthread_t)5; return 0;
}
int fake_pthread_detach(pthread_t t){ assert(t==(pthread_t)5); return 0; }
int fake_mach_vm_region(uint32_t task,uint64_t *p,uint64_t *n,int flavor,int *info,uint32_t *count,uint32_t *obj){
    assert(*p==addr(PG) && *count==9 && flavor==9);
    *n=PG; *obj=0; info[0]=++samples>=2 ? 3 : 1;
    return 0;
}
int fake_mach_vm_remap(uint32_t t,uint64_t *out,uint64_t n,uint64_t mask,int flags,uint32_t src,
                       uint64_t p,int copy,int *cur,int *max,unsigned inherit){
    assert(src==t && n==PG && flags==1 && p==addr(PG) && !copy && !mask && inherit==2);
    if (test==NO_ALIAS) return 1;
    *out=p; return 0;
}
int fake_usleep(unsigned u){
    assert(u==1000);
    if (protected_page) {
        if (samples==2) {
            watch_cases();
            protected_page=0;
        } else {
            assert(samples==3);
            _exit(0);
        }
    }
    return 0;
}
uint32_t fake_mach_thread_self(void){ return 1; }
int fake_task_threads(uint32_t task,uint32_t **list,uint32_t *count){
    assert(!kept); ++snapshots; *list=ports; *count=5; return 0;
}
int fake_thread_suspend(uint32_t p){ assert(p!=1); if (p==3) return 1; ++kept; return 0; }
int fake_thread_resume(uint32_t p){ assert(p!=1 && p!=3 && kept>0); --kept; return 0; }
int fake_thread_get_state(uint32_t p,int flavor,void *out,uint32_t *count) {
    assert(kept==3 && flavor==6 && *count==68);
    arm_thread_state64_t *s=out;
    memset(s,0,sizeof *s);
    if (p==4) return 1;
    s->__pc=p==2 ? addr(123) : 0x17;
    s->__lr=0x1122;
    s->__fp=p==2 ? addr(200) : 0;
    return 0;
}
int fake_mach_port_deallocate(uint32_t task,uint32_t port){assert(!kept); ++cleaned; return 0;}
int fake_vm_deallocate(uint32_t task,uintptr_t p,size_t n){assert(p==(uintptr_t)ports && n==sizeof ports); return 0;}
int fake_vm_read_overwrite(uint32_t task,uintptr_t p,size_t n,uintptr_t dest,size_t *got) {
    *got=0;
    if ((test==POLL || test==MATCH) && p==addr(PG+32)) {
        assert(n==(test==MATCH?2:4));
        if (samples++==0 || samples==7) return 1;
        if (samples>260) {
            assert(dumps==2 && snapshots==8 && !kept && cleaned==snapshots*6);
            _exit(0);
        }
        put(PG+32,samples%3 ? (uint64_t)samples*17 : 1);
    }
    if (p-addr(0)>=sizeof image || n>sizeof image-(p-addr(0))) return 1;
    memcpy((void *)dest,(void *)p,n); *got=n; return 0;
}

#define probe_install original_install
#define probe_atrace original_atrace
#include "mock_calls.h"
#include <probe.c>
#undef probe_install
#undef probe_atrace
void probe_install(void);
void probe_atrace(uint64_t,uint64_t);

// Exercise both real Rust hooks in host registration order against one
// synthetic page. A traced read must leave the next CPU store observable.
void feo_nvn_dirty_init(void);
static void trace_texture(void) {
    test=TRACE;
    feo_nvn_dirty_init();
    int (*dirty_fault)(void *, int, void *)=fault;
    fault=NULL;
    for (unsigned i=0; i<256; ++i) {
        uint8_t *p=image+((i*73)%PG);
        nvn_dirty_add_range(p,1);
        if (i&1) nvn_dirty_protect_sparse(p,1);
        else nvn_dirty_protect_shadow(p,1);
        uint64_t stamp=nvn_dirty_now();
        uint64_t sparse=nvn_dirty_sparse_writes(), shadow=nvn_dirty_shadow_writes();
        assert(trace_prot==PROT_READ);
        // Register once, then simulate rearming that same page.
        if (!i) probe_atrace(addr(0),PG);
        else assert(!fake_mprotect(image,PG,PROT_NONE));
        assert(trace_prot==PROT_NONE);
        assert(!dirty_fault(p,0,&ctx) && fault(p,0,&ctx));
        assert(!nvn_dirty_since(p,1,stamp));
        if (!(trace_prot&PROT_WRITE)) assert(dirty_fault(p,1,&ctx));
        assert(trace_prot==(PROT_READ|PROT_WRITE));
        ++*p;
        assert(nvn_dirty_since(p,1,stamp));
        assert(nvn_dirty_sparse_writes()==sparse+(i&1));
        assert(nvn_dirty_shadow_writes()==shadow+!(i&1));
        nvn_dirty_remove_range(p);
    }
    assert(!fake_mprotect(image,PG,PROT_NONE));
    assert(fault(image,0,&ctx) && trace_prot==(PROT_READ|PROT_WRITE));
    nvn_dirty_teardown();
}

static void watch_cases(void) {
    assert(fault);
    int accepted=0;
    uint64_t at=addr(PG+128);
    assert(!fault((void *)at,0,&ctx) && !fault(image,1,&ctx));
    for (unsigned i=0;i<1024;i++) {
        memset(&mc,0,sizeof mc);
        uint32_t r=(i/8)%32, rn=28+i%4;
        uint32_t op;
        unsigned w=(i/32)%4;
        int shift=(int)(i%9)-4;
        switch (i%16) {
        case 0: op=0xd50b7420 | r; break; // DC ZVA
        case 1: case 2: case 3: case 4:
            op=0x28000000 | w<<30 | (i&1)<<26 | ((i/16)%4)<<23 |
               ((unsigned)shift&127)<<15 | (31-r)<<10 | rn<<5 | r;
            break;
        case 5: case 6: case 7: case 8:
            op=0x38000000 | w<<30 | (i&1)<<26 | ((unsigned)shift&511)<<12 |
               ((i/16)%4)<<10 | rn<<5 | r;
            break;
        case 9: case 10:
            op=0x38200800 | w<<30 | (i&1)<<26 | 4<<16 | ((i/16)%8)<<13 | (i&1)<<12 | rn<<5 | r;
            break;
        case 11: op=0x3d800000 | rn<<5 | r; break;
        case 12: op=0x88200000 | rn<<5 | r; break;
        case 13: op=0x38200000 | rn<<5 | r; break;
        case 14: op=0x39400000 | rn<<5 | r; break;
        default: op=0x39000000 | w<<30 | ((i/16)%4)<<10 | rn<<5 | r;
        }
        memset(image+PG,0x55,PG+64);
        memset(&mc.__ns,(int)i,sizeof mc.__ns);
        uint64_t regs[32];
        for (int j=0;j<32;j++) regs[j]=at+(j*3)%20;
        regs[4]=0; regs[rn]=(i%16==11 && i&32) ? addr(2*PG-7) : at;
        if (i%16==0 && r==4) regs[4]=at;
        if (i%16==0 && r==31) op=0xd50b7421;
        memcpy(&mc.__ss,regs,sizeof regs);
        mc.__ss.__pc=addr(4*(i%29));
        memcpy((void *)mc.__ss.__pc,&op,4);
        assert(fault((void *)at,1,&ctx)==1);
        accepted+=mc.__ss.__pc!=addr(4*(i%29));
        assert(fwrite(&mc.__ss,sizeof mc.__ss,1,stdout)==1);
        assert(fwrite(image+PG,256,1,stdout)==1 && fwrite(image+2*PG-32,64,1,stdout)==1);
    }
    assert(test==NO_ALIAS ? accepted==0 : accepted>450);
    fflush(stdout);
}

static void trap_cases(void) {
    assert(trap && !trap(&ctx));
    int n=test==TRAPS?6:1;
    assert(!memcmp(slots+4,(uint32_t[]){0x58000050,0xd61f0200},8));
    for (int i=0;i<256;i++) {
        frame=i/4;
        int slot=i%n;
        mc.__ss.__pc=addr(slot*4 + (slot==5 ? 3*PG : 0));
        mc.__ss.__x[0]=addr(1000);
        mc.__ss.__x[1]=addr(1200);
        mc.__ss.__x[2]=i%7 ? 0x12 : 0;
        mc.__ss.__x[3]=addr(1400);
        mc.__ss.__x[4]=addr(1600);
        mc.__ss.__x[5]=addr(2000);
        mc.__ss.__x[6]=addr(3000);
        mc.__ss.__x[7]=0x1001;
        mc.__ss.__x[8]=0x1122;
        mc.__ss.__x[19]=i*87;
        mc.__ss.__lr=addr(0x124);
        mc.__ss.__fp=i;
        put(1408,i%5 ? 0x55 : 0);
        strcpy((char *)image+3000,i%3 ? "synthetic arena\n" : "other");
        assert(trap(&ctx)==1 && mc.__ss.__pc==(uintptr_t)slots+slot*32);
    }
    assert(fwrite(slots,512,1,stdout)==1 && fwrite(image,64,1,stdout)==1);
}
static void set(const char *key,const char *value){assert(setenv(key,value,1)==0);}
static void run(int rust,int scenario) {
    test=scenario;
    modules[0].size=modules[1].size=PG;
    alarm(10);
    strcpy(modules[0].name,"main"); modules[0].base=image;
    strcpy(modules[1].name,"sdk"); modules[1].base=image+PG*3;
    for (int i=0;i<64;i++) image[i]=0xc0+i;
    put(200,addr(216)); put(208,addr(320)); put(224,addr(PG*3+8));
    strcpy((char *)image+1000,"abc!"); put(1200,addr(1000)); put(1208,4);
    put(1600,addr(1800)); put(1808,0x44332211);
    put(2000,addr(0x20)); put(2000+0x28,addr(3000)); put(2000+0x38,addr(4000)); put(2000+0x40,0x1000);
    put(2000+0xe0,addr(4100)); put(2000+0xe8,addr(4200));
    put(2000+0xf8+8,addr(4300)); put(4308,addr(2000+0xf8));
    put(4320,0x20000); put(4328,0x30); put(4336,addr(32)); put(4344,0xdead);
    put(2000+0xf8+0x14,0xfffffffc);
    if (test==EMPTY) {
        if (rust) probe_install(); else original_install();
        assert(trap && !trap(&ctx) && !fault && !worker);
        return;
    }
    if (test==TRACE) {
        void (*trace)(uint64_t,uint64_t)=rust ? probe_atrace : original_atrace;
        trace(0,0);
        for (int i=0;i<67;i++) {
            uint64_t p=(0x100000ull + i*PG*4);
            trace(p+i,1+i*379);
            for (int j=0;j<5;j++) {
                mc.__ss.__pc=addr(4*i); mc.__ss.__lr=(i&1)?addr(PG*3+i):i;
                int result=fault((void *)(p+j*PG),j&1,&ctx);
                assert(result==(i<64 && j*PG<1+i*379));
            }
        }
        return;
    }
    if (test==TRAPS) {
        set("DM_PROBE","main:0@8,,main:4@*x4+0+8,main:8?x2=12,main:c?[x3+8]=55,main:10@x0+4,sdk:14");
        set("DM_PROBE_ALL","1"); set("DM_PROBE_DUMP","main:0:40:dump.bin");
        set("DM_PROBE_EVERY","3"); set("DM_PROBE_FRAMES","3-55"); set("DM_PROBE_LIMIT","10");
    } else if (test==RAW || test==FRAME) {
        set("DM_PROBE","main:0!x5"); set("DM_PROBE_HEAP","28,38,40,e0,f8");
        set("DM_PROBE_HEAPNAME","arena"); set("DM_PROBE_HEAPRAW","1"); set("DM_PROBE_HEAPWORDS","1");
        set("DM_PROBE_LIMIT","3"); set("DM_PROBE_DUMP","missing");
        if (test==FRAME) set("DM_PROBE_HEAPFRAME","20");
    } else if (test==WATCH || test==NO_ALIAS) set("DM_PROBE_WATCH","heap+80+8");
    else if (test==POLL || test==MATCH) set("DM_PROBE_POLL",test==POLL?"heap+20":"alias+20+2=1");
    else {
        const char *bad[]={"missing","bad:01","main:4?y0=0","main:0?x2","0+1","heap+0+9","0","3fff+2","main:0",
            "main:0,main:4,main:8,main:c,main:10,main:14,main:18,main:1c,main:20,"
            "main:24,main:28,main:2c,main:30,main:34,main:38,main:3c,main:40"};
        int i=test-FAIL;
        set(i==4 || i==5 ? "DM_PROBE_POLL" : i==6 || i==7 ? "DM_PROBE_WATCH" : "DM_PROBE",bad[i]);
    }
    if (rust) probe_install(); else original_install();
    assert(test<FAIL && trap);
    if (test>=WATCH) { assert(worker); worker(NULL); abort(); }
    trap_cases();
}

int probe_compare(void) {
    for (int rust=0;rust<2;rust++) {
        assert(freopen(rust?"rust.log":"ref.log","w",stderr));
        assert(setvbuf(stderr,NULL,_IONBF,0)==0);
        assert(freopen(rust?"rust.bin":"ref.bin","wb",stdout));
        for (int scenario=TRAPS;scenario<=FAIL+9;scenario++) {
            pid_t child=fork();
            assert(child>=0);
            if (!child) {run(rust,scenario); fflush(stdout); _exit(0);}
            int status;
            assert(waitpid(child,&status,0)==child && WIFEXITED(status) && !WEXITSTATUS(status));
            if (scenario==TRAPS) assert(rename("dump.bin",rust?"rust.dump":"ref.dump")==0);
        }
    }
    assert(freopen("trace-texture.log","w",stderr));
    trace_texture();
    return 0;
}
