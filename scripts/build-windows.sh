#!/bin/bash
# Windows .exe'sini Linux'tan çapraz derler (cargo-xwin + MSVC hedefi).
# Gerekenler: rustup target add x86_64-pc-windows-msvc; cargo install cargo-xwin;
# clang-cl, llvm-lib, llvm-rc (Debian/Ubuntu: clang + llvm paketleri).
# lld-link yoksa Rust'ın kendi lld'si kullanılır.
set -euo pipefail
cd "$(dirname "$0")/.."

LLVM_BIN="${LLVM_BIN:-$(ls -d /usr/lib/llvm-*/bin 2>/dev/null | sort -V | tail -1)}"
SHIM="$PWD/target/xwin-shim"
mkdir -p "$SHIM"
if ! command -v lld-link >/dev/null && [ ! -x "$LLVM_BIN/lld-link" ]; then
    RUST_LLD="$(find "$(rustc --print sysroot)" -name rust-lld -type f | head -1)"
    # rustc bazen "-flavor link"i kendisi verir; vermediyse ekle.
    cat > "$SHIM/lld-link" <<SH
#!/bin/sh
if [ "\$1" = "-flavor" ]; then exec "$RUST_LLD" "\$@"; fi
exec "$RUST_LLD" -flavor link "\$@"
SH
    chmod +x "$SHIM/lld-link"
fi
export PATH="$SHIM:$LLVM_BIN:$PATH"

npx tauri build --runner cargo-xwin --target x86_64-pc-windows-msvc --no-bundle "$@"

mkdir -p dist
cp target/x86_64-pc-windows-msvc/release/kopru.exe dist/Kopru.exe
ls -la dist/Kopru.exe
