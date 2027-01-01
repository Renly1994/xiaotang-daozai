#!/bin/bash
# 岛仔 macOS 打包：生成 .app 与 .dmg。
# 用法：scripts/package-macos.sh [输出目录]
set -euo pipefail

project_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$project_root"

version="$(sed -n 's/^version = "\([^"]*\)".*/\1/p' Cargo.toml | head -1)"
output_dir="${1:-$project_root/dist}"
app_name="岛仔"
bundle_id="com.renly.daozai"
staging="$project_root/target/macos-package"

if [[ -z "$version" ]]; then
    echo "无法从 Cargo.toml 读出版本号" >&2
    exit 1
fi

echo "==> 构建 release 版本 $version"
export PATH="$HOME/.cargo/bin:$PATH"
arch="$(uname -m)"
if [[ "$arch" != "arm64" ]]; then
    echo "请在 Apple 芯片 Mac 上构建通用（universal）安装包" >&2
    exit 1
fi
# 发布包的 panic 位置和依赖源码路径不应包含开发者主目录。
export RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=/build"
# 两个架构用同一个最低系统版本，与 Info.plist 的 LSMinimumSystemVersion 保持一致。
export MACOSX_DEPLOYMENT_TARGET=11.0
# 通用包同时带 arm64 与 x86_64，Intel Mac 与 Apple 芯片用同一个 DMG。
targets=(aarch64-apple-darwin x86_64-apple-darwin)
for target in "${targets[@]}"; do
    rustup target list --installed | grep -qx "$target" || rustup target add "$target"
    cargo build --locked --release --bin daozai --target "$target"
done

slices=()
for target in "${targets[@]}"; do
    slice="$project_root/target/$target/release/daozai"
    if [[ ! -x "$slice" ]]; then
        echo "找不到可执行文件：$slice" >&2
        exit 1
    fi
    slices+=("$slice")
done

echo "==> 组装 .app"
rm -rf "$staging"
app="$staging/$app_name.app"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
/usr/bin/lipo -create "${slices[@]}" -output "$app/Contents/MacOS/daozai"
chmod +x "$app/Contents/MacOS/daozai"
/usr/bin/lipo -info "$app/Contents/MacOS/daozai"
cp LICENSE THIRD_PARTY_NOTICES.txt "$app/Contents/Resources/"

# 图标：把 PNG 转成各尺寸的 iconset，再合成 .icns。
iconset="$staging/daozai.iconset"
rm -rf "$iconset"
mkdir -p "$iconset"
for size in 16 32 128 256 512; do
    sips -z $size $size assets/daozai-logo.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z $double $double assets/daozai-logo.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$iconset" -o "$app/Contents/Resources/daozai.icns"

# 默认仅访问 GitHub HTTPS。只有打包者显式设置 http:// 的 DAOZAI_UPDATE_MIRROR 时，
# 才为该镜像域名生成最小范围的 ATS 例外。
ats_block=""
if [[ "${DAOZAI_UPDATE_MIRROR:-}" == http://* ]]; then
    mirror_host="${DAOZAI_UPDATE_MIRROR#http://}"
    mirror_host="${mirror_host%%/*}"
    mirror_host="${mirror_host%%:*}"
    if [[ "$mirror_host" =~ ^[A-Za-z0-9.-]+$ ]]; then
        ats_block="    <key>NSAppTransportSecurity</key>
    <dict>
        <key>NSExceptionDomains</key>
        <dict>
            <key>$mirror_host</key>
            <dict>
                <key>NSExceptionAllowsInsecureHTTPLoads</key>
                <true/>
            </dict>
        </dict>
    </dict>"
    fi
fi

cat > "$app/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>CFBundleName</key>
    <string>$app_name</string>
    <key>CFBundleDisplayName</key>
    <string>$app_name</string>
    <key>CFBundleExecutable</key>
    <string>daozai</string>
    <key>CFBundleIdentifier</key>
    <string>$bundle_id</string>
    <key>CFBundleIconFile</key>
    <string>daozai</string>
    <key>CFBundlePackageType</key>
    <string>APPL</string>
    <key>CFBundleShortVersionString</key>
    <string>$version</string>
    <key>CFBundleVersion</key>
    <string>$version</string>
    <key>LSMinimumSystemVersion</key>
    <string>11.0</string>
    <!-- 附件形态：不在 Dock 显示图标，只在菜单栏留一个入口。 -->
    <key>LSUIElement</key>
    <true/>
    <key>NSHighResolutionCapable</key>
    <true/>
    <key>NSSupportsAutomaticGraphicsSwitching</key>
    <true/>
    <!-- 读取 Music / Spotify 的播放信息需要自动化权限。 -->
    <key>NSBluetoothAlwaysUsageDescription</key>
    <string>岛仔需要读取已连接的蓝牙设备，以显示设备名称和电量。</string>
    <key>NSAppleEventsUsageDescription</key>
    <string>岛仔需要读取播放信息，才能在岛上显示歌曲、歌词和播放控制。</string>
    <!-- 访问桌面文件以生成缩略图。 -->
    <key>NSDesktopFolderUsageDescription</key>
    <string>岛仔需要访问桌面文件，才能显示文件置物架的缩略图。</string>
    <key>NSDocumentsFolderUsageDescription</key>
    <string>岛仔需要访问文稿文件夹，才能显示文件置物架的缩略图。</string>
    <key>NSDownloadsFolderUsageDescription</key>
    <string>岛仔需要访问下载文件夹，才能显示文件置物架的缩略图。</string>
$ats_block
</dict>
</plist>
PLIST

bash scripts/build-media.sh "$app/Contents"
# 发布包复用专用身份，开发者本机构建默认使用临时签名。
bash scripts/sign-macos.sh "$app"
codesign --verify --deep --strict "$app"

echo "==> 生成 .dmg"
mkdir -p "$output_dir"
dmg="$output_dir/Daozai-$version-macos-universal.dmg"
rm -f "$dmg"
# 临时读写镜像，拷入 .app 和「应用程序」快捷方式后转为只读。

hdiutil create -size 200m -volname "$app_name" -fs HFS+ -type SPARSE "$staging/temp" >/dev/null
hdiutil attach "$staging/temp.sparseimage" -nobrowse -mountpoint "$staging/mount" >/dev/null
cp -R "$app" "$staging/mount/"
ln -s /Applications "$staging/mount/应用程序"
hdiutil detach "$staging/mount" >/dev/null
hdiutil convert "$staging/temp.sparseimage" -format UDZO -o "$dmg" >/dev/null
rm -f "$staging/temp.sparseimage"

# 删掉中间产物：它和已安装的 .app 是同一份，留着会让访达和启动台显示两个图标。
rm -rf "$staging"

echo "==> 完成"
echo "镜像：$dmg"
echo "安装：把镜像里的「岛仔」拖进「应用程序」即可"
