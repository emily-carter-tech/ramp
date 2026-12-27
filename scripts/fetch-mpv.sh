#!/usr/bin/env bash
# Fetch a prebuilt libmpv + ffmpeg for arm64-v8a from the mpv-android release
# APK and unpack the native libraries into jniLibs.
#
# We only ship arm64-v8a to keep the APK small; add more ABIs by repeating
# the unzip step with the matching APK.
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
TMP="$ROOT/tmp"
ABI="arm64-v8a"
TAG="${MPV_ANDROID_TAG:-2026-09-17}"
APK="app-default-arm64-v8a-release.apk"
URL="https://github.com/mpv-android/mpv-android/releases/download/$TAG/$APK"
DEST="$ROOT/app/src/main/jniLibs/$ABI"

mkdir -p "$TMP" "$DEST"

have_all=1
for lib in libmpv.so libavcodec.so libavformat.so libavutil.so libavfilter.so libswresample.so libswscale.so; do
  if [ ! -f "$DEST/$lib" ]; then
    have_all=0
    break
  fi
done
if [ "$have_all" = 1 ]; then
  echo "libmpv + ffmpeg already present in $DEST, skipping download"
  exit 0
fi

echo "Downloading $URL"
curl -fL --retry 3 --retry-delay 2 -o "$TMP/mpv-android.apk" "$URL"
rm -rf "$TMP/extracted"
unzip -o -q "$TMP/mpv-android.apk" "lib/$ABI/*" -d "$TMP/extracted"
cp "$TMP/extracted/lib/$ABI/"*.so "$DEST/"
rm -f "$DEST/libplayer.so"

for lib in libmpv.so libavcodec.so libavformat.so libavutil.so; do
  if [ ! -f "$DEST/$lib" ]; then
    echo "ERROR: $lib missing after extraction" >&2
    exit 1
  fi
done

echo "Installed into $DEST:"
ls -la "$DEST"
