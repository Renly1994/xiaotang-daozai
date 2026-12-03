#!/usr/bin/env bash
# 打 Deepin / UOS / Debian 系可用的安装包。
#
#   ./scripts/package-linux.sh              构建 release 再打包
#   ./scripts/package-linux.sh --skip-build 直接用已有的 target/release/daozai
#
# 产物在 dist/：
#   daozai_<version>_amd64.deb   系统安装包（图标、菜单项、依赖声明齐全）
#   daozai-<version>-linux-x86_64.tar.gz  免安装便携包（解压即用）
#
# 只依赖 dpkg-deb 与 ImageMagick 的 convert，两者在 deepin 上默认都有。
set -euo pipefail

root=$(cd "$(dirname "$0")/.." && pwd)
cd "$root"

skip_build=0
for arg in "$@"; do
    case "$arg" in
        --skip-build) skip_build=1 ;;
        -h|--help) sed -n '2,12p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "未知参数：$arg" >&2; exit 2 ;;
    esac
done

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
[ -n "$version" ] || { echo "读不到 Cargo.toml 里的版本号" >&2; exit 1; }

if [ "$skip_build" -eq 0 ]; then
    echo "==> 构建 release"
    CARGO_HOME=${CARGO_HOME:-$HOME/.cargo-vendor} PATH=${PATH:-/usr/local/bin:/usr/bin:/bin} \
        cargo build --offline --release --bin daozai
fi
[ -x target/release/daozai ] || { echo "缺少 target/release/daozai，请先构建" >&2; exit 1; }

if command -v strip >/dev/null 2>&1; then
    strip --strip-unneeded target/release/daozai || true
fi
size_human=$(du -h target/release/daozai | cut -f1)
echo "==> 可执行文件 $size_human"

stage=dist/daozai_${version}_amd64
rm -rf "$stage"
install -d "$stage/DEBIAN" \
    "$stage/usr/bin" \
    "$stage/usr/share/applications" \
    "$stage/usr/share/doc/daozai"
install -m 0755 target/release/daozai "$stage/usr/bin/daozai"

echo "==> 生成图标"
for size in 16 24 32 48 64 128 256 512; do
    dir="$stage/usr/share/icons/hicolor/${size}x${size}/apps"
    install -d "$dir"
    convert -background none assets/daozai-logo.png -resize "${size}x${size}" \
        "PNG32:$dir/daozai.png"
    chmod 0644 "$dir/daozai.png"
done

echo "==> 写入菜单项"
cat > "$stage/usr/share/applications/daozai.desktop" <<'DESKTOP'
[Desktop Entry]
Type=Application
Name=岛仔
Name[en_US]=Daozai
GenericName=桌面伙伴
GenericName[en_US]=Desktop Companion
Comment=顶部的桌面伙伴与信息岛
Comment[en_US]=A desktop companion and information island
Exec=daozai
Icon=daozai
Terminal=false
Categories=Utility;
Keywords=island;desktop;widget;资讯岛;岛仔;
StartupWMClass=daozai
X-DDE-Session-Restart=true
DESKTOP
chmod 0644 "$stage/usr/share/applications/daozai.desktop"
desktop-file-validate "$stage/usr/share/applications/daozai.desktop" || true

cat > "$stage/usr/share/doc/daozai/copyright" <<'COPYRIGHT'
Format: https://www.debian.org/doc/packaging-manuals/copyright-format/1.0/
Upstream-Name: daozai

Files: *
Copyright: 岛仔作者
License: MIT
 本程序以 MIT 许可证发布，全文见 https://opensource.org/licenses/MIT 。
COPYRIGHT
gzip -9n -c CHANGELOG.md > "$stage/usr/share/doc/daozai/changelog.gz"
chmod 0644 "$stage/usr/share/doc/daozai/copyright" "$stage/usr/share/doc/daozai/changelog.gz"

installed_kb=$(du -sk --exclude=DEBIAN "$stage" | cut -f1)
echo "==> 写入 DEBIAN/control（安装后占用 ${installed_kb} KB）"
cat > "$stage/DEBIAN/control" <<CONTROL
Package: daozai
Version: ${version}
Section: utils
Priority: optional
Architecture: amd64
Installed-Size: ${installed_kb}
Maintainer: Daozai <daozai@local>
Depends: libc6 (>= 2.35), libgcc-s1, libx11-6, libxcb1, libxcursor1, libxi6, libxrender1, libxkbcommon0, libxkbcommon-x11-0, libgl1, libegl1, libfontconfig1, libfreetype6
Recommends: fonts-noto-cjk | fonts-wqy-microhei, pulseaudio-utils | wireplumber, libnotify-bin, iw
Description: 岛仔 —— 顶部的桌面伙伴与信息岛
 常驻屏幕顶部的一条信息岛：时间、天气、电量、性能、媒体、蓝牙、剪贴板历史、
 待办与提醒都在里面，鼠标移上去展开，移开自动收起。
 .
 岛外区域点击穿透，不影响桌面与其它窗口的操作。
CONTROL

cat > "$stage/DEBIAN/postinst" <<'POSTINST'
#!/bin/sh
set -e
if [ "$1" = configure ]; then
    update-desktop-database -q /usr/share/applications 2>/dev/null || true
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor 2>/dev/null || true
fi
exit 0
POSTINST
cat > "$stage/DEBIAN/postrm" <<'POSTRM'
#!/bin/sh
set -e
if [ "$1" = remove ] || [ "$1" = purge ]; then
    update-desktop-database -q /usr/share/applications 2>/dev/null || true
    gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor 2>/dev/null || true
fi
exit 0
POSTRM
chmod 0755 "$stage/DEBIAN/postinst" "$stage/DEBIAN/postrm"

mkdir -p dist
deb="dist/daozai_${version}_amd64.deb"
dpkg-deb --build --root-owner-group "$stage" "$deb" >/dev/null
echo "==> $deb ($(du -h "$deb" | cut -f1))"

portable="dist/daozai-${version}-linux-x86_64.tar.gz"
tar -C "$stage" -czf "$portable" usr
echo "==> $portable ($(du -h "$portable" | cut -f1))"

echo
echo "安装：sudo dpkg -i $deb"
echo "或免安装：tar xzf $portable -C /tmp/daozai && /tmp/daozai/usr/bin/daozai"
