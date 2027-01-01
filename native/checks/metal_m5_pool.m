// SPDX-License-Identifier: MIT
// SharedTable and the registration journal come from the existing image
// fixture and the pin. Both paths use the same synthetic texture responses.
#include <mach/mach_time.h>
#include "doubles.inc"
#include "state.inc"
enum { STAND_FRAME=512, POOL_SUB_MS=2, DMY_NT=10, POOL_REQ_BYTES=128<<20 };
static int g_nsreg, g_spool_n, g_res_check_on, g_res_missing, g_walk_over;
static uint64_t g_walk_spent, g_walk_req, g_srid[ROWS],g_samp_zero_rid=0x4321;
static uint64_t g_dummy_tbuf_rid[4]={101,102,103,104},g_dummy_tex_rid[DMY_NT][4];
static _Atomic uint64_t g_cur_frame;
static uint8_t g_sreg_ok[ROWS];
static double g_walk_ms;
static uint64_t g_walk_sub;
static uint64_t pool_room(void){return 1<<20;}
static uint64_t pool_walk_limit(int base,int n){return 1<<17;}
static int pool_budget_full(void){return g_walk_over;}
static int stand_on(void){return 1;}
static int stand_make(int i){return 0;}
static uint64_t pool_tex_size(const tex_t *t){return t->L.size?t->L.size:1;}
static int tex_already_made(const tex_t *t){return t->serial%5==0;}
static uint64_t pool_seen_gpu_t(int tt){return 0x10000+tt*65536;}
static uint64_t pool_stand(int i,int tt){return 0;}
int nvn_vpool_unmapped(uint64_t addr){return addr%7==0;}
static int pool_single_level_eager(const treg_t *r,int tt){return r->t.serial%3==0;}
static void pool_entry_probe(const tex_t *t,int sparse,int need,int want,int *serial,int *shared,int *overlap){
    *serial=t->serial%17==0; *shared=need&&t->serial%19==0; *overlap=want&&t->serial%4==0;
}
static void pool_type_note(int id,int from,int to){emit(0xe0000+id);emit(from);emit(to);}
static uint64_t pool_tbuf_deferred(const treg_t *r,int tt,int pf,uint32_t *lead){
    if(tt!=9||r->t.d.target!=10)return 0;
    if(lead)*lead=0;
    return g_dummy_tbuf_rid[pf&3];
}
static uint64_t tex_fast_rid_meta(int i,void **v,uint8_t *tt,uint32_t *pf){
    emit(0xa0000+i);
    if(modes[i]%11==0)return 0;
    *v=(__bridge void *)dummy_img(0,0);
    *tt=g_treg[i].t.d.target==10?9:(uint8_t[]){2,3,5,6}[i%4];
    return ((uint64_t)modes[i]<<32)|i;
}
static id<MTLTexture> pool_buffer_view(int i,id<MTLTexture> t,int pf,uint64_t *rid){
    if(i%13==0)return nil;
    *rid^=(uint64_t)pf<<24;
    return t;
}
static void treg_sampled_pkg_add(int i){emit(0xb0000+i);}
#define pool_fit(i,t,dtt) ((i)%31==0?0:0xd0000+(i)+(dtt))
#define tex_fast_rid(i,v) tex_fast_rid_meta(i,v,&(uint8_t){0},NULL)
#define tbuf_lead(i,t) ((i)%4096)
#define treg_fam_pool_ok(i,t,s) ((i)%23!=0)
#define samp_fast(i) ((i)%13!=0)
#define samp_pool_zero() 1
#define dummy_samp_rid() 0x1234
#define dummy_tex(tt,pf) 1
#define dummy_tbuf(pf) 1
#define pool_seen_scan() ((void)0)
#define treg_ep() ((void)0)
#define res_check(o,name,i) emit(0xc0000+(i))
#define mach_absolute_time() UINT64_C(0)
#define pool_patch_take(q) pool_patch_take_k((int)((q)-g_psnap),(q)->buf,!(q)->samp&&(q)->dtt==9)
#define feo_m5_eager pool_single_level_eager
#define feo_m5_deferred pool_tbuf_deferred
#include "walk.inc"
void sampled_step(const uint32_t *p,const uint32_t *rows){
    @autoreleasepool{
        uint32_t flags=p[0],n=p[2],base=p[1],samp=p[4],tt=p[5],pf=p[6],slot=p[7];
        g_tpool_n=g_spool_n=p[3]; g_ntreg=g_nsreg=n-(!!(flags&128));
        g_walk_over=!!(flags&512); g_res_check_on=!!(flags&16);
        failures=(flags>>16)&3; chain=p[9];
        if(flags&1){
            g_sub_serial++; g_treg_trans_gen++; g_reg_gen+=REG_LOG; g_cur_frame++;
            g_walk_req=g_walk_spent=0;
            for(uint32_t i=0;i<n;i++){
                store(i,rows[i]); g_sreg_ok[i]=rows[i]&1; g_srid[i]=rows[i]+1;
                g_treg[i].t.L.size=rows[i]&0x3ffff; g_treg[i].evicted=!!(rows[i]&0x1000000);
                g_treg[i].stand_no=1;
                if(i%7==0)g_seen_done[i/32]|=1u<<(i%32);
                if(i%3==0)g_seen_typed[seen_sec(tt)][i/32]|=1u<<(i%32);
            }
            g_dummy_tex_rid[tt][pf]=0xdead+tt*4+pf;
        }
        if(flags&2){store(slot,p[8]);g_treg[slot].stand_no=1;g_srid[slot]=p[8];g_sreg_ok[slot]=1;reg_bump(slot,samp);reg_bump(slot,samp);}
        if(flags&4)reg_bump(-1,REG_POOL);
        if(flags&8)reg_bump(slot,!samp);
        if(flags&16)g_sub_serial++;
        if(flags&32)g_cur_frame++;
        if(flags&64)g_ser_gen++;
        if(flags&128)reg_bump(slot,samp);
        if(flags&256)g_reg_gen++;
        if(flags&1024)g_treg_trans_gen++;
        if(flags&2048)lost_serial=++g_ser_gen;
        if(flags&4096)g_ser_gen+=SER_LOG;
        if(flags&8192)g_reg_gen+=REG_LOG;
        g_sub_reg_gen=flags&16384?g_reg_gen-1:0;
        if(flags&32768)g_walk_req=POOL_REQ_BYTES;
        __unsafe_unretained id<MTLBuffer> out=nil;
        emit(pool_gpu(samp,tt,pf,base,&out));emit(out.length);
        if(out)assert(fwrite(out.contents,1,out.length,stdout)==out.length);
        emit(g_psnap_gen);emit(g_tex_snap_gen);emit(g_walk_req);emit(g_walk_spent);emit(failures);
        for(int i=0;i<POOL_SNAPS;i++)if(out&&g_psnap[i].buf==out){
            pool_snap *q=&g_psnap[i];
            emit(i);emit(q->reg);emit(q->ser);emit(q->sub);emit(q->trans_gen);emit(q->sync_sub);
            emit(q->left);emit(q->left_req);emit(q->handed_out);
            emit_ids(q->dead.v,q->dead.n);emit_ids(q->trans.v,q->trans.n);
        }
    }
}
