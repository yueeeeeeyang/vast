#!/bin/sh
# 在 macOS 上从同一份工作区源码生成两个平台的安装包。
set -eu

if [ "$#" -eq 1 ]; then
    case "$1" in
        -h|--help) echo '用法：./package.sh（在 macOS 上构建通用 Vast.pkg 和 Windows x64 安装器）'; exit 0 ;;
    esac
fi
if [ "$#" -ne 0 ] || [ "$(uname -s)" != Darwin ]; then
    echo '请在 macOS 上执行 ./package.sh，无需参数。' >&2
    exit 1
fi

# 避免系统工具和 Python 用不同编码写入同一份含中文路径的构建日志。
if [ "$(locale charmap)" != UTF-8 ]; then
    export LC_ALL=en_US.UTF-8
fi
export PYTHONIOENCODING=utf-8

cd -P "$(dirname "$0")"
for tool in rustup cargo xcrun python3; do
    if ! command -v "$tool" >/dev/null 2>&1; then
        echo "缺少 $tool，请安装 Rust 工具链和 Xcode 命令行工具后再运行。" >&2
        exit 1
    fi
done
xcrun --find clang >/dev/null

# 只补齐缺少的工具和编译目标，已有缓存可用于后续增量打包。
ensure_formula() {
    if ! command -v brew >/dev/null 2>&1; then
        echo "缺少 $1，请先安装 Homebrew 或自行安装该构建工具。" >&2
        exit 1
    fi
    brew install "$1"
}
if ! command -v makensis >/dev/null 2>&1; then
    ensure_formula makensis
fi
if ! command -v 7zz >/dev/null 2>&1; then
    ensure_formula sevenzip
fi
if ! command -v clang-cl >/dev/null 2>&1; then
    if ! command -v brew >/dev/null 2>&1 || [ ! -x "$(brew --prefix llvm)/bin/clang-cl" ]; then
        ensure_formula llvm
    fi
    windows_llvm_bin=$(brew --prefix llvm)/bin
else
    windows_llvm_bin=$(dirname "$(command -v clang-cl)")
fi
if ! command -v cargo-xwin >/dev/null 2>&1; then
    cargo install --locked --version 0.23.0 cargo-xwin
fi
installed_targets=$(rustup target list --installed)
for target in aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-msvc; do
    if ! printf '%s\n' "$installed_targets" | grep -Fqx "$target"; then
        rustup target add "$target"
    fi
done

output_dir="$PWD/target/installer"
mkdir -p "$output_dir"
staging=$(mktemp -d "$output_dir/.build.XXXXXXXX")
trap 'rm -rf "$staging"' EXIT
trap 'exit 1' HUP INT TERM

# 避免两个打包进程交叉更新同一组安装包；shlock 会回收已退出进程留下的锁。
build_lock="$PWD/target/.vast-package.lock"
if ! /usr/bin/shlock -p "$$" -f "$build_lock"; then
    echo "无法取得打包锁，请确认没有其他打包任务并检查 $build_lock 的权限。" >&2
    exit 1
fi
trap 'rm -f "$build_lock"; rm -rf "$staging"' EXIT

echo '正在构建 macOS 通用安装包（Apple Silicon 和 Intel）…'
python3 -B macos/package.py --output-dir "$staging"
python3 -B macos/test_finder_action.py --package "$staging/Vast.pkg"

echo '正在构建 Windows x64 安装包…'
# 发布包静态链接运行库；仅在最终链接关闭 PDB 生成，避免寻找微软未随运行库分发的调试符号。
PATH="$windows_llvm_bin:$PATH" cargo xwin rustc --release --locked --bin vast \
    --target x86_64-pc-windows-msvc --target-dir "$PWD/target" \
    --config 'target.x86_64-pc-windows-msvc.rustflags=["-C","target-feature=+crt-static"]' \
    -- -C link-arg=/DEBUG:NONE
python3 -B windows/build_installer.py --output-dir "$staging"
python3 -B windows/verify_installer.py --package "$staging/Vast-Setup-x64.exe"

# 两个构建都成功才更新发布目录，以免一份新包与上次留下的另一份包被一起分发。
for name in Vast.pkg Vast-Setup-x64.exe; do
    if [ ! -s "$staging/$name" ] || [ -d "$output_dir/$name" ]; then
        echo "无法发布 $name，请检查构建产物和输出路径。" >&2
        exit 1
    fi
done
for name in Vast.pkg Vast-Setup-x64.exe; do
    mv -f "$staging/$name" "$output_dir/$name"
done
printf '打包完成：\n  %s\n  %s\n' "$output_dir/Vast.pkg" "$output_dir/Vast-Setup-x64.exe"
