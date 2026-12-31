#!/bin/bash
# Builds the Windows program on a Mac and packs it, like tools/package.ps1 does on Windows.
#
# Usage: tools/package-windows.sh
# Needs llvm-mingw in the PATH: unpack its "ucrt-macos-universal" file from
# https://github.com/mstorsjo/llvm-mingw/releases anywhere, and add its folder bin to the PATH.
# Writes out/Latent-VERSION-windows.zip. Takes some minutes.
set -euo pipefail
cd "$(dirname "$0")/.."

target=x86_64-pc-windows-gnullvm
linker=x86_64-w64-mingw32-clang
command -v "$linker" >/dev/null || { echo "llvm-mingw isn't in the PATH, see the top of this file" >&2; exit 1; }
runtime="$(dirname "$(command -v "$linker")")/../x86_64-w64-mingw32/share/mingw32/COPYING.MinGW-w64-runtime.txt"
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
rustup target add "$target"
export CARGO_TARGET_X86_64_PC_WINDOWS_GNULLVM_LINKER=$linker
# Messages about errors name source files. They shouldn't tell the name of the user who built this.
export RUSTFLAGS="-C target-feature=+crt-static --remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo --remap-path-prefix=$PWD=latent"
cargo build --profile dist --bin latent --target "$target"
program="target/$target/dist/latent.exe"

# Everything it loads has to be part of Windows 10, which has the C runtime "ucrt", too.
if llvm-readobj --coff-imports "$program" | grep -iE '^ *Name: (lib|vcruntime|msvcp)'; then
    echo "The program needs files that other computers don't have" >&2
    exit 1
fi
if strings - "$program" | grep -F "$HOME"; then
    echo "The program contains the path $HOME" >&2
    exit 1
fi
resources=$(llvm-readobj --coff-resources "$program" | tr -d '\0')
grep -q GROUP_ICON <<<"$resources" && grep -q VERSIONINFO <<<"$resources" ||
    { echo "The program has no icon or version" >&2; exit 1; }

name="Latent-$version-windows"
folder="out/$name"
rm -rf "$folder" "$folder.zip"
mkdir -p "$folder"
cp "$program" "$folder/"
windows_lines() { perl -pe 's/\r?\n/\r\n/'; }
windows_lines < LICENSE > "$folder/LICENSE"
windows_lines < CHANGELOG.md > "$folder/What's new.txt"
sed "s/VERSION/$version/g" data/tester-guide.txt | windows_lines > "$folder/Read me.txt"
python3 tools/third-party.py "$folder/THIRD-PARTY.txt" "$target"
{ printf '\n\nThe C runtime of mingw-w64, https://www.mingw-w64.org:\n\n'; cat "$runtime"; } |
    windows_lines >> "$folder/THIRD-PARTY.txt"
ditto -c -k --norsrc --keepParent "$folder" "$folder.zip"
ls -l "$folder.zip"
