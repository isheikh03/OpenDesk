#!/bin/bash
# Cross-compiles the Windows app on Linux: dist/windows/OpenDesk-<version>-x86_64.exe
#
# One-time setup:
#   sudo apt install mingw-w64 nasm
#   rustup target add x86_64-pc-windows-gnu
set -euo pipefail
cd "$(dirname "$0")/.."

for tool in nasm x86_64-w64-mingw32-gcc x86_64-w64-mingw32-g++ x86_64-w64-mingw32-strip; do
    if ! command -v "$tool" >/dev/null; then
        echo "$tool is required. See the top of this script for the setup." >&2
        exit 1
    fi
done

target=x86_64-pc-windows-gnu
# Static, so the program needs no MinGW DLLs next to it. OpenH264's build asks for the C++
# runtime in a way that picks the DLL's import library if one is found, so a folder
# searched first offers the static library under that name.
# The folder's path is fixed because it's part of the build flags, and changing those
# recompiles everything.
metadata=$(cargo metadata --format-version 1 --no-deps)
target_dir=$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["target_directory"])' "$metadata")
version=$(python3 -c 'import json,sys; print(next(p["version"] for p in json.loads(sys.argv[1])["packages"] if p["name"]=="opendesk"))' "$metadata")
static_cpp="$target_dir/windows-static-cpp"
mkdir -p "$static_cpp"
ln -sf "$(x86_64-w64-mingw32-g++ -print-file-name=libstdc++.a)" "$static_cpp/libstdc++.dll.a"
export RUSTFLAGS="-C target-feature=+crt-static -C link-arg=-static -L native=$static_cpp"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_LINKER=x86_64-w64-mingw32-gcc
export CC_x86_64_pc_windows_gnu=x86_64-w64-mingw32-gcc
export CXX_x86_64_pc_windows_gnu=x86_64-w64-mingw32-g++
export AR_x86_64_pc_windows_gnu=x86_64-w64-mingw32-ar
cargo build --profile dist -p opendesk --target "$target"

mkdir -p dist/windows
out="dist/windows/OpenDesk-${version}-x86_64.exe"
cp "$target_dir/$target/dist/opendesk.exe" "$out"
x86_64-w64-mingw32-strip "$out"

# Anything here must come with Windows itself, or the program won't start.
if x86_64-w64-mingw32-objdump -p "$out" | grep -iE 'DLL Name: (libstdc|libgcc|libwinpthread)'; then
    echo "The program still needs a MinGW DLL, listed above." >&2
    exit 1
fi
echo "Built $out"
