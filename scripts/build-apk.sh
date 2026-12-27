#!/usr/bin/env bash
# Full build: Rust JNI library, then the debug APK.
# Requires: JDK 17, Android SDK (platform 34, build-tools 34), NDK r26+, Rust +
# cargo-ndk (see README.md).
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$ROOT"

chmod +x gradlew scripts/*.sh 2>/dev/null || true

bash scripts/fetch-mpv.sh
bash scripts/build-native.sh

export ANDROID_HOME="${ANDROID_HOME:-${ANDROID_SDK_ROOT:-/root/Android/Sdk}}"
export ANDROID_SDK_ROOT="$ANDROID_HOME"
echo "Using Android SDK: $ANDROID_HOME"

# Debug signing key: generate a throwaway one when none exists.
KEYSTORE="${RAMP_KEYSTORE:-$ROOT/debug.keystore}"
if [ ! -f "$KEYSTORE" ]; then
  echo "Generating debug keystore: $KEYSTORE"
  keytool -genkeypair -v \
    -keystore "$KEYSTORE" \
    -storepass android \
    -alias androiddebugkey \
    -keypass android \
    -keyalg RSA -keysize 2048 -validity 10000 \
    -dname "CN=Android Debug,O=Android,C=US"
fi
export RAMP_KEYSTORE="$KEYSTORE"

bash ./gradlew --no-daemon assembleDebug

echo
echo "APK:"
ls -la app/build/outputs/apk/debug/*.apk
