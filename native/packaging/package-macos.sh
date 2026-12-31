#!/bin/bash
# 在 macOS 上从本机产物或已预热的 Cargo 缓存构建，不调用下载脚本。
set -euo pipefail
die() { printf '打包失败：%s\n' "$*" >&2; exit 1; }
usage() {
    cat <<'END'
用法：bash native/packaging/package-macos.sh --arch arm64|x64 [--skip-build --bin-dir 目录] [--output-dir 目录] [--vendor-dir 目录] [--python 路径]
每次生成一个架构的应用、磁盘映像和清单；不会安装、发布或请求公证。
END
}
here="$(cd "$(dirname "$0")" && pwd -P)"
native="$(cd "$here/.." && pwd -P)"
root="$(cd "$native/.." && pwd -P)"
arch=''
bin=''
out=''
vendor=''
python=python3
skip=0
while [[ $# -gt 0 ]]; do
    case "$1" in
        --help|-h) usage; exit 0 ;;
        --skip-build) skip=1; shift ;;
        --arch|--bin-dir|--output-dir|--vendor-dir|--python)
            [[ $# -ge 2 && -n "$2" ]] || die "$1 缺少值。"
            case "$1" in
                --arch) arch="$2" ;;
                --bin-dir) bin="$2" ;;
                --output-dir) out="$2" ;;
                --vendor-dir) vendor="$2" ;;
                --python) python="$2" ;;
            esac
            shift 2 ;;
        *) die "未知选项：$1" ;;
    esac
done
case "$arch" in
    arm64) target=aarch64-apple-darwin; cpu=arm64 ;;
    x64) target=x86_64-apple-darwin; cpu=x86_64 ;;
    *) die '请用 --arch arm64 或 --arch x64 指定目标架构。' ;;
esac
[[ "$skip" -eq 1 || -z "$bin" ]] || die '指定 --bin-dir 时请同时使用 --skip-build。'
vendor="${vendor:-$root/vendor/ffmpeg/mac-$arch}"
for exe in ffmpeg ffprobe; do
    [[ -f "$vendor/$exe" && ! -L "$vendor/$exe" && -s "$vendor/$exe" ]] ||
        die "缺少本地 mac-$arch 媒体组件或该文件为链接：$vendor/$exe"
done
[[ "$(uname -s)" == Darwin ]] || die '制作、签署及校验 .app 和 .dmg 需要 macOS 构建机。'
for tool in "$python" codesign hdiutil sips iconutil plutil otool lipo; do
    command -v "$tool" >/dev/null || die "构建环境缺少 $tool。"
done
version="$("$python" -B "$here/artifacts.py" version)"
short_version="${version%%-*}"
[[ -s "$native/assets/icon.png" && ! -L "$native/assets/icon.png" ]] || die '缺少 native/assets/icon.png。'
target_root="${CARGO_TARGET_DIR:-$native/target}"
if [[ "$skip" -eq 0 ]]; then
    command -v cargo >/dev/null || die '构建机未安装 Cargo。'
    export MACOSX_DEPLOYMENT_TARGET="${MACOSX_DEPLOYMENT_TARGET:-11.0}"
    # 保留维护者的构建选项，仅重映射编译期源文件路径。
    if [[ -z "${CARGO_ENCODED_RUSTFLAGS:-}" && -n "${RUSTFLAGS:-}" ]]; then
        CARGO_ENCODED_RUSTFLAGS="${RUSTFLAGS// /$'\037'}"
    fi
    export CARGO_ENCODED_RUSTFLAGS="${CARGO_ENCODED_RUSTFLAGS:+${CARGO_ENCODED_RUSTFLAGS}$(printf '\037')}--remap-path-prefix=$HOME=home$(printf '\037')--remap-path-prefix=$root=workspace"
    # 同时映射登录加密依赖中由 Apple Clang 写入的 C 源码路径。
    registry="${CARGO_HOME:-$HOME/.cargo}"
    if [[ "$registry" != *[[:space:]]* ]]; then
        export AWS_LC_SYS_CFLAGS="${AWS_LC_SYS_CFLAGS:+$AWS_LC_SYS_CFLAGS }-fmacro-prefix-map=$registry=cargo"
    fi
    cargo build --manifest-path "$native/Cargo.toml" --release --locked --offline \
        --target "$target" --target-dir "$target_root" --bin phuket-switch --bin phuket-dl
fi
bin="${bin:-$target_root/$target/release}"
out="${out:-$root/.desktop/native/packages/mac-$arch/$version}"
check_program() {
    local file="$1" deps arch_ok
    [[ -s "$file" && -f "$file" && ! -L "$file" ]] || die "缺少程序或检测到链接：$file"
    lipo "$file" -verify_arch "$cpu" || die "程序不包含 $cpu 架构：$file"
    arch_ok="$(otool -arch "$cpu" -hv "$file")" || die "无法检查程序格式：$file"
    [[ "$arch_ok" == *EXECUTE* ]] || die "不是可执行的 Mach-O 程序：$file"
    deps="$(otool -arch "$cpu" -L "$file")" || die "无法检查动态库：$file"
    if ! printf '%s\n' "$deps" | awk '
        /^[[:space:]]+[^[:space:]]/ && $0 ~ /\(compatibility version/ {
            if ($1 !~ /^\/usr\/lib\// && $1 !~ /^\/System\/Library\//) {print $1 > "/dev/stderr"; bad=1}
        }
        END {exit bad ? 1 : 0}'; then
        die "程序依赖未随包提供的非系统动态库：$file"
    fi
}
check_program "$bin/phuket-switch"
check_program "$bin/phuket-dl"
check_program "$vendor/ffmpeg"
check_program "$vendor/ffprobe"
[[ ! -L "$out" ]] || die '输出目录不能是链接。'
mkdir -p "$out"
out="$(cd "$out" && pwd -P)"
dmg="Phuket.Switch.Native.$version-$arch.dmg"
for name in "$arch" "$dmg" native-latest.yml; do
    [[ ! -e "$out/$name" && ! -L "$out/$name" ]] || die "输出已存在，请选择新目录：$out/$name"
done
stage="$(mktemp -d "$out/.native-mac-XXXXXXXX")"
cleanup() {
    if [[ -n "$stage" && "$stage" == "$out"/.native-mac-???????? && ! -L "$stage" &&
          "$(dirname "$stage")" == "$out" ]]; then
        rm -rf -- "$stage"
    fi
}
trap cleanup EXIT
app="$stage/$arch/Phuket Switch Native.app"
contents="$app/Contents"
tools="$contents/Resources/bin"
mkdir -p "$contents/MacOS" "$tools"
install -m 755 "$bin/phuket-switch" "$contents/MacOS/phuket-switch"
install -m 755 "$bin/phuket-dl" "$tools/phuket-dl"
install -m 755 "$vendor/ffmpeg" "$tools/ffmpeg"
install -m 755 "$vendor/ffprobe" "$tools/ffprobe"

# 复用仓库的原生图标，生成不同像素密度的图标集。
icons="$stage/PhuketSwitch.iconset"
mkdir "$icons"
for size in 16 32 128 256 512; do
    sips -z "$size" "$size" "$native/assets/icon.png" --out "$icons/icon_${size}x${size}.png" >/dev/null
    double=$((size*2))
    sips -z "$double" "$double" "$native/assets/icon.png" --out "$icons/icon_${size}x${size}@2x.png" >/dev/null
done
iconutil -c icns "$icons" -o "$contents/Resources/PhuketSwitch.icns"
[[ -s "$contents/Resources/PhuketSwitch.icns" ]] || die '无法生成应用图标。'
cat > "$contents/Info.plist" <<END
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleDevelopmentRegion</key><string>zh_CN</string>
<key>CFBundleName</key><string>Phuket Switch Native</string>
<key>CFBundleDisplayName</key><string>Phuket Switch Native</string>
<key>CFBundleExecutable</key><string>phuket-switch</string>
<key>CFBundleIdentifier</key><string>com.phuketcore.switch.native</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleInfoDictionaryVersion</key><string>6.0</string>
<key>CFBundleIconFile</key><string>PhuketSwitch.icns</string>
<key>CFBundleShortVersionString</key><string>$short_version</string>
<key>CFBundleVersion</key><string>$short_version</string>
<key>PhuketNativeVersion</key><string>$version</string>
<key>LSMinimumSystemVersion</key><string>11.0</string>
<key>NSHighResolutionCapable</key><true/>
</dict></plist>
END
plutil -lint "$contents/Info.plist"
# 只签当前副本。先签辅助程序，再签主程序和整个应用；不读取开发者证书或调用公证服务。
for exe in "$tools/phuket-dl" "$tools/ffmpeg" "$tools/ffprobe" "$contents/MacOS/phuket-switch"; do
    codesign --force --sign - --timestamp=none "$exe"
    codesign --verify --strict "$exe"
done
codesign --force --sign - --timestamp=none "$app"
codesign --verify --deep --strict --verbose=2 "$app"

# 只将应用和标准 Applications 拖放入口放进映像，不包含临时图标目录。
ln -s /Applications "$stage/$arch/Applications"
hdiutil create -quiet -fs HFS+ -format UDZO -volname "Phuket Switch Native" \
    -srcfolder "$stage/$arch" "$stage/$dmg"
unlink "$stage/$arch/Applications"
codesign --force --sign - --timestamp=none "$stage/$dmg"
codesign --verify --verbose=2 "$stage/$dmg"
hdiutil verify "$stage/$dmg"
"$python" -B "$here/artifacts.py" finish --platform "mac-$arch" --directory "$stage" --output "$out"
