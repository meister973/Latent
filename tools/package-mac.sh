#!/bin/bash
# Builds Latent.app for Macs with Apple's and with Intel's processors, and packs it to give away.
#
# Usage: tools/package-mac.sh   (on a Mac with Xcode's command line tools)
# Writes out/Latent-VERSION-mac.zip. Takes some minutes.
set -euo pipefail
cd "$(dirname "$0")/.."

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
export MACOSX_DEPLOYMENT_TARGET=11.0
# Messages about errors name source files. They shouldn't tell the name of the user who built this.
export RUSTFLAGS="--remap-path-prefix=${CARGO_HOME:-$HOME/.cargo}=cargo --remap-path-prefix=$PWD=latent"
targets=(aarch64-apple-darwin x86_64-apple-darwin)
rustup target add "${targets[@]}"
cargo build --profile dist --bin latent "${targets[@]/#/--target=}"

name="Latent-$version-mac"
folder="out/$name"
app="$folder/Latent.app"
rm -rf "$folder" "$folder.zip"
mkdir -p "$app/Contents/MacOS" "$app/Contents/Resources"
lipo -create target/{aarch64,x86_64}-apple-darwin/dist/latent -output "$app/Contents/MacOS/latent"
cp data/icon.icns "$app/Contents/Resources/"
sed "s/VERSION/$version/g" data/Info.plist > "$app/Contents/Info.plist"
plutil -lint "$app/Contents/Info.plist"
if strings - "$app/Contents/MacOS/latent" | grep -F "$HOME"; then
    echo "The program contains the path $HOME" >&2
    exit 1
fi
# Everything it loads has to be part of macOS.
if otool -L "$app/Contents/MacOS/latent" | grep '^\s' | grep -v '^\s*/\(System\|usr/lib\)/'; then
    echo "The program needs libraries that other Macs don't have" >&2
    exit 1
fi

cp LICENSE "$folder/"
cp CHANGELOG.md "$folder/What's new.txt"
sed "s/VERSION/$version/g" data/tester-guide-mac.txt > "$folder/Read me.txt"
python3 tools/third-party.py "$folder/THIRD-PARTY.txt" aarch64-apple-darwin
# Without a paid Apple account this only says that nothing was changed since, but Macs with Apple's
# processors don't start anything without it.
codesign --force --sign - --identifier app.latent.Latent "$app"
codesign --verify --strict --verbose=2 "$app"
ditto -c -k --norsrc --keepParent "$folder" "$folder.zip"
ls -l "$folder.zip"
