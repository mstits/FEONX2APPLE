// SPDX-License-Identifier: MIT
// Shared host ABI fixture. Each mode runs in a fresh process with no devices.
#include "hle.h"
#include "dm_input.h"
#include "front.h"
#include "hle_haptics.h"
#include <assert.h>
#include <stdbool.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    int64_t sampling;
    uint64_t buttons;
    int32_t lx, ly, rx, ry;
    uint32_t attributes, pad;
} NpadState;
typedef struct {
    int64_t delta_ns, sampling;
    float acc[3], gyro[3], angle[3], dir[9];
    uint32_t attributes, pad;
} SixAxisState;
typedef struct { int64_t sampling, delta_ns; float acc[3], gyro[3]; } NpadImuSample;
_Static_assert(sizeof(NpadState)==40 && sizeof(SixAxisState)==96 && sizeof(NpadImuSample)==40,"HID ABI");
#define FEO(cb,s,r,t,args) static t (*cb) args;
#include "entries.inc"
#undef FEO

extern void hid_keys_init(void), dm_rec_finish(void), dm_hid_touch_teardown(void), imu_env_reread(void);
extern uint32_t hle_hid_connected_npad(void);
extern void dm_pad_script_player(int);
static void *lookup(const char *name, const char *why) {
    unsigned long len=0;
    const hle_force_ent *e=(const void *)getsectiondata(DM_HOST_IMAGE,"__DATA","swforce",&len);
    assert(e && len==197*sizeof(*e));
    for (int i=0;i<197;++i) if (!strcmp(e[i].name,name)) {
        if (strcmp(e[i].why,why)) { fprintf(stderr,"HID reason mismatch at %s\n",name); abort(); }
        assert(e[i].fn && !e[i].to);
        return e[i].fn;
    }
    fprintf(stderr,"Missing HID handler %s\n",name);
    abort();
}
static void emit(const void *p,size_t len) { assert(fwrite(p,1,len,stdout)==len); }
static uint64_t now=1000000000;
static int mode=1;
uint64_t guest_ns(void) { return now; }
uint64_t now_ns(void) { return now; }
int dm_opmode(void) { return mode; }
__thread _Atomic int dm_host_work;
static _Thread_local int guarded;
int dm_guest_as_contains(uintptr_t p) {
    if (!guarded || __has_feature(address_sanitizer)) return 0;
    pthread_t thread=pthread_self();
    uintptr_t top=(uintptr_t)pthread_get_stackaddr_np(thread);
    return p<top && p>=top-pthread_get_stacksize_np(thread);
}
static unsigned clears[8], applets, focused;
static int prompt;
void dm_haptics_clear(int p) { assert((unsigned)p<8); ++clears[p]; }
void dm_applet_enter(const char *name) { assert(name && !focused); focused=1; ++applets; }
void dm_applet_leave(void) { assert(focused); focused=0; }
int front_ctrl_support(int min,int max) {
    assert(focused && min>0);
    if (prompt==1) dm_pad_players((1u<<(min>8?8:min))-1);
    return prompt;
}
void hle_bind_system_event(void *p,int automatic) { *(int *)p=automatic; }
void hle_signal_system_event(void *p) { *(int *)p+=2; }
int hle_signal_bound_system_event(void *p) { *(int *)p+=4; return 1; }

#include "hid_motion.c"
#include "hid_extra.c"
#include "hid_scripts.c"
static void check_pad(void);
int main(int argc,char **argv) {
    assert(argc==2);
#define FEO(cb,s,r,t,args) cb=lookup(s,r);
#include "entries.inc"
#undef FEO
    if (!strcmp(argv[1],"pad")) check_pad();
    else if (!strcmp(argv[1],"motion")) check_motion();
    else if (!strcmp(argv[1],"extra")) check_extra();
    else check_scripts(argv[1]);
    return 0;
}

// Draw rounds from the same sequence on both sides, including negative axes,
// signed 16-bit extrema, rail buttons, split pairs and nested applet holds.
static uint32_t pad_word(void) {
    static uint32_t x=0x4b895bed;
    return x=x*1664525u+1013904223u;
}
static void pad_number(uint64_t v) { emit(&v,sizeof v); }
static void pad_reads(uint32_t id,int n) {
    void (*one[])(NpadState *,const uint32_t *)={
        h_hid_StateFullKey,h_hid_StateHandheld,h_hid_StateJoyDual,h_hid_StateJoyLeft,h_hid_StateJoyRight
    };
    int (*many[])(NpadState *,int,const uint32_t *)={
        h_hid_StatesFullKey,h_hid_StatesHandheld,h_hid_StatesJoyDual,h_hid_StatesJoyLeft,h_hid_StatesJoyRight
    };
    pad_number(h_hid_GetStyle(&id));
    pad_number(h_hid_Led(&id));
    pad_number(h_hid_GetJoyAssign(&id));
    for (int i=0;i<5;++i) {
        NpadState s[17];
        memset(s,0xa5,sizeof s);
        assert(many[i](s,n,&id)==(n>0?n:0));
        for (int k=1;k<n;++k) assert(s[k].sampling==s[0].sampling-k);
        emit(s,(size_t)((n>0?n:0)+1)*sizeof *s);
        one[i](s,&id);
        emit(s,sizeof *s);
    }
    uint32_t colors[6];
    memset(colors,0xa5,sizeof colors);
    pad_number(h_hid_IconColor(colors,&id));
    emit(colors,sizeof colors);
    pad_number(h_hid_IconColors(colors,colors+3,&id));
    emit(colors,sizeof colors);
    pad_number(h_hid_Color(colors,&id));
    pad_number(h_hid_Color2(colors+2,colors+4,&id));
    emit(colors,sizeof colors);
}
static void check_pad(void) {
    int events[11]={0};
    const uint32_t ids[11]={0,1,2,3,4,5,6,7,32,16,0xff};
    const uint32_t styles[]={1,2,4,6,8,16,0x18,0x1e,31,0x1000,0x6000,0x7006,0x701e,0,~0u};
    const int bounds[]={0,16384,-16384,16385,-16385,-32768,32767};
    h_hid_InitNpad();
    for (int i=0;i<11;++i) {
        h_hid_BindStyleEv(&ids[i],events+i,i%2);
        uint32_t out=0x4321;
        assert(!h_hidbus_GetBusHandle(&out,&ids[i],i) && out==0x4321);
    }
    for (int i=0;i<384;++i) {
        guarded=i%2;
        mode=(i/5)%2;
        dm_hid_opmode_changed();
        h_hid_SetStyles(styles[i%15]);
        h_hid_SetIds(ids,(i%11)+1);
        dm_pad_players(pad_word()&255);
        h_hid_HoldType(i%2);
        h_hid_SetComm(i-2);
        h_hid_SetHh(7-i);
        pad_number(h_hid_GetStyles());
        pad_number(h_hid_GetHold());
        pad_number(h_hid_GetComm());
        pad_number(h_hid_GetHh());
        dm_input_set(pad_word()&0xffff,bounds[i%7],bounds[(i+1)%7],-32768,32767);
        dm_pad_set(pad_word()&0xffff,32767,-32768,0,0);
        for (int p=0;p<8;++p) {
            uint8_t rgb[9];
            for (int j=0;j<9;++j) rgb[j]=pad_word()>>24;
            dm_joy_colors(p,0,i%3 ? rgb:NULL);
            dm_joy_colors(p,1,i%4 ? NULL:rgb);
            dm_joy_attach(p,(i+p*7)%16);
            uint64_t b=pad_word()&0xf00ffff;
            int x=(int16_t)(pad_word()>>16),y=(int16_t)(pad_word()>>16);
            dm_pad_set_player(p,b,x,y,-y,-x);
            dm_joy_set(p,0,b&0x300ffff,x,y);
            dm_joy_set(p,1,b&0xc00ffff,-x,-y);
            if ((i+p)%3==0) dm_pad_set_player(p,0,0,0,0,0);
        }
        uint32_t a=pad_word()>>29,b=pad_word()>>29,other=~0u;
        h_hid_Swap(&a,&b);
        h_hid_JoySingle(&a);
        h_hid_JoySingleT(&b,i%2);
        pad_number(h_hid_JoySingleOut(&other,&a,(i/2)%2));
        pad_number(other);
        if (i%3==0) pad_number(h_hid_Merge(&other,&a));
        if (i%5==0) h_hid_JoyDual(&b);
        h_hid_Disconnect(&a);
        if (i%4==0) dm_input_hold(1);
        if (i%9==0) { dm_input_hold(1); dm_input_hold(0); }
        uint64_t buttons;
        int32_t axes[4];
        dm_input_peek(&buttons,axes);
        pad_number(buttons);
        emit(axes,sizeof axes);
        pad_number(dm_cheats_keys());
        pad_number(dm_input_samples());
        pad_reads(a,i%19-2);
        dm_input_hold(0);
        dm_input_peek(&buttons,axes);
        pad_number(buttons);
        emit(axes,sizeof axes);
        prompt=i%3-1;
        int8_t arg[6]={1+(i%9),1+((i/3)%8),0,0,0,i%2};
        int32_t info[2];
        pad_number(h_hid_ShowCtrl(info,i%23?arg:NULL));
        emit(info,sizeof info);
        pad_number(h_hid_ShowCtrl0(arg));
        pad_number(dm_players_reported());
        pad_number(hle_hid_connected_npad());
        for (int p=-1;p<=8;++p) {
            pad_number(dm_player_npad(p));
            pad_number(dm_joy_npad(p,0));
            pad_number(dm_joy_npad(p,1));
        }
        for (int k=0;k<11;++k) pad_reads(ids[k],(i+k)%5-1);
        emit(events,sizeof events);
        emit(clears,sizeof clears);
        if (i%31==0) dm_hid_touch_teardown();
    }
    // A pair rejoins immediately during LR assignment, after 3 s otherwise.
    mode=1;
    dm_hid_opmode_changed();
    dm_pad_players(1);
    h_hid_SetIds(ids,10);
    h_hid_SetStyles(0x701e);
    assert(!h_hid_ShowCtrl0(NULL));
    for (int i=0;i<256;++i) {
        dm_joy_attach(0,0);
        dm_joy_attach(0,3|(i&4));
        uint32_t other=0;
        assert(h_hid_JoySingleOut(&other,ids,(i/2)&1));
        if (i%2) h_hid_LrStart(); else h_hid_LrStop();
        dm_joy_set(0,0,DM_BTN_L,0,0);
        dm_joy_set(0,1,DM_BTN_R,0,0);
        now+=2999999999ULL;
        dm_joy_set(0,1,DM_BTN_R,0,0);
        pad_number(dm_players_reported());
        now+=i+1;
        dm_joy_set(0,0,DM_BTN_L,0,0);
        pad_number(dm_players_reported());
        pad_reads(other,i%3);
        emit(events,sizeof events);
    }
    h_hid_Swap(NULL,NULL);
    h_hid_SetIds(NULL,3);
    pad_number(h_hid_Merge(NULL,NULL));
    pad_number(h_hid_Strap());
    pad_number(h_hid_StrapArg(NULL));
    pad_number(h_hid_FwUpd(NULL));
    pad_number(applets);
    assert(!focused);
}
