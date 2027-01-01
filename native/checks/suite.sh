#!/bin/sh
# Run serially so the CPU timing comparisons don't compete with other tests.
set -eu
cd "$(dirname "$0")/../.."
export FEO_CPU=${FEO_CPU:-native}
cargo build --release --locked -p feo-install --bin feo-install --bin feo-compile
for test in metal_attachments metal_hazards metal_manifest metal_pipeline metal_registry \
    metal_residency metal_surfaces metal_tiles metal_timing \
    metal_archive_cpu metal_pack metal_pass metal_spans metal_state metal_vertex \
    metal_bindings metal_commands metal_indices metal_learning metal_shader_map metal_sparse \
    metal_dirty metal_mdx metal_pending metal_pool metal_reports metal_write \
    nvn_record nvn_sparse nvn_upload nvn_scheduler nvn_movie nvn_vm \
    metal_late_warm metal_late_export metal_late_pool metal_late_image metal_late_buffers \
    metal_late_indices metal_late_defer metal_late_alias metal_late_hdr metal_late_link \
    nvn_map nvn_present nvn_present_config nvn_present_display nvn_present_stats \
    nvn_acquire nvn_bind nvn_draw nvn_program nvn_scaler nvn_submit nvn_sync nvn_resource nvn_write \
    nvn_buffer nvn_commands nvn_device nvn_objects nvn_pools nvn_queue nvn_sampler nvn_texture \
    front front_catalog front_cursor front_devices front_dialog front_display front_fullscreen front_hdr \
    front_home front_hud front_input front_keymap front_lifecycle front_menu front_picker front_power \
    front_prefs front_prompt front_screen front_settings front_shot front_view front_window \
    vk_caps vk_cmd vk_desc vk_format vk_record \
    vk_memory vk_image vk_view vk_pipeline vk_submit vk_sync vk_swap vk_lookup \
    vk_table vk_shader vk_pass vk_bind vk_draw vk_fan vk_transfer vk_replay \
    gl_buffer gl_capture gl_draw gl_egl gl_encoder gl_fixed gl_framebuffer gl_lookup gl_names gl_program gl_query gl_raster gl_sampler gl_shader gl_texture gl_texture_bind gl_transfer gl_uniform gl_upload \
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
