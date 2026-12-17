#!/usr/bin/env bash
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
APP_PATH="${1:-/Applications/MonVol.app}"
BUNDLE_ID="dev.monvol.app"

export PATH="/opt/homebrew/opt/rustup/bin:$PATH"

cd "$ROOT_DIR"
cargo build --release

TMP_DIR="$(mktemp -d)"
trap 'rm -rf "$TMP_DIR"' EXIT

ICONSET="$TMP_DIR/AppIcon.iconset"
mkdir -p "$ICONSET"

python3 - "$ICONSET" <<'PY'
import math, os, struct, sys, zlib

iconset = sys.argv[1]

def write_png(path, w, h, rgba):
    def chunk(tag, data):
        return struct.pack(">I", len(data)) + tag + data + struct.pack(">I", zlib.crc32(tag + data) & 0xFFFFFFFF)
    raw = bytearray()
    stride = w * 4
    for y in range(h):
        raw.append(0)
        raw.extend(rgba[y * stride : (y + 1) * stride])
    sig = b"\x89PNG\r\n\x1a\n"
    ihdr = struct.pack(">IIBBBBB", w, h, 8, 6, 0, 0, 0)
    with open(path, "wb") as f:
        f.write(sig + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(raw), 6)) + chunk(b"IEND", b""))

def clamp01(v):
    return 0.0 if v < 0.0 else (1.0 if v > 1.0 else v)

def render_icon(size):
    buf = bytearray(size * size * 4)
    s = float(size)
    # Squircle background in dark slate gradient with subtle highlight ring + crisp white speaker
    for y in range(size):
        ny = ((y + 0.5) / s) * 2.0 - 1.0
        for x in range(size):
            nx = ((x + 0.5) / s) * 2.0 - 1.0
            # Superellipse SDF (p = 4.6 approximates Apple squircle)
            rad = (abs(nx) ** 4.6 + abs(ny) ** 4.6) ** (1.0 / 4.6)
            edge_px = (0.86 - rad) * (s * 0.5)
            bg_a = clamp01(edge_px + 0.5)
            if bg_a <= 0.0:
                continue

            # Dark charcoal glass gradient
            grad = clamp01((ny + 1.0) * 0.5)
            r = 44.0 - 20.0 * grad
            g = 48.0 - 22.0 * grad
            b = 58.0 - 24.0 * grad

            # Subtle inner rim highlight
            rim = clamp01(1.0 - abs(edge_px - 1.4) / 1.4) * (0.20 if ny < 0.0 else 0.08)
            r += (255.0 - r) * rim
            g += (255.0 - g) * rim
            b += (255.0 - b) * rim

            # Speaker glyph in normalized [-1, 1] coords
            fg = 0.0
            # Speaker body rectangle
            if -0.46 <= nx <= -0.22 and -0.18 <= ny <= 0.18:
                fg = 1.0
            # Speaker flare cone
            if -0.22 <= nx <= 0.04:
                t = (nx + 0.22) / 0.26
                half_h = 0.18 + t * 0.22
                d = (half_h - abs(ny)) * (s * 0.5)
                fg = max(fg, clamp01(d + 0.5))
            # Three concentric acoustic arcs centered at (0.02, 0.0)
            dx = nx - 0.02
            dy = ny
            if dx > 0.05 and abs(dy) <= dx * 1.12:
                dist = math.hypot(dx, dy)
                for ring, alpha_mul in [(0.19, 1.0), (0.33, 0.92), (0.47, 0.72)]:
                    ring_d = abs(dist - ring) * (s * 0.5)
                    stroke_half = max(0.9, s * 0.024)
                    fg = max(fg, clamp01(stroke_half - ring_d + 0.5) * alpha_mul)

            r = r + (248.0 - r) * fg
            g = g + (250.0 - g) * fg
            b = b + (255.0 - b) * fg

            idx = (y * size + x) * 4
            buf[idx] = int(round(clamp01(r / 255.0) * 255.0))
            buf[idx + 1] = int(round(clamp01(g / 255.0) * 255.0))
            buf[idx + 2] = int(round(clamp01(b / 255.0) * 255.0))
            buf[idx + 3] = int(round(bg_a * 255.0))
    return buf

for base, scale in [(16, 1), (16, 2), (32, 1), (32, 2), (128, 1), (128, 2), (256, 1), (256, 2), (512, 1), (512, 2)]:
    px = base * scale
    suffix = f"@{scale}x" if scale > 1 else ""
    write_png(os.path.join(iconset, f"icon_{base}x{base}{suffix}.png"), px, px, render_icon(px))
PY

iconutil -c icns "$ICONSET" -o "$TMP_DIR/AppIcon.icns"

# Stop any running instance before replacing the bundle
pkill -x monvol 2>/dev/null || true

rm -rf "$APP_PATH"
mkdir -p "$APP_PATH/Contents/MacOS" "$APP_PATH/Contents/Resources"

cp "$ROOT_DIR/target/release/monvol" "$APP_PATH/Contents/MacOS/monvol"
chmod +x "$APP_PATH/Contents/MacOS/monvol"
cp "$TMP_DIR/AppIcon.icns" "$APP_PATH/Contents/Resources/AppIcon.icns"

cat > "$APP_PATH/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleDevelopmentRegion</key>
  <string>en</string>
  <key>CFBundleDisplayName</key>
  <string>MonVol</string>
  <key>CFBundleExecutable</key>
  <string>monvol</string>
  <key>CFBundleIconFile</key>
  <string>AppIcon</string>
  <key>CFBundleIdentifier</key>
  <string>${BUNDLE_ID}</string>
  <key>CFBundleInfoDictionaryVersion</key>
  <string>6.0</string>
  <key>CFBundleName</key>
  <string>MonVol</string>
  <key>CFBundlePackageType</key>
  <string>APPL</string>
  <key>CFBundleShortVersionString</key>
  <string>0.1.0</string>
  <key>CFBundleVersion</key>
  <string>1</string>
  <key>LSMinimumSystemVersion</key>
  <string>14.0</string>
  <key>LSUIElement</key>
  <true/>
  <key>NSHighResolutionCapable</key>
  <true/>
</dict>
</plist>
PLIST

codesign --force --deep --sign - --identifier "$BUNDLE_ID" "$APP_PATH"
codesign --verify --verbose=2 "$APP_PATH"
# Ad-hoc signatures change CDHash on rebuild, so reset stale Accessibility entries cleanly.
tccutil reset Accessibility "$BUNDLE_ID" >/dev/null 2>&1 || true
echo "Bundled and signed: $APP_PATH"
