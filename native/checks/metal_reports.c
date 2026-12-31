// SPDX-License-Identifier: MIT
// Simulated post effects and hazards. Use the real command-order tracker.
#include <assert.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/param.h>
#include <time.h>
#include "nvn_hmap.h"

#define MDIE(...) abort()
#define SBW_REPORT 2
static int g_sbw_over;
static struct { unsigned src; } g_sbwp[2] = {{SBW_REPORT},{0}};
static _Alignas(4096) uint8_t storage[140 * 4096];
static uint64_t base;
static unsigned hazards;

static int sbw_slot(uint64_t page, int add) { assert(!add); return (page - (base >> 12)) % 2; }
static int pend_read(uint64_t p, int n, uint8_t *out, int *kind) {
    assert(n == 1);
    if (!(hazards & 1) || (p-base) % 5) return 0;
    *out = (uint8_t)((p-base) ^ 0x75); *kind = 1;
    return 1;
}
static int pend_hits(uint64_t p, int n) { return (hazards & 2) && (p-base+n)%7 == 0; }
static int sbw_hits(uint64_t p, uint64_t end) { return (hazards & 4) && (end-p)==1 && (p-base)%11==0; }
static int hw_sub_hits(uint64_t p, uint64_t end) { return (hazards & 8) && (end-p)==1 && (p-base)%13==0; }
static int gw_live(uint64_t p, uint64_t end) { return (hazards & 16) && (end-p)==1 && (p-base)%17==0; }
static int nvn_host_readable(uint64_t p, int n) {
    return p >= base && p-base+n <= sizeof storage && (!(hazards & 32) || (p-base)%3);
}
#include "reports.h"

static uint64_t seed;
static uint32_t next(void) {
    seed ^= seed << 13;
    seed ^= seed >> 7;
    seed ^= seed << 17;
    return (uint32_t)(seed >> 8);
}
static void emit(uint64_t v) { assert(fwrite(&v,sizeof v,1,stdout)==1); }
static void probe(uint64_t a, unsigned n) {
    uint64_t v=0x45a267348391ULL, bytes=~0ULL;
    int bad=0;
    emit(rc_value(a,&v));
    emit(v);
    emit(rc_source(a,n,(uint8_t *)&bytes,&bad));
    emit(bytes);
    emit(bad);
}
static void run(unsigned round) {
    seed=0xadaf2416d6a93ULL + round;
    uint64_t fence=0, addr[96], data[4], los[128], his[128];
    unsigned count=8+next()%88;
    atomic_store(&g_rc_complete,0);
    hazards=round%64; g_sbw_over=round%19==0;
    memset(storage,(int)round,sizeof storage);
    probe(base+512,8);
    rc_gpu_write(0,0);
    rc_commit(++fence);
    // Cross-page starts, duplicate addresses, sparse insertion, dense aliases.
    for (unsigned j=0; j<count; j++) {
        unsigned page=1+next()%((round % 4) ? 128 : 2);
        unsigned off = ((round % 5) ? (next() % 16) * 256 : 0);
        addr[j]=base+page*4096+off+next()%48-7;
        if (j==1) addr[j]=addr[0]+3;
        if (j==2) addr[j]=addr[0]+16;
        if (j==3) addr[j]=base+page*4096+253;
        if (j==4) addr[j]=addr[3]+4;
        rc_note_val(addr[j],1+next()%3,seed);
    }
    rc_query_operand(rc_find(addr[0]));
    probe(addr[0],8);
    rc_copy(addr[3]+2,addr[3]-1,18);
    probe(addr[3],8);
    probe(addr[4],8);
    for (unsigned j=0; j<128; ++j) {
        los[j]=base+4096*(j+1)+next()%32;
        his[j]=los[j]+1+next()%192;
    }
    for (unsigned step=0; step<256; ++step) {
        uint64_t a=addr[next()%count], b=addr[next()%count];
        uint64_t dst=a+next()%21-10;
        unsigned n=next()%24;
        for (unsigned j=0; j<4; ++j) { next(); data[j]=seed; }
        switch (next()%16) {
            case 0: rc_note(a,2); break;
            case 1: rc_note_val(a,1,data[1]); break;
            case 2: rc_note(a,3); break;
            case 3: rc_write(dst,n,data,0); break;
            case 4: rc_write(dst,16384,data,1+next()%5); break;
            case 5: rc_copy(b,dst,n); break;
            case 6: rc_copy(a,dst,n); break;
            case 7: rc_gpu_write(dst,n); break;
            case 8: rc_gpu_write(0,0); break;
            case 9: rc_gpu_write_ranges(los,his,(int)(next()%130)-1); break;
            case 10: rc_commit(++fence); break;
            case 11: atomic_store(&g_rc_complete,fence); break;
            case 12: memcpy((void *)a,data,8); break;
            case 13: hazards=next()%64; g_sbw_over=next()%11==0; break;
            case 14: rc_copy(base+900,dst,n); break;
            case 15: rc_write(a,8,data,4); break;
        }
        emit(g_rc_change_gen);
        probe(a,8);
        probe(dst,next()%9);
        if (!(step%32)) probe(base+900,8);
    }
    rc_commit(++fence);
    atomic_store(&g_rc_complete,fence);
    for (unsigned j=0; j<count; j++) probe(addr[j],8);
    rc_forget();
    probe(addr[0],8);
}

static void dense(void) {
    // Thousands of query operands and out-of-order sparse writes across
    // several pages exercise growth, shadowing and teardown after a commit.
    uint64_t x = 0;
    for (unsigned i=0;i<9000;i++) rc_note(base+32+i*16,2);
    rc_note_val(base+32,1,0x42);
    assert(rc_value(base+32,&x) && x==0x42);
    assert(!rc_value(base+48,&x));
    for (unsigned i=1; i<=128; i++) {
        uint64_t dst=base+((i*719)%9000)*16+32;
        rc_write(dst-3,i*239,&i,4);
        probe(dst,8);
        probe(dst+16,8);
    }
    rc_commit(1);
    rc_forget();
}

static void benchmark(const char *label) {
    uint64_t sum=0;
    for (int i=0;i<4096;i++) rc_note_val(base+16*i,1,(uint64_t)i);
    uint64_t begin=clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW);
    for (unsigned i=0;i<2000000;i++) {
        uint64_t v=0;
        uint64_t addr=base+16*((i*27011)%4096);
        sum+=rc_value(addr,&v);
        sum+=v;
    }
    uint64_t read=clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW);
    for (unsigned i=0;i<200000;i++) {
        uint64_t addr=base+16*((i*27011)%4096);
        rc_gpu_write(addr,128);
        if (!(i%128)) rc_commit(i+1);
    }
    uint64_t end=clock_gettime_nsec_np(CLOCK_MONOTONIC_RAW);
    printf("Metal reports %s %.2f ns/value, %.2f ns/range, checksum %llu\n",
        label,(read-begin)/2000000.,(end-read)/200000.,(unsigned long long)sum);
    rc_forget();
}
int main(int argc,char **argv) {
    base=(uint64_t)storage;
    if (argc==2) benchmark(argv[1]);
    else { dense(); for (unsigned i=0;i<256;i++) run(i); }
    return 0;
}
