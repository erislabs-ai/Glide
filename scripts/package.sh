#!/usr/bin/env bash
# Cross-build both Windows targets from Linux and produce the installer and
# portable zips in dist/. Requires: rustup targets x86_64-pc-windows-gnu and
# i686-pc-windows-gnu, mingw-w64, nsis, zip.
set -euo pipefail
cd "$(dirname "$0")/.."
VERSION=$(grep -m1 '^version' Cargo.toml | cut -d'"' -f2)
cargo build --release --target x86_64-pc-windows-gnu -p glide-app
cargo build --release --target i686-pc-windows-gnu -p glide-app
rm -rf dist && mkdir -p dist/x64 dist/x86
cp target/x86_64-pc-windows-gnu/release/glide.exe dist/x64/
cp target/i686-pc-windows-gnu/release/glide.exe dist/x86/
# Licenses and notices that go with every download.
LICENSES=(LICENSE NOTICE LICENSE-SPEECH.txt LICENSE-FONTS.txt THIRD-PARTY-NOTICES.txt)
# The on-device speech model, next to glide.exe in speech/.
mkdir -p dist/speech
for f in speech-en.tzf silero_vad.onnx; do gzip -dc "assets/speech/$f.gz" > "dist/speech/$f"; done
for a in x64 x86; do cp -r dist/speech "${LICENSES[@]}" "dist/$a/"; done
makensis -V2 -DVERSION="$VERSION" installer/glide.nsi
(cd dist/x64 && zip -q -9 "../Glide-$VERSION-portable-x64.zip" -r glide.exe speech "${LICENSES[@]}")
(cd dist/x86 && zip -q -9 "../Glide-$VERSION-portable-x86.zip" -r glide.exe speech "${LICENSES[@]}")
cp installer/HOW-TO.txt dist/
(cd dist && zip -q -9 "Glide-$VERSION-installer.zip" "GlideSetup-$VERSION.exe" HOW-TO.txt)
# Benchmarks you run with your own keys (read from environment variables).
cargo build --release --target x86_64-pc-windows-gnu -p glide-net --example cache_bench --example stt_bench
mkdir -p dist/bench
cargo build --release --target x86_64-pc-windows-gnu -p glide-app --example model_compare
cp target/x86_64-pc-windows-gnu/release/examples/cache_bench.exe target/x86_64-pc-windows-gnu/release/examples/stt_bench.exe target/x86_64-pc-windows-gnu/release/examples/model_compare.exe dist/bench/
cp installer/BENCH-HOW-TO.txt dist/bench/
(cd dist/bench && zip -q -9 "../Glide-$VERSION-benchmarks-x64.zip" cache_bench.exe stt_bench.exe model_compare.exe BENCH-HOW-TO.txt)
(cd dist && sha256sum GlideSetup-*.exe Glide-*.zip > SHA256SUMS.txt)
ls -la dist
