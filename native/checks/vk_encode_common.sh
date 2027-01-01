# Common scratch tree for the Vulkan encoder comparisons.
cpu=${FEO_CPU:-native}
original=engine/dm/gfx/vk/hle_vk.m
export FEO_VK_MSL="$work/dm/gfx/vk"
mkdir -p "$FEO_VK_MSL"
cp "$original" "$FEO_VK_MSL"
"${FEO_INSTALL:-target/release/feo-install}" adapt vk_encode "$work"
# Independently decode the pinned literal subset and compare every shader byte.
for shader in transfer conv; do
    sed -n "/^static const char ${shader}_msl\\[\\] =/,/\";$/p" "$original" |
        sed -e '1d' -e 's/^    "//' -e 's/";\{0,1\}$//' | tr -d '\n' |
        awk '{gsub(/\\n/,"\n"); printf "%s", $0}' >"$work/reference"
    test -s "$work/reference"
    cmp "$work/reference" "$FEO_VK_MSL/${shader}_msl.metal"
done
cp native/vk_metal.rs native/vk_format.rs native/vk_encode.rs "$work"
cp -R native/vk_encode "$work"
# Only the layout is needed. The fixture supplies pre_draw.
sed '/^unsafe extern "C" {/,$d' native/vk_draw.rs >"$work/vk_draw.rs"
cat >"$work/modules.rs" <<'RS'
#[allow(dead_code, unused_imports)]
mod vk_draw;
#[allow(dead_code, unused_imports)]
mod vk_encode;
mod vk_fan;
mod vk_format;
#[allow(dead_code)]
mod vk_metal;
RS
