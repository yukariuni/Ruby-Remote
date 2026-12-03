#!/bin/sh
# Linux AppImage. Needs appimagetool in PATH and a finished "cargo build --release".
set -eu
cd "$(dirname "$0")/.."
dir=target/AppDir
rm -rf "$dir"
install -D target/release/ruby-remote "$dir/usr/bin/ruby-remote"
install -m 644 assets/ruby-remote.desktop assets/icon.svg "$dir/"
mv "$dir/icon.svg" "$dir/ruby-remote.svg"
ln -s usr/bin/ruby-remote "$dir/AppRun"
mkdir -p dist
ARCH=x86_64 appimagetool "$dir" dist/RubyRemote-x86_64.AppImage
