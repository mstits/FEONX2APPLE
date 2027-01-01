# Compile the pinned implementation and exercise exactly the same Rust
# fixture against it and the production loader. Source after selecting the
# sanitizer and compiler options in loader.sh or loader_sdk.sh.
loader_fixture() {
    unit=$1
    shift
    if [ -n "$san" ]; then set -- "$@" --cfg loader_asan; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -I"$host" \
        -DDM_LOG_IMPL -DDM_ARM32_IMPL -DDM_GAME_PROFILE_IMPL \
        -Xclang -fdump-record-layouts -c "$host/loader.c" -o "$work/loader.o" >"$work/layout"
    # Check dm.h independently of both Rust views of module_t.
    awk '
        $3 == "module_t" && $1 == "0" { record=1; next }
        record && $NF == "symh" && $1 == 2408 { h=1 }
        record && $NF == "loaded" && $1 == 2460 { l=1 }
        record && $NF == "arm32_desc" && $1 == 2576 { d=1 }
        record && /sizeof=/ { record=0; if (/sizeof=2616, align=8/) size=1 }
        END { exit !(h && l && d && size) }
    ' "$work/layout" || { echo 'Unexpected dm.h module ABI' >&2; exit 1; }

    # arm32_thumb_target is a static inline in arm32.h. Give the original
    # function external linkage so the ARM32 trials use it on both sides.
    sed '/arm32_thumb_target(/s/^static inline //' "$host/arm32.h" | \
        "$cc" -x c -mcpu="$cpu" -O2 $san -Wall -Werror -Wno-unused-function -Wno-pragma-once-outside-header \
            -DDM_ARM32_IMPL -c - -o "$work/thumb.o"
    for side in reference candidate; do
        (
            if [ "$side" = reference ]; then
                set -- "$@" --cfg reference -Clink-arg="$work/loader.o"
            fi
            rustc "$@" --edition 2024 -Ctarget-cpu="$cpu" -Cpanic=abort -Dwarnings -O \
                -Clink-arg="$work/thumb.o" -Clink-arg=-Wl,-dead_strip \
                "native/checks/$unit.rs" -o "$work/$side"
        )
    done
}
