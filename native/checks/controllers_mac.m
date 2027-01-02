// SPDX-License-Identifier: MIT
// Copyright (c) 2026 nxnative contributors
#import "controllers_mac.h"
#import "haptics_apple.h"
#import "pad_switch2_apple.h"
#import <IOKit/hid/IOHIDManager.h>
#include "dm.h"
#include "pad_map.h"
#include <assert.h>

// IOHIDManager and a synthetic HID collection. Discovery is driven entirely
// by this fixture. The test binary has no IOKit framework dependency.
static IOHIDDeviceCallback on_add, on_remove;
static int iface, native_support;
IOHIDManagerRef IOHIDManagerCreate(CFAllocatorRef a, IOOptionBits bits) {
    assert(!a && bits == kIOHIDManagerOptionIndependentDevices);
    return (IOHIDManagerRef)CFRetain(CFSTR("manager"));
}
void IOHIDManagerSetDeviceMatchingMultiple(IOHIDManagerRef m, CFArrayRef keys) {
    assert(m && CFArrayGetCount(keys)==4);
}
void IOHIDManagerRegisterDeviceMatchingCallback(IOHIDManagerRef m, IOHIDDeviceCallback cb,void *ctx) { assert(m && !ctx); on_add=cb; }
void IOHIDManagerRegisterDeviceRemovalCallback(IOHIDManagerRef m, IOHIDDeviceCallback cb,void *ctx) { assert(m && !ctx); on_remove=cb; }
void IOHIDManagerScheduleWithRunLoop(IOHIDManagerRef m, CFRunLoopRef rl, CFStringRef mode) {
    assert(m && rl==CFRunLoopGetMain() && CFEqual(mode,kCFRunLoopCommonModes));
}
IOReturn IOHIDManagerOpen(IOHIDManagerRef m,IOOptionBits bits) { assert(m && !bits);return 0; }
CFTypeRef IOHIDDeviceGetProperty(IOHIDDeviceRef d,CFStringRef k) {return (__bridge CFTypeRef)((__bridge NSDictionary *)d)[(__bridge NSString *)k];}
io_service_t IOHIDDeviceGetService(IOHIDDeviceRef d) {return [((__bridge NSDictionary *)d)[@"registry"] unsignedIntValue];}
kern_return_t IORegistryEntryGetRegistryEntryID(io_registry_entry_t s,uint64_t *out){*out=s;return 0;}
CFTypeRef IORegistryEntrySearchCFProperty(io_registry_entry_t s,const io_name_t plane,CFStringRef key,CFAllocatorRef a,IOOptionBits opt) {
    assert(s && !strcmp(plane,"IOService") && CFEqual(key,CFSTR("bInterfaceNumber")) && !a && opt==3);
    return CFRetain((__bridge CFTypeRef)@(iface));
}
CFArrayRef IOHIDDeviceCopyMatchingElements(IOHIDDeviceRef d,CFDictionaryRef dict,IOOptionBits opt){
    assert(!dict && !opt);
    id v=((__bridge NSDictionary *)d)[@"elements"];
    return v ? CFRetain((__bridge CFArrayRef)v) : NULL;
}
IOHIDElementType IOHIDElementGetType(IOHIDElementRef e){return [((__bridge NSArray *)e)[0] intValue];}
uint32_t IOHIDElementGetReportID(IOHIDElementRef e){return [((__bridge NSArray *)e)[1] intValue];}
uint32_t IOHIDElementGetReportSize(IOHIDElementRef e){return [((__bridge NSArray *)e)[2] intValue];}
uint32_t IOHIDElementGetReportCount(IOHIDElementRef e){return [((__bridge NSArray *)e)[3] intValue];}
Boolean IOHIDElementIsArray(IOHIDElementRef e){return [((__bridge NSArray *)e)[4] boolValue];}
Boolean CFPreferencesAppSynchronize(CFStringRef domain){ assert(domain);return YES; }
CFPropertyListRef CFPreferencesCopyAppValue(CFStringRef key,CFStringRef domain){ (void)key;(void)domain;abort(); }
void CFPreferencesSetAppValue(CFStringRef key,CFPropertyListRef value,CFStringRef domain){ (void)key;(void)value;(void)domain;abort(); }
static NSArray *listed;
@interface GCController (Test)
+ (NSArray *)testControllers;
+ (BOOL)testSupportsHIDDevice:(IOHIDDeviceRef)d;
@property(class) BOOL testMonitor;
@end
@implementation GCController (Test)
+ (NSArray *)testControllers{return listed;}
+ (BOOL)testSupportsHIDDevice:(IOHIDDeviceRef)d{assert(d);return native_support;}
+ (BOOL)testMonitor{return NO;}
+ (void)setTestMonitor:(BOOL)b{printf("monitor %d\n",b);}
@end

// Record observable effects, including ordering around a focus transition.
static dm_switch2_front front;
static s2_pad *switch_pads;
int dm_switch2_start(const dm_switch2_front *f){front=*f;return 1;}
s2_pad *dm_switch2_pads(void){return switch_pads;}
void dm_switch2_active(int on){printf("s2 %d\n",on);}
void dm_switch2_rumble(const dm_haptic_state *s){assert(s);}
void front_home_poll(void){puts("home");}
void front_game_input(void){puts("input");}
void front_mac_screenshot_take(void){puts("screenshot");}
int front_cp_poll(void){printf("poll %d %d\n",front_controllers_waiting(),front_controllers_connected_count());return 0;}
void dm_pad_players(uint32_t m){printf("mask %u\n",m);}
void dm_pad_set_player(int p,uint64_t b,int32_t x,int32_t y,int32_t z,int32_t w){
    assert(p>=0 && p<8);printf("pad %d %llx %d %d %d %d\n",p,(unsigned long long)b,x,y,z,w);
}
void dm_pad_motion(int p,const dm_motion *m){assert(!m);printf("pad-clear %d\n",p);}
void dm_motion_clear(int p){printf("clear %d\n",p);}
void dm_motion_set(int p,const float a[3],const float r[3]){printf("motion %d %g %g %g %g %g %g\n",p,a[0],a[1],a[2],r[0],r[1],r[2]);}
void dm_motion_clear_hid(int p){printf("hid-clear %d\n",p);}
void dm_motion_set_hid(int p,const float a[3],const float r[3],uint64_t t){assert(t && a && r);printf("hid-motion %d\n",p);}
void dm_motion_clear_joy(int p,int side){printf("joy-clear %d %d\n",p,side);}
void dm_joy_set(int p,int side,uint64_t b,int32_t x,int32_t y){assert(!b && !x && !y);printf("joy %d %d\n",p,side);}
void dm_joy_attach(int p,uint32_t sides){assert(!sides);printf("joy-attach %d\n",p);}
void dm_touch_set(const dm_touch *t,int n){printf("touch %d %u %g %g\n",n,n?t->id:0,n?t->x:0,n?t->y:0);}
void dm_haptics_apple_controller(int p,GCController *c){printf("haptics %d %d\n",p,c!=nil);}
void dm_haptics_apple_hold(int on){printf("hold %d\n",on);}
static void count_changed(int n){printf("count %d\n",n);}

// Only the fields the reference reads are supplied. Rust takes its snapshots
// through the corresponding named accessors, sharing these exact fixtures.
typedef struct {uint64_t buttons;int32_t s[4];int guide;} State;
typedef struct {char name[64];State st;} gip_pad;
typedef struct {char name[64];State st;int twin,virtual_hid,sink,full,rumble;uint64_t pro_m;int32_t pro_s[4];} hid_pad;
typedef struct {int have;} Side;
typedef struct Joy {char name[64];State st;Side *side[2];struct Joy *next;} jc1_pad;
static jc1_pad *g_jc1_pads;
static int g_jc1_manager=1,g_pro_sticks=1;
enum { PRO_MODEL_PRO, PRO_MODELS=3 };
void gippad_start(void){}
void hidpad_start(void){}
void dm_jc1_start(int merge){printf("jc1-start %d\n",merge);}
void dm_jc1_active(int on){printf("jc1 %d\n",on);}
void dm_jc1_rumble(const dm_haptic_state *s){assert(s);puts("rumble-joy");}
void dm_hidpad_rumble(const dm_haptic_state *s){assert(s);puts("rumble-hid");}
void dm_haptics_apple_set_sink(int p,void (*f)(const dm_haptic_state *)){
    printf("sink %d %d\n",p,!f?0:f==dm_jc1_rumble?1:f==dm_hidpad_rumble?2:f==dm_switch2_rumble?3:-1);
}
void jc1_rumble_clear_all(void){puts("clear-joy");}
void hidpad_rumble_clear_all(void){puts("clear-hid");}
int jc1_manager_active(void){return g_jc1_manager;}
int jc1_gc_unread(GCController *c){(void)c;return 0;}
int hidpad_gc_unread(GCController *c){(void)c;return 0;}
void hidpad_gc_connected(GCController *c){assert(c);puts("connected");}
void hidpad_gc_disconnected(GCController *c){assert(c);puts("disconnected");}
void hidpad_gc_event(GCController *c){assert(c);puts("event");}
void hidpad_twins_eval(GCController *c){printf("eval %d\n",c!=nil);}
void hidpad_twins_release(void){puts("release");}
void hidpad_twins_take(GCController *c){printf("take %d\n",c!=nil);}
void hidpad_retry(void){puts("retry");}
int hidpad_rumbles(hid_pad *h){return h->rumble;}
int hidpad_full(hid_pad *h){return h->full;}
void hidpad_lights(hid_pad *h,int p){assert(h);printf("lights %d\n",p);}
uint64_t pad_hid_buttons(State *s){return s->buttons;}
void pad_hid_sticks(State *s,int32_t *st){memcpy(st,s->s,sizeof s->s);}
int jc1_pad_state(jc1_pad *j,uint64_t *b,int32_t *st){*b=j->st.buttons;pad_hid_sticks(&j->st,st);return !!j->side[1];}
int jc1_pad_home(jc1_pad *j){return j->st.guide;}
void jc1_pad_ab(jc1_pad *j,int *a,int *b){*a|=j->st.buttons&1;*b|=!!(j->st.buttons&2);}
void jc1_pad_sync(jc1_pad *j){assert(j);puts("sync");}
void jc1_sync_all(void){for(jc1_pad *p=g_jc1_pads;p;p=p->next)jc1_pad_sync(p);}
const char *gippad_name(gip_pad *g){return g->name;}
const char *jc1pad_name(jc1_pad *j){return j->name;}
const char *hidpad_name(hid_pad *h){return h->name;}
void gippad_state(gip_pad *g,uint64_t *b,int32_t *st,int *guide){*b=g->st.buttons;*guide=g->st.guide;pad_hid_sticks(&g->st,st);}
void jc1pad_buttons(jc1_pad *j,int *h,int *a,int *b,int *can){*h=jc1_pad_home(j);*a=*b=0;jc1_pad_ab(j,a,b);*can=j->side[1] && j->side[1]->have;}
void hidpad_state(hid_pad *h,uint64_t *b,int32_t *st){
    *b=h->full?h->pro_m:pad_hid_buttons(&h->st);memcpy(st,h->full?h->pro_s:h->st.s,sizeof h->pro_s);
}
int hidpad_twin_or_virtual(hid_pad *h){return h->twin || h->virtual_hid;}
int pro_sticks_enabled(void){return g_pro_sticks;}
int pro_model_of_controller(const char *cat,const char *vendor){(void)vendor;return cat && !strcmp(cat,"Switch Pro Controller")?0:-1;}
int dm_pro_sticks(int p,const int *nz,int32_t *st){if(!nz[3])st[3]=p+75;return 1;}
static int (*pro_snapshot)(int,int *);
void dm_motion_pro_start(void (*changed)(void),int (*read)(int,int *),void (*reread)(int)){
    assert(changed && reread);pro_snapshot=read;
}
void dm_motion_pro_players(const int *counts,const int *slots){printf("pro %d %d\n",counts[0],slots[0]);}
void dm_motion_pro_active(int on){printf("motion-active %d\n",on);}

#ifdef REFERENCE
static void hidpad_read(hid_pad *);
static void gippad_read(gip_pad *);
static void jc1pad_read(jc1_pad *);
#import "reference.h"
#else
void dm_mac_l10n_apply(id x){(void)x;}
void dm_mac_l10n_apply_alert(id x){(void)x;}
void dm_mac_l10n_apply_window(id x){(void)x;}
void dm_mac_l10n_apply_view(id x){(void)x;}
void hidpad_attach(hid_pad *),hidpad_read(hid_pad *),hidpad_detach(hid_pad *);
void gippad_attach(gip_pad *),gippad_read(gip_pad *),gippad_detach(gip_pad *);
void jc1pad_attach(jc1_pad *),jc1pad_read(jc1_pad *),jc1pad_detach(jc1_pad *);
int hidpad_available(IOHIDDeviceRef);
int hidpad_player(hid_pad *);
int jc1pad_player(jc1_pad *);
void hidpad_motion(hid_pad *,const float *,const float *,uint64_t);
size_t controller_panel_count(void);
void *controller_panel_pad(size_t,const char **,const char **,int *,int *,int *,int *);
static void check_panel_pad(size_t index,const char *expected,int assigned){
    const char *name=NULL,*model=NULL;
    int player=-2,map[24],pads[2],gyro;
    assert(controller_panel_pad(index,&name,&model,&player,map,pads,&gyro));
    assert(name && !strcmp(name,expected) && model);
    assert(assigned ? player>=0 : player==-1);
}
#endif

@interface Button:NSObject
@property(nonatomic) float value;
@property(nonatomic) NSInteger preferredSystemGestureState;
@property(nonatomic,copy) void (^pressedChangedHandler)(id,float,BOOL);
@end
@implementation Button
- (id)pressedInput{return self;}
- (BOOL)isPressed{return self.value>0;}
- (BOOL)conformsToProtocol:(Protocol *)protocol{return protocol==@protocol(GCLinearInput) || [super conformsToProtocol:protocol];}
@end
@interface Stick:NSObject
@property Button *xAxis,*yAxis,*up,*down,*left,*right;
@end
@implementation Stick
- (instancetype)init{
    if((self=[super init])){_xAxis=[Button new];_yAxis=[Button new];_up=[Button new];_down=[Button new];_left=[Button new];_right=[Button new];}
    return self;
}
@end
@interface Sensor:NSObject
@property BOOL hasGravityAndUserAcceleration,hasRotationRate,sensorsRequireManualActivation,sensorsActive;
@property GCAcceleration acceleration,gravity,userAcceleration;
@property GCRotationRate rotationRate;
@property(copy) void (^valueChangedHandler)(id);
@end
@implementation Sensor @end
@interface Controller:NSObject
@property NSString *vendorName,*productCategory;
@property NSInteger playerIndex;
@property NSTimeInterval lastEventTimestamp,lastEventLatency;
@property dispatch_queue_t queue;
@property(copy) void (^elementValueDidChangeHandler)(id,id);
@property NSDictionary<NSString *,Button *> *buttons;
@property Sensor *motion;
@property Stick *dpad,*leftThumbstick,*rightThumbstick;
@end
@implementation Controller
- (id)extendedGamepad{return self;}
- (id)physicalInputProfile{return self;}
- (id)input{return self;}
- (id)capture{return self;}
- (id)haptics{return nil;}
- (id)buttonHome{return self.buttons[GCInputButtonHome];}
- (id)buttonA{return self.buttons[GCInputButtonA];}
- (id)buttonB{return self.buttons[GCInputButtonB];}
- (id)dpads{return @{GCInputDirectionPad:self.dpad,GCInputLeftThumbstick:self.leftThumbstick,GCInputRightThumbstick:self.rightThumbstick};}
- (instancetype)init{
    if((self=[super init])){
        _playerIndex=-1;_lastEventTimestamp=4;_lastEventLatency=1;_vendorName=@"Synthetic";
        _motion=[Sensor new];_motion.hasRotationRate=YES;_motion.sensorsRequireManualActivation=YES;
        _motion.acceleration=(GCAcceleration){1,-2,3};_motion.gravity=(GCAcceleration){1,2,3};_motion.userAcceleration=(GCAcceleration){0,1,1};
        _dpad=[Stick new];_leftThumbstick=[Stick new];_rightThumbstick=[Stick new];
        NSMutableDictionary *keys=[NSMutableDictionary dictionary];
        for(NSString *key in @[GCInputButtonA,GCInputButtonB,GCInputButtonX,GCInputButtonY,GCInputLeftTrigger,GCInputRightTrigger,
            GCInputButtonMenu,GCInputButtonHome,GCInputButtonShare,GCInputXboxPaddleOne,GCInputBackLeftButton(1)])keys[key]=[Button new];
        _buttons=keys;
    }
    return self;
}
@end

static void sample(Controller *c){
    int home,a,b,can,up,down,aa,bb;
    GCController *holder=front_controllers_quit_buttons(&home,&a,&b,&can);
    front_controllers_menu_dirs(&up,&down);front_controllers_applet_buttons(&aa,&bb);
    printf("state %d %d %d%d%d%d %d %d%d %d%d %ld %d\n",front_controllers_connected_count(),front_controllers_waiting(),
        home,a,b,can,(id)holder==c,up,down,aa,bb,(long)c.playerIndex,c.motion.sensorsActive);
}
static uint32_t rng;
static uint32_t next_value(void){rng=rng*1664525u+1013904223u;return rng;}
static void session(int i){
    printf("session %d\n",i);
    native_support=i&1;iface=i%9-1;
    NSDictionary *device=@{@"VendorID":@(i%7?0x28de:0x057e),@"ProductID":@(i%7?0x1302+i%4:0x2006),
        @"registry":@(i%11),@"PrimaryUsagePage":@1,@"PrimaryUsage":@(i%3?5:6),
        @"elements":@[@[@1,@(i%3?0x42:0x45),@8,@(41+i%9),@(i%4!=0)]]};
    IOHIDDeviceRef hid=(__bridge IOHIDDeviceRef)device;
    printf("available %d\n",hidpad_available(hid));
    on_add(NULL,i%2,NULL,hid);
    Controller *c=[Controller new];c.productCategory=@[@"Extended Gamepad",@"Switch Pro Controller",@"Joy-Con (L/R)"][i%3];
    listed=@[c];
    [NSNotificationCenter.defaultCenter postNotificationName:GCControllerDidConnectNotification object:c];
    assert(c.elementValueDidChangeHandler && c.queue==dispatch_get_main_queue());
    c.buttons[GCInputButtonA].value=1;c.lastEventTimestamp=5;c.elementValueDidChangeHandler(c,nil);
    assert(!front_controllers_connected_count());
#ifndef REFERENCE
    assert(controller_panel_count()==1);
    check_panel_pad(0,"Synthetic",0);
#endif
    c.lastEventTimestamp=6;c.elementValueDidChangeHandler(c,nil);
    assert(front_controllers_connected_count()==1);
#ifndef REFERENCE
    check_panel_pad(0,"Synthetic",1);
#endif
    c.motion.hasGravityAndUserAcceleration=i&1;
    for(int t=0;t<5;t++){
        c.motion.rotationRate=(GCRotationRate){1,2,t==0?NAN:t<3?3:t};
        assert(c.motion.valueChangedHandler);c.motion.valueChangedHandler(c.motion);
    }
    int nz[4]={0};
    if(pro_snapshot(0,nz))printf("nz %d %d %d %d\n",nz[0],nz[1],nz[2],nz[3]);
    hid_pad h={.name="Synthetic HID",.twin=i&1,.virtual_hid=(i>>1)&1,.full=(i>>2)&1,.rumble=(i>>3)&1};
    gip_pad g={.name="Synthetic GIP"};
    Side right={1};jc1_pad j={.name="Synthetic Joy",.side={NULL,&right}};
    g_jc1_pads=&j;hidpad_attach(&h);gippad_attach(&g);jc1pad_attach(&j);
#ifndef REFERENCE
    assert(controller_panel_count()==4);
    check_panel_pad(1,"Synthetic HID",hidpad_player(&h)>=0);
    check_panel_pad(3,"Synthetic Joy",jc1pad_player(&j)>=0);
#endif
    s2_pad s={.name="Synthetic Switch"};
    s.st.pro.have=1;s.st.pro.r.lx=s.st.pro.r.ly=s.st.pro.r.rx=s.st.pro.r.ry=2048;switch_pads=&s;
    assert(front.attach(&s));
    for(int t=0;t<7;t++){
        uint32_t bits=next_value();
        c.lastEventTimestamp++;
        c.buttons[GCInputButtonA].value=bits&1;c.buttons[GCInputButtonB].value=(bits>>1)&1;
        c.buttons[GCInputButtonX].value=(bits>>2)&1;c.buttons[GCInputButtonY].value=(bits>>3)&1;
        c.buttons[GCInputLeftTrigger].value=(float[]){0,.06f,.25f,.251f,.9f,1,0}[t];
        c.buttons[GCInputRightTrigger].value=(bits>>4)&1;c.buttons[GCInputButtonHome].value=(bits>>5)&1;
        c.dpad.up.value=(bits>>6)&1;c.dpad.down.value=(bits>>7)&1;
        c.leftThumbstick.xAxis.value=(int16_t)next_value()/32767.f;c.leftThumbstick.yAxis.value=(int16_t)next_value()/32767.f;
        c.rightThumbstick.xAxis.value=(int16_t)next_value()/32767.f;c.rightThumbstick.yAxis.value=t?0:0.7f;
        c.elementValueDidChangeHandler(c,nil);c.buttons[GCInputButtonHome].pressedChangedHandler(nil,0,YES);
        h.st.buttons=bits&65535;h.pro_m=next_value()&65535;g.st.buttons=next_value()&65535;j.st.buttons=next_value()&65535;
        for(int k=0;k<4;k++){h.st.s[k]=(int16_t)next_value();h.pro_s[k]=(int16_t)next_value();g.st.s[k]=(int16_t)next_value();j.st.s[k]=(int16_t)next_value();}
        g.st.guide=bits&1;j.st.guide=(bits>>1)&1;
        hidpad_read(&h);gippad_read(&g);jc1pad_read(&j);
        const float v[3]={1,2,3};hidpad_motion(&h,v,v,100+i);
        s.st.pro.r.buttons=next_value();front.read(&s);
        printf("players %d %d %d %d\n",hidpad_player(&h),jc1pad_player(&j),front.player(&s),front.blocked());
        sample(c);
        switch(t){
            case 0:front_controllers_mouse(&(dm_touch){42,.12,.71});front_controllers_quit_prompt(1);break;
            case 1:front_controllers_quit_prompt(0);front_controllers_applet(1);break;
            case 2:front_controllers_applet(0);front_controllers_focus(0);break;
            case 3:front_controllers_focus(1);front_controllers_window(0);break;
            case 4:front_controllers_window(1);front_controllers_miniaturized(1);break;
            case 5:front_controllers_miniaturized(0);front_controllers_modal(1);break;
            case 6:front_controllers_modal(0);front_controllers_mouse(NULL);break;
        }
    }
    if(i%3==0){
        front_controllers_reassign();sample(c);
        gippad_read(&g);g.st.buttons=0;gippad_read(&g);g.st.buttons=1;gippad_read(&g);sample(c);
    }
    int owners[9]={0},slots[9];
    for(int k=0;k<9;k++){
        slots[k]=front_controllers_kbd_slot_join(&owners[k],"keys");
        printf("slot %d %d\n",slots[k],front_controllers_kbd_slot_of(&owners[k]));
    }
    s2_pad extra={.name="Full"};if(front.attach(&extra))front.detach(&extra);
    for(int k=0;k<9;k++)front_controllers_kbd_slot_leave(&owners[k],slots[k]);
    switch_pads=NULL;front.detach(&s);
    g_jc1_pads=NULL;jc1pad_detach(&j);gippad_detach(&g);hidpad_detach(&h);
    listed=@[];
    [NSNotificationCenter.defaultCenter postNotificationName:GCControllerDidDisconnectNotification object:c];
    assert(!c.elementValueDidChangeHandler && !front_controllers_connected_count());
#ifndef REFERENCE
    assert(!controller_panel_count());
#endif
    on_remove(NULL,0,NULL,hid);sample(c);
}
int main(int argc,char **argv){
    assert(argc==2);
    @autoreleasepool{
        int mode=atoi(argv[1]);rng=mode+1;
        setenv("DM_PAD_MERGE",mode==1?"1":"0",1);
        setenv("DM_PAD_BACKGROUND",mode&1?"1":"0",1);
        setenv("DM_PAD_PRESS_TO_JOIN",mode>=2?"1":"0",1);
        setenv("DM_PAD_LETTERS",mode>=2?"1":"0",1);
        setenv("DM_KBD_PLAYER",mode==3?"own":"shared",1);
        setenv("DM_STICK_DEADZONE_R",mode==2?"0":"default",1);
        if(mode)setenv("DM_PAD_MAP","A=X,X=none,ZL=Shake,GL=Y,GR=B",1);
        listed=@[];
        front_controllers_start();front_controllers_set_count_cb(count_changed);
        for(int i=0;i<64;i++)@autoreleasepool{session(i);}
        front_controllers_set_count_cb(NULL);
    }
}

// The pinned host has retired raw Triton handling. Fail immediately if that
// changes and the reference attempts to take ownership or write a report.
IOReturn IOHIDDeviceClose(IOHIDDeviceRef d,IOOptionBits flags){(void)d;(void)flags;abort();}
void IOHIDDeviceRegisterInputReportCallback(IOHIDDeviceRef d,uint8_t *buf,CFIndex n,IOHIDReportCallback cb,void *ctx){
    (void)d;(void)buf;(void)n;(void)cb;(void)ctx;abort();
}
IOReturn IOHIDDeviceSetReport(IOHIDDeviceRef d,IOHIDReportType t,CFIndex i,const uint8_t *p,CFIndex n){
    (void)d;(void)t;(void)i;(void)p;(void)n;abort();
}
void IOHIDDeviceUnscheduleFromRunLoop(IOHIDDeviceRef d,CFRunLoopRef rl,CFStringRef mode){(void)d;(void)rl;(void)mode;abort();}
boolean_t IOObjectConformsTo(io_object_t s,const io_name_t name){(void)s;(void)name;return 0;}
kern_return_t IOObjectRelease(io_object_t s){(void)s;return 0;}
kern_return_t IOObjectRetain(io_object_t s){(void)s;return 0;}
kern_return_t IORegistryEntryGetParentEntry(io_registry_entry_t s,const io_name_t plane,io_registry_entry_t *parent){
    (void)s;(void)plane;*parent=0;return 0;
}
