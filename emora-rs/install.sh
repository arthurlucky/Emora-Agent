#!/bin/bash
# install.sh — Installer EMORA (Rust binary)
# Pakai:
#   curl -fsSL https://raw.githubusercontent.com/arthurlucky/Emora-Agent/main/emora-rs/install.sh | bash
# Opsi env:
#   EMORA_VERSION=v1.2.0   versi rilis tertentu (default: latest)
#   EMORA_INSTALL_DIR=DIR  folder tujuan (default: ~/.local/bin, Termux: $PREFIX/bin)
#   EMORA_DRY_RUN=1        hanya tampilkan rencana, tidak mengunduh/memasang
set -euo pipefail

REPO="arthurlucky/Emora-Agent"
VERSION="${EMORA_VERSION:-latest}"
DRY_RUN="${EMORA_DRY_RUN:-0}"

detect_asset() {
  local os arch
  os="$(uname -s)"
  arch="$(uname -m)"
  # Termux: Android userland, binary aarch64-linux-android.
  if [ -n "${TERMUX_VERSION:-}" ] || [ -d /data/data/com.termux ]; then
    echo "emora-termux-aarch64"
    return
  fi
  case "$os" in
    Linux)
      case "$arch" in
        x86_64|amd64) echo "emora-linux-x86_64" ;;
        aarch64|arm64) echo "emora-linux-aarch64" ;;
        *) echo "" ;;
      esac
      ;;
    Darwin)
      case "$arch" in
        arm64) echo "emora-macos-arm64" ;;
        x86_64) echo "emora-macos-x86_64" ;;
        *) echo "" ;;
      esac
      ;;
    *)
      echo ""
      ;;
  esac
}

ASSET="$(detect_asset)"
if [ -z "$ASSET" ]; then
  echo "❌ Platform tidak didukung installer: $(uname -s) $(uname -m)" >&2
  echo "   Build dari source: git clone https://github.com/$REPO && cd Emora-Agent/emora-rs && cargo build --release" >&2
  exit 1
fi

if [ -n "${EMORA_INSTALL_DIR:-}" ]; then
  INSTALL_DIR="$EMORA_INSTALL_DIR"
elif [ -n "${PREFIX:-}" ] && [ -d "${PREFIX:-}/bin" ] && [ -n "${TERMUX_VERSION:-}" ]; then
  INSTALL_DIR="$PREFIX/bin"
else
  INSTALL_DIR="$HOME/.local/bin"
fi

if [ "$VERSION" = "latest" ]; then
  BASE_URL="https://github.com/$REPO/releases/latest/download"
else
  BASE_URL="https://github.com/$REPO/releases/download/$VERSION"
fi
ARCHIVE="$ASSET.tar.gz"
URL="$BASE_URL/$ARCHIVE"
SUM_URL="$URL.sha256"

echo "🚀 EMORA (Rust) installer"
echo "   Asset   : $ARCHIVE ($VERSION)"
echo "   Tujuan  : $INSTALL_DIR/emora"

if [ "$DRY_RUN" = "1" ]; then
  echo "   [dry-run] unduh $URL"
  echo "   [dry-run] verifikasi $SUM_URL"
  echo "   [dry-run] pasang ke $INSTALL_DIR/emora"
  exit 0
fi

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

echo "⬇️  Mengunduh $URL"
if ! curl -fsSL "$URL" -o "$TMP/$ARCHIVE"; then
  echo "❌ Gagal mengunduh. Rilis binary mungkin belum dibuat untuk versi ini." >&2
  echo "   Build dari source: git clone https://github.com/$REPO && cd Emora-Agent/emora-rs && cargo build --release" >&2
  echo "   Binary hasil build: emora-rs/target/release/emora-rs (salin sebagai 'emora')" >&2
  exit 1
fi

echo "🔐 Verifikasi checksum SHA256"
curl -fsSL "$SUM_URL" -o "$TMP/$ARCHIVE.sha256"
(cd "$TMP" && { sha256sum -c "$ARCHIVE.sha256" 2>/dev/null || shasum -a 256 -c "$ARCHIVE.sha256"; })

tar -xzf "$TMP/$ARCHIVE" -C "$TMP"
mkdir -p "$INSTALL_DIR"
install -m 0755 "$TMP/emora" "$INSTALL_DIR/emora"

echo "✅ Terpasang: $INSTALL_DIR/emora"
case ":$PATH:" in
  *":$INSTALL_DIR:"*) ;;
  *) echo "⚠️  $INSTALL_DIR belum ada di PATH. Tambahkan: export PATH=\"$INSTALL_DIR:\$PATH\"" ;;
esac
echo "   Jalankan: emora setup   lalu   emora"
echo "   Catatan: WhatsApp & plugin JS (opsional) tetap butuh Node.js + npm install di folder EMORA."
