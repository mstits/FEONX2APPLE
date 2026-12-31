// SPDX-License-Identifier: MIT
// Included by hid.c. Model a touch sampler and ordered haptic sink. Emit full
// records (including untouched tails) for byte comparison with pinned hle_hid.c.
static uint64_t touch_serial;
int touch_fill_n(void *out, int max, uint64_t at, int points) {
    assert(max==16 && (unsigned)points<=1);
    uint64_t sample=++touch_serial;
    int count=points ? (int)((sample*13+5)%17) : 0;
    memset(out, (int)sample, 0x290);
    memcpy(out, &sample, 8);
    memcpy((char *)out+8, &count, 4);
    memcpy((char *)out+16, &at, 8);
    return count;
}
int gesture_fill(void *out, int n, uint64_t at) {
    if (n<=0) return 0;
    memcpy(out, &at, 8);
    return 1;
}

static uint32_t routes;
static int rumble;
static dm_vibration accepted[DM_PLAYERS][2];
uint32_t dm_haptics_available(void) { return rumble ? routes : 0; }
int dm_haptics_enabled(void) { return rumble; }
dm_vibration dm_haptics_actual(int p, int m) {
    assert((unsigned)p<DM_PLAYERS && (unsigned)m<2);
    return accepted[p][m];
}
void dm_haptics_send(const dm_vibration_update *updates, int count) {
    assert((unsigned)count<=DM_PLAYERS*2);
    int last=-1;
    for (int i=0; i<count; ++i) {
        int p=updates[i].player, m=updates[i].motor;
        assert((unsigned)p<DM_PLAYERS && (unsigned)m<2 && 2*p+m>last);
        assert(dm_haptics_available()&(1u<<p));
        last=2*p+m;
        accepted[p][m]=updates[i].value;
    }
    emit(&count, sizeof count);
    if (count) emit(updates, (size_t)count*sizeof *updates);
}

static void extra_result(int64_t value) { emit(&value, sizeof value); }
static void check_touch_history(void) {
#define TOUCH_LIST(F) F(1) F(2) F(3) F(4) F(5) F(6) F(7) F(8) F(9) F(10) F(11) F(12) F(13) F(14) F(15) F(16)
#define TOUCH_ONE(n) h_hid_Touch1_##n,
#define TOUCH_MANY(n) h_hid_TouchN_##n,
    void (*one[])(void *)={TOUCH_LIST(TOUCH_ONE)};
    int (*many[])(void *,int)={TOUCH_LIST(TOUCH_MANY)};
#undef TOUCH_ONE
#undef TOUCH_MANY
#undef TOUCH_LIST
    static const unsigned steps[]={0,1,3999999,4000000,4000001,7135803};
    _Alignas(8) unsigned char out[0x290*16+8];
    h_hid_InitGesture();
    h_hid_InitGesture2(1,2);
    for (int i=0; i<288; ++i) {
        if (i%48==0) {
            dm_hid_touch_teardown();
            if (i) h_hid_InitTouch2(i,-i);
            now+=(uint64_t)(i%7)*19000000;
            if (i) h_hid_InitTouch(); // A second initialization must not move the start.
        }
        mode=(i/13)&1;
        now+=steps[i%6];
        int size=(i*7)%16;
        int stride=16+40*(size+1);
        memset(out, 0xa5, sizeof out);
        int count=many[size](out,i%23-2);
        assert(count>=0 && count<=16);
        extra_result(count);
        emit(out,(size_t)stride*16+8);
        memset(out, 0x5a, sizeof out);
        one[size](out); // Same poll time, same sample even after a history read.
        emit(out,(size_t)stride+8);
        extra_result(h_hid_Gestures(out,i%5-2));
        emit(out,16);
        extra_result(touch_serial);
    }
    dm_hid_touch_teardown();
    mode=1;
}

static void check_mouse_sensor(void) {
    uint32_t id=0,left=0,right=0x100;
    uint64_t ptrs[3], merged=~0ull;
    _Alignas(8) unsigned char states[32*17];
    h_hid_NmouseSources(7);
    extra_result(h_hid_NmouseMerged(&merged));
    assert(merged==0);
    extra_result(h_hid_NmouseEnable(merged,1));
    extra_result(h_hid_NmousePos(merged,-3,4));
    extra_result(h_hid_NmouseState(states,merged));
    extra_result(h_hid_NmouseStd(&merged));
    extra_result(h_hid_NmouseNpad(&id,merged));
    h_hid_NmouseCfgL(NULL);
    h_hid_NmouseCfgR(NULL);
    h_hid_NmouseCfgM(NULL);
    h_hid_NmouseArea(-1,1,2,3);
    h_hid_NmouseRestrict(-1,2,3,4);
    assert(h_hid_MouseSpeed()==1.0f && !dm_joy_mouse_wanted());
    h_hid_NmouseInit(NULL,0,19,23);
    int w,h;
    h_hid_NmouseGetRange(&w,&h);
    assert(w==0 && h==0 && dm_joy_mouse_wanted());
    h_hid_JcmsInit(NULL,0);
    h_hid_NmouseFini();
    assert(dm_joy_mouse_wanted());
    h_hid_JcmsFini();
    assert(!dm_joy_mouse_wanted());
    h_hid_NmouseInitT(NULL,0,641,479,2);
    h_hid_JcmsInit(NULL,0);
    h_hid_JcmsStart(&left);
    h_hid_JcmsStart(&right);
    dm_joy_mouse(-1,0,1,2,3);
    dm_joy_mouse(8,0,1,2,3);
    dm_joy_mouse(0,2,1,2,3);
    dm_joy_mouse(0,-1,1,2,3);
    memset(states,0xa5,sizeof states);
    h_hid_JcmsState(states,NULL);
    h_hid_JcmsState(states+32,&left);
    emit(states,64);
    extra_result(h_hid_JcmsStates(states,10,NULL));
    extra_result(h_hid_JcmsStates(NULL,10,&left));
    extra_result(h_hid_NmouseHandles(ptrs,2,0));
    extra_result(h_hid_NmouseHandles(NULL,2,0));
    extra_result(h_hid_NmouseEnable(0x4e4d0000,1));
    extra_result(h_hid_NmousePos(0x4e4d0001,9,5));
    dm_pad_players(0xff);
    h_hid_SetStyles(0x701f);
    for (int i=0; i<384; ++i) {
        int p=(i/2)%8, side=i&1;
        now+=8571429;
        if (i%37==1) h_hid_NmouseSetRange((i%3)?i-15:0,(i%5)?2*i+1:-10);
        h_hid_NmouseGetRange(&w,&h);
        extra_result(w);
        extra_result(h);
        dm_joy_attach(p,3|DM_JOY_2);
        dm_joy_set(p,side,(uint64_t)((i/16)%16)<<6,0,0);
        int dx=i%67 ? (i*13)%61-30 : INT32_MIN;
        int dy=i%73 ? (i*5)%43-21 : INT32_MAX;
        dm_joy_mouse(p,side,dx,dy,(unsigned)(i/11));
        id=p|0xdead0000u;
        uint32_t type=side|0x12340000u;
        uint32_t sensor=h_hid_JcmsHandle(&id,&type);
        assert(sensor==(uint32_t)(p|(side<<8)));
        memset(states,0x33,sizeof states);
        int n=h_hid_JcmsStates(states,i%25-2,&sensor);
        assert(n>=0 && n<=16);
        extra_result(n);
        emit(states,sizeof states);
        if (i%7==0) sensor|=0x200;
        if (i%17==0) sensor|=0xff;
        h_hid_JcmsState(states,&sensor);
        emit(states,40);
        memset(ptrs,0xc6,sizeof ptrs);
        int k=h_hid_NmouseHandles(ptrs,i%6-1,id);
        extra_result(k);
        emit(ptrs,sizeof ptrs);
        uint64_t hnd=k ? ptrs[0] : 0x4e4d0000ull | ((uint64_t)p<<8) | side;
        if (i%31==0) hnd|=1ull<<48;
        if (i%41==0) hnd|=0x80;
        extra_result(h_hid_NmouseEnable(hnd,i&1));
        if (i%5==0) extra_result(h_hid_NmousePos(hnd,2*i-35,10-i));
        extra_result(h_hid_NmouseState(states,hnd));
        extra_result(h_hid_NmouseState(NULL,hnd));
        emit(states,56);
        int requested=-1;
        extra_result(h_hid_NmouseStates(&requested,states,4,hnd));
        extra_result(requested);
        extra_result(h_hid_NmouseTypes(&type,hnd));
        extra_result(type);
    }
    // After a split, the new npad still reads the physical pair's sensor.
    // A cached FullKey vibration handle only reaches the original seat.
    dm_pad_players(1);
    rumble=1;
    routes=1;
    id=0;
    for (int i=0; i<224; ++i) {
        uint32_t other=0, side=i&1;
        int split=h_hid_JoySingleOut(&other,&id,1-side);
        assert(split && other && other<8);
        dm_joy_mouse(0,side,i-112,311-i,(unsigned)i&3);
        uint32_t sensor=h_hid_JcmsHandle(&other,&side);
        h_hid_JcmsState(states,&sensor);
        emit(states,32);
        int k=h_hid_NmouseHandles(ptrs,2,other);
        assert(k==2);
        emit(ptrs,2*sizeof *ptrs);
        for (int j=0; j<2; ++j) {
            extra_result(h_hid_NmouseState(states,ptrs[j]));
            emit(states,48);
        }
        uint32_t single=0, cached=(side<<16)|(other<<8)|3;
        int count=h_hid_VibHandles(&single,1,&other,0x701f);
        assert(count==1);
        extra_result(single);
        extra_result(h_hid_VibMounted(&single));
        extra_result(h_hid_VibMounted(&cached));
        dm_vibration value={i*0.001f,160,0.125f,320};
        h_hid_SendVib(&single,&value);
        h_hid_JoyDual(&id);
        extra_result(h_hid_VibMounted(&single));
    }
    h_hid_JcmsStop(&right);
    h_hid_JcmsStop(&left);
    h_hid_JcmsFini();
    assert(dm_joy_mouse_wanted());
    h_hid_NmouseFini();
    assert(!dm_joy_mouse_wanted());
}

static void check_vibration(void) {
    static const uint32_t styles[]={1,2,4,8,16,0x1000,0x2000,0x4000,0x701f,0,32,5,0xffff};
    static const uint32_t ids[]={0,1,2,3,4,5,6,7,0x20,0x10,0xffffffff};
    uint32_t info[2], handles[12]={0}, zero=0;
    dm_vibration values[12],actual;
    h_hid_VibForceBegin();
    h_hid_VibInfo(info,NULL);
    extra_result(h_hid_VibMounted(NULL));
    extra_result(h_hid_VibMountedOunce(NULL));
    h_hid_VibActual(&actual,NULL);
    emit(info,sizeof info);
    emit(&actual,sizeof actual);
    extra_result(h_hid_VibHandles(NULL,1,&zero,1));
    extra_result(h_hid_VibHandles(handles,2,NULL,1));
    h_hid_InitVib(NULL);
    extra_result(h_hid_SendVibs(NULL,values,1));
    extra_result(h_hid_SendVibs(handles,NULL,1));
    extra_result(h_hid_SendVibs(handles,values,-1));
    for (int i=0; i<288; ++i) {
        mode=i%7!=0;
        uint32_t id=ids[i%11], style=styles[i%13];
        h_hid_SetIds(ids,i%19==0 ? 1 : 9);
        h_hid_SetStyles(i%3 ? 0x701f : styles[(i/3)%13]);
        dm_pad_players(i%5 ? 0xff : 0x13);
        dm_joy_attach(0,(i/3)%4|DM_JOY_2);
        if (id<8) dm_joy_attach((int)id,(i%4)|(i%3 ? DM_JOY_2 : 0));
        rumble=i%6!=0;
        routes=i%4 ? 0xff : (uint32_t)(i*19)&0xff;
        extra_result(h_hid_VibPermit());
        memset(handles,0xc7,sizeof handles);
        int n=h_hid_VibHandles(handles,i%6-1,&id,style);
        assert(n>=0 && n<=2);
        extra_result(n);
        emit(handles,3*sizeof *handles);
        handles[2]=3;
        handles[3]=0x10003;
        handles[4]=5;
        handles[5]=0x10005;
        handles[6]=6;
        handles[7]=0x10007;
        handles[8]=((uint32_t)(i%3)<<16)|((id&255)<<8)|(i%10);
        handles[9]=i%2 ? 0x2004 : 0x12004;
        handles[10]=handles[4];
        handles[11]=handles[2];
        for (int j=0; j<12; ++j) {
            values[j]=(dm_vibration){(i+j)*0.01f, 160+j, (i-j)*0.02f, 320-i};
            h_hid_VibInfo(info,handles+j);
            emit(info,sizeof info);
            extra_result(h_hid_VibMounted(handles+j));
            extra_result(h_hid_VibMountedOunce(handles+j));
        }
        h_hid_InitVib(handles+i%12);
        h_hid_SendVib(handles+2,values);
        extra_result(h_hid_SendVibs(handles,values,i%3 ? 12 : i%13));
        for (int j=0; j<12; ++j) {
            h_hid_VibActual(&actual,handles+j);
            emit(&actual,sizeof actual);
        }
    }
    h_hid_VibForceEnd();
}

static void check_disconnected(void) {
    _Alignas(8) unsigned char out[4096];
    uint32_t id=0;
    h_hid_InitMouse();
    h_hid_InitMouseHandle(&id);
    h_hid_DbgPadInit();
    h_hid_InitKbd();
    memset(out,0x5a,sizeof out);
    h_kpr_Map(out);
    emit(out,sizeof out);
    h_hid_HomeProtect(NULL,true);
    extra_result(h_hid_HomeProtectOn(NULL));
    for (int i=0; i<256; ++i) {
        id=i%13<8 ? i%8 : (i%2 ? 0x20 : i%3 ? 0x10 : 0xff);
        h_hid_SetPrivateScene(i*101-1301);
        extra_result(h_hid_GetPrivateScene());
        h_hid_HomeProtect(&id,i%5!=0);
        extra_result(h_hid_HomeProtectOn(&id));
        uint32_t other=(id+1)%8;
        extra_result(h_hid_HomeProtectOn(&other));
        int n=i%22-2;
        memset(out,(unsigned char)i,sizeof out);
        extra_result(h_hid_MouseStates(out,n));
        extra_result(h_hid_MouseStatesHandle(out,n,&id));
        h_hid_MouseState(out+48);
        h_hid_MouseStateHandle(out+96,&id);
        h_hid_DbgPadState(out+144);
        h_hid_KbdState(out+184);
        extra_result(h_hid_DbgPadStates(out+240,n));
        extra_result(h_hid_KbdStates(out+880,n));
        extra_result(dm_input_samples());
        emit(out,1800);
    }
    uint64_t h=~0ull;
    uint16_t index=2;
    h_hid_PalmaBoost(1);
    extra_result(h_hid_PalmaAnyOn());
    extra_result(h_hid_PalmaAnyOff());
    extra_result(h_hid_PalmaHandle(NULL,NULL));
    extra_result(h_hid_PalmaHandle(&h,&id));
    assert(h==0);
    extra_result(h_hid_PalmaInit(&h));
    extra_result(h_hid_PalmaBind(&h,out,1));
    extra_result(h_hid_PalmaOpInfo(out,&h));
    extra_result(h_hid_PalmaPlay(&h,&index));
    extra_result(h_hid_PalmaFr(&h,out));
    extra_result(h_hid_PalmaStepRead(&h));
    extra_result(h_hid_PalmaStepOn(&h,1));
    extra_result(h_hid_PalmaStepReset(&h));
    extra_result(h_hid_PalmaAppRead(&h,1,8));
    extra_result(h_hid_PalmaAppWrite(&h,1,8,out));
    extra_result(h_hid_PalmaCode(&h));
    extra_result(h_hid_PalmaCodeOff(&h));
    extra_result(h_hid_PalmaActWrite(&h,&index,out));
    extra_result(h_hid_PalmaLed(&h,&index,out,256));
    extra_result(h_hid_PalmaWave(&h,out,&index,out,256,128));
    extra_result(h_hid_PalmaDbGet(&h));
    extra_result(h_hid_PalmaDbSet(&h,2));
    extra_result(h_hid_PalmaSuspend(&h,out));
    extra_result(h_hid_PalmaLogRead(&h,&index));
    extra_result(h_hid_PalmaLogReset(&h,&index));
    emit(out,sizeof out);
}
static void check_extra(void) {
    check_touch_history();
    check_mouse_sensor();
    check_vibration();
    check_disconnected();
}
