#!/bin/bash
# Validate the packaged resources and start the installed app outside the checkout.
set -euo pipefail
dmg=${1:?expected a DMG}
arch=${2:-$(uname -m)}
work=$(mktemp -d)
work=$(cd "$work" && pwd -P)
mount="$work/disk"
attached=0
pid=
detach_image() {
  local attempt
  for attempt in 1 2 3; do
    if hdiutil detach "$mount" -quiet; then
      attached=0
      return 0
    fi
    sleep "$attempt"
  done
  echo "Could not detach the disk image at $mount" >&2
  return 1
}
cleanup() {
  if [[ -n $pid ]]; then
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
  fi
  # Never recurse into a mounted volume, even if a previous check failed.
  if (( attached )); then detach_image || return 1; fi
  cd /
  rm -rf "$work"
}
hdiutil verify "$dmg"
hdiutil attach "$dmg" -readonly -nobrowse -mountpoint "$mount"
attached=1
trap cleanup EXIT
# Test the same copy that a user would install. Starting the app on the
# mounted volume can leave it busy while WebKit helpers are exiting.
app="$work/Locus.app"
ditto "$mount/Locus.app" "$app"
detach_image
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
    echo "Locus ($arch) started and finished loading its WebView"
    exit 0
  fi
  sleep 1
done
tail -100 startup.log >&2
exit 1
