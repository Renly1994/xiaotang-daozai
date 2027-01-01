#!/bin/bash
# 仅在打包机从仓库固定版本构建，运行时无需下载或安装其他工具。
# 默认合成 arm64 与 x86_64 双架构，Intel Mac 与 Apple 芯片共用同一个框架。
set -euo pipefail
root="$(cd "$(dirname "$0")/.." && pwd)"
contents="$(cd "$1" && pwd)"
arches="${DAOZAI_MEDIA_ARCHES:-arm64 x86_64}"
cd "$root/vendor/mediaremote-adapter"
fw="$contents/Frameworks/MediaRemoteAdapter.framework"
ver="$fw/Versions/A"
mkdir -p "$ver/Resources" "$contents/Resources"
slices=()
for arch in $arches; do
    slice="$ver/MediaRemoteAdapter.$arch"
    /usr/bin/clang -arch "$arch" -mmacosx-version-min=11.0 -fobjc-arc -fvisibility=default -dynamiclib -O2 \
        -install_name '@rpath/MediaRemoteAdapter.framework/Versions/A/MediaRemoteAdapter' \
        -Iinclude -Isrc src/adapter/*.m src/private/*.m src/utility/*.m \
        -framework Foundation -framework AppKit -framework UniformTypeIdentifiers \
        -o "$slice"
    slices+=("$slice")
done
if [[ ${#slices[@]} -eq 1 ]]; then
    mv "${slices[0]}" "$ver/MediaRemoteAdapter"
else
    /usr/bin/lipo -create "${slices[@]}" -output "$ver/MediaRemoteAdapter"
    rm -f "${slices[@]}"
fi
/usr/bin/lipo -info "$ver/MediaRemoteAdapter"
cat >"$ver/Resources/Info.plist" <<'PLIST'
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>com.vandenbe.MediaRemoteAdapter</string>
<key>CFBundleName</key><string>MediaRemoteAdapter</string>
<key>CFBundleExecutable</key><string>MediaRemoteAdapter</string>
<key>CFBundleVersion</key><string>0.1.0</string>
<key>CFBundlePackageType</key><string>FMWK</string>
</dict></plist>
PLIST
ln -sfn A "$fw/Versions/Current"
ln -sfn Versions/Current/MediaRemoteAdapter "$fw/MediaRemoteAdapter"
ln -sfn Versions/Current/Resources "$fw/Resources"
/usr/bin/codesign --force --sign - "$fw"
/usr/bin/codesign --verify --strict "$fw"
/usr/bin/install -m 644 bin/mediaremote-adapter.pl "$contents/Resources/mediaremote-adapter.pl"
