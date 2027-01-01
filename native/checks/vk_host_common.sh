# Independently link all Rust Vulkan modules using the host build's single
# codegen unit. The old adapter supplies PFN declarations for the fixtures.
cpu=${FEO_CPU:-native}
original=engine/dm/gfx/vk/hle_vk.m
export FEO_VK_MSL="$work/dm/gfx/vk"
mkdir -p "$FEO_VK_MSL"
cp "$original" engine/dm/gfx/vk/hle_vk_teardown*.inc "$FEO_VK_MSL"
install=${FEO_INSTALL:-target/release/feo-install}
"$install" adapt vk_encode "$work"
for file in hle_vk.m hle_vk_teardown.inc hle_vk_teardown_decl.inc; do
    test ! -e "$FEO_VK_MSL/$file"
done
cp "$original" "$FEO_VK_MSL"
"$install" adapt vk "$work"
bridge="$FEO_VK_MSL/hle_vk.m"
for file in native/vk_*.rs native/dispatch.rs native/msl_mount.rs native/romfs.rs; do
    cp "$file" "$work"
    printf 'mod %s;\n' "$(basename "$file" .rs)"
done >"$work/modules.rs"
cp -R native/vk_device native/vk_encode native/vk_host "$work/"
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address)
        san="-fsanitize=address,undefined -fno-sanitize-recover=all"
        set -- +nightly -Zsanitizer=address -Coverflow-checks=yes ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
