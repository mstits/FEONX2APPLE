#!/bin/sh
# Only Foundation objects and fixture metadata. Neither side opens files,
# consults preferences, links AppKit or calls the host service.
set -eu
cd "$(dirname "$0")/../.."
work=$(mktemp -d "${TMPDIR:-/tmp}/front-picker.XXXXXXXX")
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
cc=${CC:-clang}
set --
case ${FEO_SANITIZER:-} in
    "") san= ;;
    address) san=-fsanitize=address; set -- +nightly -Zsanitizer=address ;;
    *) echo 'Use address with FEO_SANITIZER' >&2; exit 2 ;;
esac
export FEO_MSL_TABLE="$work/table.rs"
echo 'const COMPILER: &str = ""; static SHADERS: [Shader; 1] = [Shader::new(c"dummy", c"", b"")];' > "$FEO_MSL_TABLE"
sed -n '/^static NSString \*dm_mac_amiibo_dir(/,/^}$/p
        /^static void dm_mac_amiibo_scan_path(/,/^}$/p
        /^static void dm_mac_amiibo_open_panel(/,/^}$/p' \
    engine/dm/host/front_mac_live_settings_mac.inc > "$work/picker.inc"
# Redirect only these extern imports. Do not interpose on Foundation or libc.
sed -E 's/^    fn (getenv|lstat|access)\(/    #[link_name = "fixture_\1"] fn \1(/' \
    native/front_picker.rs > "$work/picker.rs"
for side in reference rust; do
    def=
    if [ "$side" = reference ]; then def=-DREFERENCE; fi
    "$cc" -mcpu="$cpu" -O2 $san -Wall -Wextra -Werror -fobjc-arc -fblocks -c $def \
        -I"$work" native/checks/front_picker.m -o "$work/$side.o"
    {
        echo '#[path="native/metal_library.rs"] mod metal_library;'
        if [ "$side" = rust ]; then echo "#[path=\"$work/picker.rs\"] mod front_picker;"; fi
        cat native/checks/front_picker.rs
    } | rustc "$@" --edition=2024 --cfg feo_host_msl --cfg "$side" -Dwarnings -O \
        -Ctarget-cpu="$cpu" -Cpanic=abort -Ccodegen-units=1 -C link-arg="$work/$side.o" \
        -l framework=Foundation - -o "$work/$side"
    if nm -u "$work/$side" | grep -E '(^|[[:space:]])_(access$|lstat|stat$|CFPreferences|dm_amiibo_scan|UTTypeData|OBJC_CLASS_\$_(NSOpenPanel|NSFileManager))'; then
        echo 'Unexpected live filesystem, preferences, service or picker import' >&2
        exit 1
    fi
    env -i PATH=/usr/bin:/bin HOME="$work" TMPDIR="$work" "$work/$side" > "$work/$side.out"
done
cmp "$work/reference.out" "$work/rust.out"
test "$(grep -c '^session ' "$work/rust.out")" = 512
test "$(grep -c '^panel ' "$work/rust.out")" = 1024
for marker in 'unreadableTitle' 'invalidFileTitle' 'alreadyActiveTitle' '^handoff ' '^focus' '^directory '; do
    grep -q "$marker" "$work/rust.out" || { echo "Missing picker coverage for $marker" >&2; exit 1; }
done
echo 'File picker matched 512 simulated sessions with synthetic paths, metadata and delayed panel completions'
