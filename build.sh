#!/usr/bin/env bash
# hud 构建：源码 -> cargo-horizon-mod -> realign_std -> verify_mod。
set -euo pipefail
SDKROOT=/home/user/Doubao/chats/38457306144666114
ROOT=/home/user/Doubao/chats/38458259853370882
SRC=$ROOT/hud
S=$SDKROOT/sdkfinal/sdk-tree/target/mod-build/standalone/hud
OUT=$ROOT/out/hud.hmod

mkdir -p "$S/src" "$ROOT/out"
rm -f "$S/src"/*.rs
cp "$SRC/src/"*.rs "$S/src/"
cp "$SRC/horizon-mod.toml" "$S/"
cp "$SRC/Cargo.toml" "$S/"
if [[ -f "$SRC/icon.png" ]]; then cp "$SRC/icon.png" "$S/icon.png"; fi
export RUSTUP_HOME=/home/user/.rustup
export RUSTUP_TOOLCHAIN=1.99.1-x86_64-unknown-linux-gnu
export PATH=/home/user/.rustup/toolchains/1.99.1-x86_64-unknown-linux-gnu/bin:/home/user/.cargo/bin:$PATH
cd "$S"
"$SDKROOT/sdkfinal/sdk-tree/target/fast/cargo-horizon-mod" build --wasm

python3 "$SRC/tools/realign_std.py" "$S/target/horizon-mod/hud.hmod" "$OUT" \
  --std "$SDKROOT/sdkfinal/std/horizon-wasm-std-1.99.1.wasm"
cd "$SDKROOT/sdkfinal"
python3 tools/verify_mod.py "$OUT" --lock sdk-lock.json --std-dir std
mkdir -p "$ROOT/out/hud-v0.5.22"
cp "$OUT" "$ROOT/out/hud-v0.5.22/hud.hmod"
echo "ok: $OUT"
