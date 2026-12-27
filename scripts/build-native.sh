#!/usr/bin/env bash
# Cross-compile the Rust JNI library for arm64-v8a and drop it into jniLibs.
#
# Requires: rustup with the aarch64-linux-android target, cargo-ndk, and an
# Android NDK (r26+ recommended). The NDK is located from ANDROID_NDK_HOME /
# ANDROID_NDK_ROOT / ANDROID_NDK, or the newest one installed under
# $ANDROID_HOME/ndk/.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

find_ndk() {
  local var path sdk candidate
  for var in ANDROID_NDK ANDROID_NDK_HOME ANDROID_NDK_ROOT ANDROID_NDK_PATH NDK_HOME; do
    eval "path=\${$var:-}"
    [ -n "$path" ] || continue
    # Some setups point the NDK var at the SDK root; drill into ndk/ if so.
    if [ -d "$path/ndk" ]; then
      candidate="$(ls -d "$path"/ndk/* 2>/dev/null | sort -V | tail -n 1 || true)"
      [ -n "$candidate" ] && path="$candidate"
    fi
    if [ -d "$path" ]; then
      echo "$path"
      return 0
    fi
  done
  for sdk in "${ANDROID_HOME:-}" "${ANDROID_SDK_ROOT:-}" "${ANDROID_SDK_HOME:-}" "$HOME/Android/Sdk" "/root/Android/Sdk"; do
    [ -n "$sdk" ] && [ -d "$sdk/ndk" ] || continue
    candidate="$(ls -d "$sdk"/ndk/* 2>/dev/null | sort -V | tail -n 1 || true)"
    if [ -n "$candidate" ] && [ -d "$candidate" ]; then
      echo "$candidate"
      return 0
    fi
  done
  return 1
}

NDK_PATH="$(find_ndk || true)"
if [ -z "${NDK_PATH:-}" ] || [ ! -d "$NDK_PATH" ]; then
  echo "ERROR: Android NDK not found. Install an NDK and set ANDROID_NDK_HOME (or ANDROID_NDK) to its directory." >&2
  exit 1
fi
export ANDROID_NDK="$NDK_PATH"
export ANDROID_NDK_HOME="$NDK_PATH"
export ANDROID_NDK_ROOT="$NDK_PATH"
echo "Using NDK: $NDK_PATH"

# libmpv and its ffmpeg dependencies live in jniLibs; cargo-ndk needs the
# directory so the linker can resolve symbols at build time (-L/-l come from
# .cargo/config.toml, and jni-bridge also links -lavcodec via #[link]).
JNI_LIBS="$ROOT/app/src/main/jniLibs/arm64-v8a"
if [ ! -f "$JNI_LIBS/libmpv.so" ] || [ ! -f "$JNI_LIBS/libavcodec.so" ]; then
  echo "ERROR: $JNI_LIBS/libmpv.so or libavcodec.so missing — run scripts/fetch-mpv.sh first" >&2
  exit 1
fi

# rustup's env file only exists for rustup-managed toolchains; GitHub runners
# (dtolnay/rust-toolchain) only add ~/.cargo/bin to PATH.
if [ -f "$HOME/.cargo/env" ]; then
  # shellcheck disable=SC1091
  source "$HOME/.cargo/env"
fi
export PATH="$HOME/.cargo/bin:$PATH"

if ! command -v cargo >/dev/null 2>&1; then
  echo "ERROR: cargo not found" >&2
  exit 1
fi
if ! command -v cargo-ndk >/dev/null 2>&1; then
  echo "ERROR: cargo-ndk not found (install with: cargo install cargo-ndk --locked)" >&2
  exit 1
fi

cargo ndk \
  --target aarch64-linux-android \
  --platform 24 \
  --output-dir "$JNI_LIBS" \
  build --release -p ramp-jni

echo
echo "Built:"
ls -la "$JNI_LIBS/libramp_jni.so"
