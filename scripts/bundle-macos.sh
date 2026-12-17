#!/usr/bin/env bash
set -euo pipefail

ROOT="$(cd "$(dirname "$0")/.." && pwd)"
PROFILE="${1:-release}"
APP="$ROOT/dist/Juiz.app"
TARGET_DIR="${CARGO_TARGET_DIR:-$ROOT/target}"

cd "$ROOT"
if [[ "$PROFILE" == release ]]; then
  RUSTFLAGS="${RUSTFLAGS:-} --remap-path-prefix=$HOME=~" cargo build --locked --release -p juiz ${CARGO_FLAGS:-}
else
  cargo build --locked -p juiz ${CARGO_FLAGS:-}
fi

rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$TARGET_DIR/$PROFILE/juiz" "$APP/Contents/MacOS/Juiz"
cp "$ROOT/packaging/macos/Info.plist" "$APP/Contents/Info.plist"
cp "$ROOT/packaging/macos/Juiz.icns" "$APP/Contents/Resources/Juiz.icns"
ICON_PLIST="$(mktemp -t juiz-icon)"
if xcrun actool "$ROOT/packaging/macos/Juiz.icon" --compile "$APP/Contents/Resources" --platform macosx --minimum-deployment-target 14.0 --app-icon Juiz --output-partial-info-plist "$ICON_PLIST" >/dev/null 2>&1; then
  echo "Compiled Juiz.icon into Assets.car"
else
  echo "actool could not compile Juiz.icon; the app uses Juiz.icns" >&2
fi
rm -f "$ICON_PLIST"
mkdir -p "$APP/Contents/Resources/en.lproj" "$APP/Contents/Resources/ja.lproj"
if [[ "$PROFILE" == release ]]; then
  strip -S -x "$APP/Contents/MacOS/Juiz"
fi

IDENTITY="${SIGN_IDENTITY:-}"
if [[ -z "$IDENTITY" ]]; then
  if [[ "$(security find-identity -p codesigning 2>/dev/null)" == *'"Juiz Local Signing"'* ]]; then
    IDENTITY="Juiz Local Signing"
  else
    IDENTITY=-
  fi
fi
codesign --force --sign "$IDENTITY" --options runtime --timestamp=none "$APP"
if [[ "$IDENTITY" == - ]]; then
  echo "Built $APP (ad-hoc signature)"
else
  echo "Built $APP (signed with $IDENTITY)"
fi
