#!/bin/sh
# Only synthetic stores. Both upstream fixtures create their own mkdtemp
# trees and invoke child processes with explicit paths under those trees.
set -eu
cd "$(dirname "$0")/../.."
host=$PWD/engine/dm/host
work=$(mktemp -d)
trap 'rm -r "$work"' EXIT
cpu=${FEO_CPU:-native}
case ${FEO_SANITIZER:-} in
    "") flags= ;;
    address) flags="-g -fsanitize=address" ;;
    thread) flags= ;;
    *) echo 'Use address or thread with FEO_SANITIZER' >&2; exit 2 ;;
esac
run() {
    home="$work/$1"
    shift
    mkdir -p "$home"
    env -i PATH=/usr/bin:/bin HOME="$home" CFFIXED_USER_HOME="$home" TMPDIR="$home" "$@" \
        2>"$work/log" || { tail -25 "$work/log" >&2; exit 1; }
}
if [ "${FEO_SANITIZER:-}" = thread ]; then
    # The race detector needs a matching instrumented standard library.
    cp native/account_users.rs "$work/lib.rs"
    cp native/checks/account_users.rs "$work/main.rs"
    cat > "$work/Cargo.toml" <<'TOML'
[package]
name = "account_check"
edition = "2024"
version = "0.1.0"
[lib]
path = "lib.rs"
crate-type = ["staticlib"]
[[bin]]
name = "trials"
path = "main.rs"
[profile.dev]
panic = "abort"
opt-level = 1
TOML
    cd "$work"
    target=aarch64-apple-darwin
    export CARGO_TARGET_DIR="$work/target"
    export RUSTFLAGS="-Ctarget-cpu=$cpu -Zsanitizer=thread -Dwarnings"
    cargo +nightly build --offline -q --lib -Zbuild-std=std,panic_abort --target "$target"
    cargo +nightly rustc --offline -q --bin trials -Zbuild-std=std,panic_abort --target "$target" \
        -- -C "link-arg=$work/target/$target/debug/libaccount_check.a"
    run races "target/$target/debug/trials" stress
    exit
fi
build() {
    if [ "${FEO_SANITIZER:-}" = address ]; then set -- +nightly -Zsanitizer=address "$@"; fi
    rustc "$@" -O -Cpanic=abort -Ctarget-cpu="$cpu" --edition=2024 -Dwarnings
}
build --crate-type staticlib native/account_users.rs -o "$work/users.a"
clang -O2 -mcpu="$cpu" $flags -c "$host/hle_account_users.c" -o "$work/reference.o"
for side in reference rust; do
    if [ "$side" = reference ]; then library="$work/reference.o"; else library="$work/users.a"; fi
    build native/checks/account_users.rs -C "link-arg=$library" -o "$work/trials"
    run "$side" "$work/trials" > "$work/$side.out"
done
test -s "$work/reference.out"
cmp "$work/reference.out" "$work/rust.out"
echo '256 registries, 256 corrupt inputs and 4096 nickname, user and save-path cases matched'
run races "$work/trials" stress

for trial in t_account t_account_save; do
    set --
    if [ "$trial" = t_account_save ]; then set -- "$host/tests/t_fs_stub.c" "$host/save_sync.c"; fi
    clang -O1 -mcpu="$cpu" $flags -Wall -Werror -Wno-unused-function -I"$host" \
        "$host/tests/$trial.c" "$host/hle_bigstack.c" "$@" "$work/users.a" -o "$work/$trial"
    run home "$work/$trial"
done
