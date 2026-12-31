#!/bin/sh
# Run serially so the CPU timing comparisons don't compete with other tests.
set -eu
cd "$(dirname "$0")/../.."
export FEO_CPU=${FEO_CPU:-native}
cargo build --release --locked -p feo-install --bin feo-install
for test in metal_dirty metal_mdx metal_pending metal_pool metal_reports metal_write \
    nvn_buffer nvn_commands nvn_device nvn_objects nvn_pools nvn_queue nvn_sampler nvn_texture \
    front front_dialog front_display front_hdr front_home front_hud front_input front_prefs front_settings front_shot front_view \
    vk_caps vk_cmd vk_desc vk_format vk_record \
    gl_draw gl_fixed gl_raster gl_shader gl_uniform \
    hapt \
    arm32 audio_host fs guest_file lan_discovery ldn loader loader_sdk loader_maps \
    net_backend regions save_sync svc thread vk_msl gl_state metal_ops nvn_owner nvn_state \
    controllers_mac hid kbd_mac mac_l10n pad_gip pad_hid pad_jc1 pad_panel pad_pro \
    ssl_apple audren jit net codec_video movie_parts movie_audio movie probe crash switch2_proto pad_switch2_apple haptics_apple nvn_dirty haptics_core audren_sv codec movie_avc web_apple sdk16 vk_prepare ro ssl resolve uemalloc misc movie_av1 oodle host_entry fpslock fps_upstream fps_settings count dirty reflection exl oe oe_launch audio mixer dualsense mic input_stream game_profile \
    account_users account friends offline libc_table fdstat mod_overlays glslc \
    dispatch lifecycle os_host sf_host vi_host \
    bigstack time_service ue_cvar album keyboard profile_db web_applet \
    guest_thread sdk_worker nv_bridge sdk_init stack_alloc error_dialog \
    sysprof memstat haptics msl_mount nvn_capture save_location session_events metal_library metal_helpers \
    video mapping controls touch bt_service hid_service irs_service services \
    layout texture formats primitive pacing renderer pipeline border gpu_keep gmem; do
    "native/checks/$test.sh"
done
cargo test --release --locked -p feo-install --test archive -- --ignored --nocapture
