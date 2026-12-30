#include "pad_slots.h"
#include <stdlib.h>
typedef struct { uint32_t id; float x,y; } dm_touch;
extern void dm_touch_set(const dm_touch *,int);
extern void dm_touch_mode_change(void);
extern int touch_fill_n(void *,int,uint64_t,int);
extern int gesture_fill(void *,int,uint64_t);
#define REF(name) extern __typeof__(name) ref_##name
REF(dm_touch_set);
REF(dm_touch_mode_change);
REF(touch_fill_n);
REF(gesture_fill);
REF(pad_slot_of);
REF(pad_slot_take);
REF(pad_slot_take_lowest);
REF(pad_slot_ready);
REF(pad_slot_free);
REF(pad_slot_mask);
REF(pad_slots_reset);
REF(pad_slot_hold_until_release);

static unsigned trial,step;
static uint32_t random_word(void) {
    static uint32_t state=0xbbc6b524;
    state^=state<<13;state^=state>>17;state^=state<<5;
    return state;
}
#define CHECK(a) do { if (!(a)){fprintf(stderr,"controls trial %u step %u: %s\n",trial,step,#a);exit(1);} } while (0)
static void controllers(void){
    static int devices[21];
    static const char *names[]={NULL,"","controller","Keyboard","pad 2","pad 3",
            "this nickname is considerably longer than the maximum stored name of a single player",
            "Gamepad • 4", "pad 1"};
    pad_slots rust,c;
    pad_slots_reset(&rust);ref_pad_slots_reset(&c);
    for(step=0;step<500;step++){
        unsigned id=random_word()%21;
        const void *owner=id?devices+id:NULL;
        const char *name=names[random_word()%(sizeof(names)/sizeof(*names))];
        uint64_t buttons=random_word()&1?(UINT64_C(1)<<(random_word()%64)):0;
        switch(random_word()%9){
            case 0: case 1:
                CHECK(pad_slot_take(&rust,owner,name)==ref_pad_slot_take(&c,owner,name));break;
            case 2:
                CHECK(pad_slot_take_lowest(&rust,owner,name)==ref_pad_slot_take_lowest(&c,owner,name));break;
            case 3:
                pad_slot_hold_until_release(&rust,owner);ref_pad_slot_hold_until_release(&c,owner);break;
            case 4:case 5:
                CHECK(pad_slot_ready(&rust,owner,buttons)==ref_pad_slot_ready(&c,owner,buttons));break;
            default:
                CHECK(pad_slot_free(&rust,owner)==ref_pad_slot_free(&c,owner));break;
        }
        CHECK(pad_slot_of(&rust,owner)==ref_pad_slot_of(&c,owner));
        CHECK(pad_slot_mask(&rust)==ref_pad_slot_mask(&c));
        CHECK(!memcmp(&rust,&c,sizeof c));
    }
}
static void taps(void){
    static uint64_t now=0;
    for(step=0;step<200;step++){
        dm_touch points[20];
        unsigned n=random_word()%21;
        for(unsigned i=0;i<n;i++){
            points[i].id=random_word()%21;
            points[i].x=(float)((int)(random_word()%2001)-500)*0.001f;
            points[i].y=(float)((int)(random_word()%2001)-500)*0.001f;
        }
        dm_touch_set(points,n);ref_dm_touch_set(points,n);
        now+=1000000ull*(random_word()%600);
        if (random_word()%19==0){dm_touch_mode_change();ref_dm_touch_mode_change();}
        uint8_t a[16*0x60+2],b[sizeof a];
        memset(a,0xdd,sizeof a);memset(b,0xdd,sizeof b);
        int size=(int)(random_word()%22)-2;
        int handheld=random_word()%3;
        if(random_word()%4){
            CHECK(touch_fill_n(a+1,size,now,handheld)==ref_touch_fill_n(b+1,size,now,handheld));
            CHECK(!memcmp(a,b,sizeof a));
        }
        if(random_word()%3){
            CHECK(gesture_fill(a+1,size,now)==ref_gesture_fill(b+1,size,now));
            CHECK(!memcmp(a,b,sizeof a));
        }
    }
}
int main(void) {
    for(trial=0;trial<200;trial++){
        controllers();
        taps();
    }
    puts("200 independent player-slot schedules (100000 operations), 40000 multi-touch updates and gesture samples matched");
}
