#!/bin/bash
# Validate the packaged resources and start the installed app outside the checkout.
set -euo pipefail
dmg=${1:?expected a DMG}
arch=${2:-$(uname -m)}
work=$(mktemp -d)
mount="$work/disk"
pid=
cleanup() {
  if [[ -n $pid ]]; then
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  fi
  hdiutil detach "$mount" -quiet || true
  rm -rf "$work"
}
hdiutil verify "$dmg"
hdiutil attach "$dmg" -readonly -nobrowse -mountpoint "$mount"
trap cleanup EXIT
app="$mount/Locus.app"
resources="$app/Contents/Resources"
exe=$(/usr/libexec/PlistBuddy -c 'Print :CFBundleExecutable' "$app/Contents/Info.plist")
codesign --verify --deep --strict --verbose "$app"
lipo "$app/Contents/MacOS/$exe" -verify_arch "$arch"
lipo "$resources/ort-runtime/macos/libonnxruntime.dylib" -verify_arch "$arch"
lipo "$resources/locus_unity/Editor/Native/liblocus_unity_native.dylib" -verify_arch arm64 x86_64
lipo "$resources"/locus_blender/locus_host/bin/*.dylib -verify_arch arm64 x86_64
"$resources"/gh-runtime/macos-*/bin/gh --version
for file in compile-server/LocusCompileServer.dll licenses/third_party/bundle-manifest.json \
    locus_unity/Editor/{Json/Locus.Json,Roslyn/Locus.Roslyn,Detour/Locus.Detour,HotReload/Locus.HotReload.Runtime}.dll; do
  test -s "$resources/$file"
done
for dir in agent knowledge skills locus-python-sdk/locus; do
  test -d "$resources/$dir"
done

cd "$work"
LOCUS_DEBUG=1 "$app/Contents/MacOS/$exe" --locus-runtime-root "$work/runtime" >startup.log 2>&1 &
pid=$!
for _ in {1..60}; do
  if ! kill -0 "$pid" 2>/dev/null; then break; fi
  if grep -q 'phase=setup_done' startup.log && grep -q 'phase=webview_page_load .*event=finished' startup.log; then
    exit 0
  fi
  sleep 1
done
tail -100 startup.log >&2
exit 1
