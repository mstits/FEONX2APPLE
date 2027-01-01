#!/bin/sh
# Compare the queue worker's phase, capture-trigger and timing settings.
# Replace the capture manager with a log callback on both sides.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/metal_m1_frame.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cpu=${FEO_CPU:-native}
nvn=engine/dm/gfx/nvn/nvn_mtl.m
awk -v fast="$work/fast.h" '
    /^static int ts_mode\(void\) \{/ || /^static int g_ub_n =/ ||
    /^static void gpu_capture_frame\(uint64_t f\) \{/ {emit=1}
    /^static int seg_ts\(/ || /^static long ab_len\(void\)/ ||
    /^    MTLCaptureManager \*m = / {emit=0}
    /^static int fast_wake\(void\) \{/ {wake=$0}
    /^static long g_cap_f0 =/ {print}
    END { print wake > fast }
    emit {print}
' "$nvn" >"$work/schedule.h"
cat >"$work/compare.c" <<'C'
#include <dlfcn.h>
#include <limits.h>
#include <stddef.h>
#include <stdatomic.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <stdarg.h>
int g_dm_present_link=2;
void dm_log(const char *s,...) {
    va_list args;
    va_start(args,s);
    vprintf(s,args); putchar('\n');
    va_end(args);
}
#define MLOG(...) dm_log("[dm] [nvn-mtl] " __VA_ARGS__)
double mtl_gpu_ms(uint64_t f) { return f%29==0 ? -1 : f%161==0 ? 0 : 10+(double)(f%17); }
int *feo_m1_var(const char *name) {
    return strcmp(name,"g_dm_present_link")==0 ? &g_dm_present_link : NULL;
}
int feo_m1_capture_begin(uint64_t f,uint64_t count) {
    printf("begin %llu %llu\n",f,count);
    return f!=917;
}
void feo_m1_capture_end(void) { puts("end"); }
#ifdef PORT
extern int feo_m1_alternate(uint64_t),ub_skip(const char *),feo_m1_ts_mode(void),feo_m1_fast_wake(void);
extern void feo_m1_capture_frame(uint64_t),mtl_ub_present(double);
#else
#include "fast.h"
#include "schedule.h"
    if(!g_cap_on && f==(uint64_t)g_cap_f0) {
        g_cap_f0=-1;
        if(feo_m1_capture_begin(f,g_cap_n)) {g_cap_on=1;g_cap_f0=f;}
    } else if(g_cap_on && f>=(uint64_t)g_cap_f0+(uint64_t)g_cap_n) {
        feo_m1_capture_end(); g_cap_on=0; g_cap_f0=-1; gpu_thr=0;
        MLOG("DM_GPU_CAPTURE: capture stopped at frame %llu (the trace is written in the background)",f);
    }
}
#endif
int main(void) {
    const double readings[]={0, -1, 8.332, 16.667, 20.8, 20.801, 25, 29.2, 29.201, 33.333, 50};
#ifdef PORT
    int n=-1;
    int ts=feo_m1_ts_mode(),fast=feo_m1_fast_wake();
#else
    int ts=ts_mode(),fast=fast_wake();
#endif
    printf("mode %d %d\n",ts,fast);
    unsetenv("DM_GPU_CAPTURE");
    for(uint64_t f=0;f<32768;f++) {
        if(f==5) setenv("DM_GPU_CAPTURE","10:5",1);
        if(f==12) setenv("DM_GPU_CAPTURE","22:0",1);
        if(f==30) setenv("DM_GPU_CAPTURE","gpu:10:220",1);
        if(f==300) setenv("DM_GPU_CAPTURE","gpu:0",1);
        if(f==400) setenv("DM_GPU_CAPTURE","gpu:9.5",1);
        if(f==600) setenv("DM_GPU_CAPTURE","917:3",1);
        if(f>1000 && f%101==0) {
            char arg[32]; snprintf(arg,sizeof arg,"%llu:%llu",f+5,f%30);
            setenv("DM_GPU_CAPTURE",arg,1);
        }
#ifdef PORT
        if(n) n=feo_m1_alternate(f);
        feo_m1_capture_frame(f);
#else
        if(g_ub_n) ub_frame(f);
        int n=g_ub_n;
        gpu_capture_frame(f);
#endif
        mtl_ub_present(readings[(f*13)%11]);
        printf("%d %d %d%d%d\n",n,g_dm_present_link,ub_skip("abcd0123"),ub_skip("f128"),ub_skip("xyz"));
    }
}
C
set --
cflags=""
case ${FEO_SANITIZER:-} in
    "") ;;
    address) cflags="-fsanitize=undefined -fsanitize-trap=all"; set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
"${CC:-clang}" -O2 -Wall -Wextra -Werror -mcpu="$cpu" "$work/compare.c" -o "$work/reference"
"${CC:-clang}" -O2 -Wall -Wextra -Werror -mcpu="$cpu" -DPORT $cflags -c "$work/compare.c" -o "$work/compare.o"
rustc "$@" --edition 2024 -O -Ctarget-cpu="$cpu" -Dwarnings -Cpanic=abort --crate-type=staticlib native/metal_m1_frame.rs -o "$work/frame.a"
"${CC:-clang}" "$work/compare.o" "$work/frame.a" -o "$work/port"
for ts in segment submission segment_gaps segment_submit_gaps other; do
    export DM_NVN_GPU_TS="$ts" DM_NVN_FAST_WAKE=1 DM_NVN_UB_N=60
    export DM_NVN_UB='first=@set:g_dm_present_link=3,abc;second=f1;long-name-category=*;other=@set:unregistered_test_name=2'
    case "$ts" in
        submission) export DM_NVN_FAST_WAKE=0 DM_NVN_UB_N=40 ;;
        segment_gaps) export DM_NVN_UB='foo=,abc;excluded;never=*' ;;
        segment_submit_gaps) export DM_NVN_UB_N=169 DM_NVN_UB='empty=;bar=@set:g_dm_present_link=7,@set:g_dm_present_link=1;other=f12' ;;
        other) unset DM_NVN_UB ;;
    esac
    "$work/reference" >"$work/ref.txt"
    "$work/port" >"$work/port.txt"
    cmp "$work/ref.txt" "$work/port.txt"
done
echo 'Metal frame diagnostics matched five timing modes, 163,840 frame updates and more than 1,500 capture triggers'
