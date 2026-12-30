// Pure synthetic frame sequences. Both policies see exactly the same clocks.
#include "nvn_pace.h"
#include "nvn_link_drain.h"
#include "reference.h"
#include <assert.h>
#include <stdio.h>
#include <string.h>

#define EQ(fn, ...) assert(fn(__VA_ARGS__)==ref_##fn(__VA_ARGS__))

int main(void) {
    const int screens[]={0,30,48,50,60,75,90,120,144,165,240};
    int total=0, latches=0;
    for(unsigned trial=0;trial<200;trial++) {
        int rate=30<<(trial%3), screen=screens[trial%11], vrr=(trial/3)%2;
        double override=(trial%13==0)?1.0/90:0;
        EQ(nvn_link_tick_period,rate,override,screen,vrr);
        double tick=nvn_link_tick_period(rate,override,screen,vrr);
        EQ(nvn_period_hz,tick);
        EQ(nvn_screen_too_slow,rate,screen);
        uint64_t period=(uint64_t)(tick*1e9),now=1;
        nvn_pacer p={0},q={0};
        nvn_link_latch_health a={0},b={0};
        nvn_link_drain x,y;
        memset(&x,0,sizeof x); memset(&y,0,sizeof y);
        for (unsigned i=0;i<1600;i++) {
            unsigned index=i+trial;
            now += index%31?period-10:period*3;
            if(index%13==0) {
                nvn_pace_follow(&p,now);
                ref_nvn_pace_follow(&q,now);
            } else {
                uint64_t step=index%109?period:0;
                assert(nvn_pace(&p,now,step)==ref_nvn_pace(&q,now,step));
            }
            assert(p.target==q.target);
            double cb=now*1e-9;
            double room=tick*((trial%7+1)*0.5);
            double lead=(trial%9==0?-1.0:tick/12);
            double gpu=(trial%5==0?-1.0:room*(trial%4==0?0.99:0.25));
            double gap=index%137==0?0.3:(index%17==0?tick*1.5:tick);
            double age=i<600?tick*2.25:i<1300?-tick*0.1:tick*0.95;
            int late=index%103==0,fresh=i<8;
            a.prev=b.prev=index%43!=0;
            EQ(nvn_link_latch_reach,room,tick);
            EQ(nvn_link_latch_wait,cb,cb+room,tick,index%13,i,i%211==0);
            assert(nvn_link_latch_check(&a,gap,tick,late,fresh)==ref_nvn_link_latch_check(&b,gap,tick,late,fresh));
            assert(!memcmp(&a,&b,sizeof a));
            EQ(nvn_link_drain_spare,age,tick);
            EQ(nvn_link_latch_spare,age,lead,gpu,room,tick);
            double blocked=i%571==0?0:tick*0.8;
            int ok=i%557!=0;
            int request=nvn_link_drain_next(&x,cb,age,tick,blocked,ok,lead,gpu,room);
            assert(request==ref_nvn_link_drain_next(&y,cb,age,tick,blocked,ok,lead,gpu,room));
            assert(!memcmp(&x,&y,sizeof x));
            total+=request!=0;
            latches+=(request&LINK_DRAIN_LATCH)!=0;
        }
    }
    assert(total>latches && latches>0);
    assert(nvn_pace(NULL,0,0)==0);
    assert(nvn_link_latch_check(NULL,1,1,0,0)==0);
    assert(nvn_link_drain_next(NULL,1,1,1,1,1,1,1,1)==0);
    assert(nvn_screen_too_slow(INT32_MAX,INT32_MAX)==0);
    printf("Pacing parity passed: 200 sequences, 320000 frames, %d drains, %d latch requests\n",total,latches);
}
