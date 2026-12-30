// Built twice, once against the original inline functions and once against the
// Rust-linked host. Compare the complete maps, transitions and translated inputs.
#include "input_map.h"
#include <assert.h>

static uint32_t seed = 42;
static uint32_t word(void) {
    seed = seed * 1664525u + 1013904223u;
    return seed;
}

static void emit(uint64_t v) {
    assert(fwrite(&v, sizeof v, 1, stdout) == 1);
}

static void observe(const char *spec, key_map *keys, pad_map *pad) {
    emit(input_map_valid(spec, 0));
    emit(input_map_valid(spec, 1));
    emit(key_map_parse(keys, spec));
    emit(pad_map_parse(pad, spec));
    emit(pad_map_is_default(pad));
    assert(fwrite(keys, sizeof *keys, 1, stdout) == 1);
    assert(fwrite(pad, sizeof *pad, 1, stdout) == 1);
}

int main(void) {
    static const char *extra[] = {"GL","gR","PADDLE1","Paddle2","Paddle3","Paddle4",
                                  "BackL","BackR","BackL2","BackR2","Touchpad"};
    static const char *edge[] = {NULL,"",",",",,",",A=1","A=1,,","A=2,","b=123,GL=Shake",
                                 "A=127,B=128,X=020,Y=200","A=,y=99 ","GL=GR,BackR=A",
                                 "A=NONE,Up=56,RRight=126","\xff=A", "A=\xfe", "=none"};
    for (int trial=0;trial<200;trial++) {
        key_map keys;
        pad_map pad;
        key_state st;
        key_map_default(&keys);
        pad_map_default(&pad);
        key_state_clear(&st);
        observe(edge[trial % (sizeof edge/sizeof edge[0])], &keys, &pad);
        char spec[256];
        for (int j=0; j<27; j++) {
            snprintf(spec, sizeof spec,"%s=%u,%s=%s,%s=none,%s=%s",
                     im_names[j], word()%144, extra[(trial+j)%11], im_names[word()%27],
                     im_names[word()%27], im_names[word()%16], im_names[word()%16]);
            observe(spec,&keys,&pad);
            emit(pad_map_target(&pad,j));
        }
        for (unsigned code=0; code<140; code++) {
            emit(key_code_modifier(code));
            emit(key_code_bindable(code));
            emit(key_modifier_down(code,word()));
            emit(key_map_fn(&keys,code));
        }
        for (int event=0; event<256; event++) {
            uint32_t bits=word();
            unsigned code=(bits>>12)%140;
            emit(key_state_event(&st,&keys,code,bits&1,bits&2));
            emit(st.held);
            emit(key_state_buttons(st.held));
            int32_t axis[4];
            key_state_sticks(st.held,&axis[0],&axis[1],&axis[2],&axis[3]);
            assert(fwrite(axis,sizeof axis,1,stdout)==1);
            uint64_t buttons = (uint64_t)word()<<32;
            buttons |= word();
            emit(pad_map_apply(&pad,buttons));
            emit(pad_map_apply_back(&pad,buttons));
            if ((event & 15)==0) {
                assert(fwrite(&st,sizeof st,1,stdout)==1);
                observe(edge[word()%(sizeof edge/sizeof edge[0])],&keys,&pad);
            }
        }
        for (int code=127;code>=0;code--) emit(key_state_event(&st,&keys,code,0,0));
        assert(!st.held);
#ifdef FEO_HOST
        assert(!pad_map_target(&pad,-1) && !pad_map_target(&pad,IM_PAD_N));
        pad.to[1]=127;
        assert(!pad_map_target(&pad,1));
#endif
    }
}
