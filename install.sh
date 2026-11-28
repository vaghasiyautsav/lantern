#!/bin/bash
# Lantern installer for macOS (and Linux).
# Builds from source, installs to ~/.lantern/bin, and on macOS creates a
# double-clickable Lantern.app in ~/Applications.
set -e

bold() { printf '\033[1m%s\033[0m\n' "$*"; }

bold "Lantern — serverless LAN messenger · installer"
echo

# 1. Compiler toolchain -------------------------------------------------------
if [ "$(uname)" = "Darwin" ] && ! xcode-select -p >/dev/null 2>&1; then
    bold "Step 1: Apple Command Line Tools are needed (one-time)."
    echo "A system dialog will open — click Install, wait for it to finish,"
    echo "then run this script again."
    xcode-select --install || true
    exit 0
fi

if [ "$(uname)" = "Linux" ]; then
    MISSING=""
    command -v cc >/dev/null 2>&1 || MISSING="build-essential"
    command -v pkg-config >/dev/null 2>&1 || MISSING="$MISSING pkg-config"
    if [ -n "$MISSING" ]; then
        bold "Step 1: build tools are needed:"
        echo "    sudo apt-get install -y $MISSING"
        echo "Run that, then run this script again."
        exit 0
    fi
    # GTK 4.10+ enables the native app; older systems still get the
    # engine + CLI + localhost interface.
    if pkg-config --atleast-version=4.10 gtk4 2>/dev/null; then
        BUILD_GTK=1
    elif [ -x "$HOME/.lantern/bin/lantern-gtk" ]; then
        # The native app is installed but can no longer be built — almost
        # always an Ubuntu release upgrade, which removes -dev packages and
        # leaves the GTK runtime. Falling back the way a fresh install does
        # would quietly point the launcher at the browser version and leave
        # the old native binary running beside a new engine. Stop instead,
        # before anything is replaced, and say exactly what to run.
        echo
        bold "Can't rebuild the native Lantern app: GTK 4's development files are missing."
        echo "This usually happens after an Ubuntu upgrade. Install them, then update again:"
        echo
        echo "    sudo apt install libgtk-4-dev"
        echo
        echo "Nothing was changed — your current Lantern still works."
        exit 3
    else
        BUILD_GTK=0
        echo "note: GTK 4.10+ not found — skipping the native GTK app."
        echo "      For it, install libgtk-4-dev on Ubuntu 23.10+ / Debian 13+"
        echo "      and re-run. (Ubuntu 22.04 ships GTK 4.6 — too old.)"
    fi
fi

# 2. Rust ---------------------------------------------------------------------
export PATH="/opt/homebrew/bin:/usr/local/bin:$HOME/.cargo/bin:$PATH"
if [ -f "$HOME/.cargo/env" ]; then . "$HOME/.cargo/env"; fi
if ! command -v cargo >/dev/null 2>&1; then
    bold "Step 2: installing Rust (rustup, official installer)…"
    curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
    . "$HOME/.cargo/env"
fi

# 3. Build --------------------------------------------------------------------
cd "$(dirname "$0")"
VERSION=$(awk -F'"' '/^version = / {print $2; exit}' Cargo.toml)
[ -n "$VERSION" ] || { echo "could not read version from Cargo.toml" >&2; exit 1; }
bold "Step 3: building Lantern (first build takes a few minutes)…"
cargo build --release -p lantern-gui -p lantern-cli
if [ "${BUILD_GTK:-0}" = "1" ]; then
    cargo build --release -p lantern-gtk
fi

# 4. Install ------------------------------------------------------------------
bold "Step 4: installing…"
mkdir -p "$HOME/.lantern/bin"

# Copy-then-rename, never a plain cp over the destination: an in-app update
# reinstalls while a Lantern may still be running, and Linux refuses to write
# to a busy executable (ETXTBSY) while macOS lets you corrupt one. Renaming
# swaps the directory entry, leaving any running process on its old inode —
# and unlike unlink-then-copy there is no moment where the binary is missing,
# so a failed copy can't leave the machine without a Lantern.
install_bin() { # <built file> <destination>
    tmp="$2.new.$$"
    cp "$1" "$tmp"
    chmod 755 "$tmp"
    mv -f "$tmp" "$2"
}
install_bin target/release/lantern-gui "$HOME/.lantern/bin/lantern-gui"
install_bin target/release/lantern "$HOME/.lantern/bin/lantern"
install_bin target/release/lantern-doctor "$HOME/.lantern/bin/lantern-doctor"
if [ "${BUILD_GTK:-0}" = "1" ] && [ -f target/release/lantern-gtk ]; then
    install_bin target/release/lantern-gtk "$HOME/.lantern/bin/lantern-gtk"
fi

# The updater, as a tool a person can run deliberately (`lantern-update`) as
# well as the script the in-app button hands off to. One script, two ways in.
# The checkout it was built from is baked in so it knows what to pull.
if [ -f packaging/update.sh ]; then
    tmp="$HOME/.lantern/bin/lantern-update.new.$$"
    sed "s|__REPO__|$(pwd)|" packaging/update.sh > "$tmp"
    chmod 755 "$tmp"
    mv -f "$tmp" "$HOME/.lantern/bin/lantern-update"
fi

# What was just installed, for lantern-update: a checkout that is current
# while the install is not still has a build to do.
git rev-parse --short HEAD > "$HOME/.lantern/installed-commit" 2>/dev/null || true

# Linux: desktop entry + icon so Lantern appears in the app launcher.
if [ "$(uname)" = "Linux" ]; then
    for s in 512 256 128 48; do
        mkdir -p "$HOME/.local/share/icons/hicolor/${s}x${s}/apps"
        cp "assets/icon/png/lantern-${s}.png" \
           "$HOME/.local/share/icons/hicolor/${s}x${s}/apps/lantern.png"
    done
    mkdir -p "$HOME/.local/share/applications"
    if [ "${BUILD_GTK:-0}" = "1" ]; then
        LAUNCH_EXEC="$HOME/.lantern/bin/lantern-gtk"
    else
        LAUNCH_EXEC="sh -c '$HOME/.lantern/bin/lantern-gui & sleep 1; xdg-open http://localhost:3999'"
    fi
    # The filename must equal the GTK application id. A Wayland compositor
    # only knows a window by its app_id, and finds its icon by looking for
    # <app_id>.desktop — so a file named lantern.desktop leaves the running
    # app with a generic fallback icon even though search finds it fine.
    # StartupWMClass covers the same match on X11.
    rm -f "$HOME/.local/share/applications/lantern.desktop"
    cat > "$HOME/.local/share/applications/local.lantern.gtk.desktop" <<EOF
[Desktop Entry]
Name=Lantern
Comment=Serverless LAN messenger
Exec=$LAUNCH_EXEC
Terminal=false
Icon=lantern
Type=Application
Categories=Network;InstantMessaging;
StartupWMClass=local.lantern.gtk
EOF
    update-desktop-database "$HOME/.local/share/applications" 2>/dev/null || true
    echo "Added Lantern to your application launcher."

    # Start at login, hidden. This is how "messages pop up even though the
    # app isn't open" works — the same way it works in every tray messenger:
    # the process is resident from login, only the window comes and goes.
    # Delete this file to opt out.
    mkdir -p "$HOME/.config/autostart"
    sed 's|^Exec=.*|Exec=env LANTERN_START_HIDDEN=1 '"$HOME"'/.lantern/bin/lantern-gtk|' \
        "$HOME/.local/share/applications/local.lantern.gtk.desktop" \
        > "$HOME/.config/autostart/local.lantern.gtk.desktop"
    echo "Lantern will start in the background at login (delete ~/.config/autostart/local.lantern.gtk.desktop to disable)."
fi

# 5. macOS app bundle ---------------------------------------------------------
if [ "$(uname)" = "Darwin" ]; then
    # Prefer the system /Applications (visible in Finder, Spotlight, and
    # Launchpad); fall back to ~/Applications only if it isn't writable.
    if [ -w "/Applications" ]; then
        APP="/Applications/Lantern.app"
    else
        APP="$HOME/Applications/Lantern.app"
        echo "note: /Applications not writable — installing to ~/Applications"
        echo "      (Finder: Go → Go to Folder… → ~/Applications)"
    fi
    # Build the bundle beside the old one and swap at the end, so a failed
    # compile leaves the working Lantern in place instead of a gutted one —
    # which matters most during an in-app update, where the app being
    # replaced is the app that asked for the update.
    STAGE="$APP.new"
    rm -rf "$STAGE"
    mkdir -p "$STAGE/Contents/MacOS"

    # Native SwiftUI app — no web view. Compiled locally with Apple's
    # swiftc from the Command Line Tools; no Xcode needed. Falls back to a
    # browser launcher only if swiftc is somehow unavailable.
    EXECUTABLE="Lantern"
    if command -v swiftc >/dev/null 2>&1; then
        bold "Step 5: compiling the native macOS app (SwiftUI)…"
        ARCH="$(uname -m)"
        build_app() {
            swiftc -parse-as-library -O \
                -target "${ARCH}-apple-macos13.0" "$@" \
                -o "$STAGE/Contents/MacOS/Lantern" \
                apps/macos-native/Lantern.swift
        }
        SWIFT_LOG="$(mktemp)"; RETRY_LOG="$(mktemp)"
        if ! build_app 2>"$SWIFT_LOG"; then
            # The macOS 27 SDK makes SwiftUI's @State a macro, and the macro's
            # plugin (libSwiftUIMacros) ships only inside Xcode. With just the
            # Command Line Tools every @State fails: "plugin for module
            # 'SwiftUIMacros' not found". The Tools also install the previous
            # SDK, which predates the macro, so build against that instead;
            # the app still targets macOS 13 either way.
            BUILT=""
            if grep -q 'SwiftUIMacros' "$SWIFT_LOG"; then
                DEFAULT_SDK="$(cd "$(xcrun --show-sdk-path)" && pwd -P)"
                TRIED=" $DEFAULT_SDK "
                for sdk in $(ls -d "$(dirname "$DEFAULT_SDK")"/MacOSX[0-9]*.sdk 2>/dev/null | sort -V -r); do
                    real="$(cd "$sdk" && pwd -P)"
                    case "$TRIED" in *" $real "*) continue ;; esac
                    TRIED="$TRIED$real "
                    echo "This SDK's SwiftUI needs Xcode to compile; using $(basename "$real") instead…"
                    if build_app -sdk "$real" 2>"$RETRY_LOG"; then BUILT=1; break; fi
                done
            fi
            if [ -z "$BUILT" ]; then
                # An older SDK that got further has the errors that matter.
                if [ -s "$RETRY_LOG" ]; then cat "$RETRY_LOG" >&2; else cat "$SWIFT_LOG" >&2; fi
                rm -rf "$STAGE"
                echo
                echo "Couldn't compile the Mac app, so Lantern.app was not replaced."
                if grep -q 'SwiftUIMacros' "$SWIFT_LOG" &&
                   { [ ! -s "$RETRY_LOG" ] || grep -q 'SwiftUIMacros' "$RETRY_LOG"; }; then
                    echo "This SDK's SwiftUI needs Xcode (free in the App Store). Install it,"
                    echo "run: sudo xcode-select -s /Applications/Xcode.app — then update again."
                fi
                exit 1
            fi
        fi
        rm -f "$SWIFT_LOG" "$RETRY_LOG"
    else
        echo "swiftc not found — falling back to browser launcher"
        EXECUTABLE="lantern-launch"
        cat > "$STAGE/Contents/MacOS/lantern-launch" <<'LAUNCH'
#!/bin/bash
PORT=3999
if ! curl -s "http://localhost:$PORT/api/me" >/dev/null 2>&1; then
    mkdir -p "$HOME/.lantern"
    nohup "$HOME/.lantern/bin/lantern-gui" --gui-port "$PORT" \
        >> "$HOME/.lantern/gui.log" 2>&1 &
    for _ in $(seq 1 40); do
        curl -s "http://localhost:$PORT/api/me" >/dev/null 2>&1 && break
        sleep 0.25
    done
fi
open "http://localhost:$PORT"
LAUNCH
        chmod +x "$STAGE/Contents/MacOS/lantern-launch"
    fi

    mkdir -p "$STAGE/Contents/Resources"
    cp assets/icon/Lantern.icns "$STAGE/Contents/Resources/Lantern.icns"

    cat > "$STAGE/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN"
  "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Lantern</string>
  <key>CFBundleDisplayName</key><string>Lantern</string>
  <key>CFBundleIdentifier</key><string>local.lantern.gui</string>
  <key>CFBundleVersion</key><string>${VERSION}</string>
  <key>CFBundleShortVersionString</key><string>${VERSION}</string>
  <key>CFBundleExecutable</key><string>${EXECUTABLE}</string>
  <key>CFBundleIconFile</key><string>Lantern</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSLocalNetworkUsageDescription</key>
  <string>Lantern finds the other computers running Lantern on this network, and sends your messages and files straight to them. Nothing goes over the internet.</string>
  <key>NSBonjourServices</key>
  <array><string>_lantern-check._tcp</string></array>
  <key>NSAppTransportSecurity</key>
  <dict><key>NSAllowsLocalNetworking</key><true/></dict>
</dict></plist>
PLIST
    # Sign the bundle (ad-hoc) so the app's code-signing identifier is its
    # bundle id. swiftc's output is only linker-signed, as "Lantern", and
    # macOS matches the Local Network switch by signing identifier: with the
    # wrong one, the switch can read On in System Settings while every
    # message to another computer still fails with "No route to host", and
    # no prompt ever appears. Signing the bundle also binds Info.plist.
    if ! codesign --force --sign - --identifier local.lantern.gui "$STAGE" 2>/dev/null; then
        echo "warning: couldn't sign Lantern.app — on this Mac, messages may not reach"
        echo "         other computers even with Local Network access switched on."
    fi
    # Swap: the old bundle only goes away once the new one is complete.
    rm -rf "$APP"
    mv "$STAGE" "$APP"
    # Nudge Finder/Dock to notice the icon.
    touch "$APP"
    echo "Created $APP"
fi

echo
bold "Done."
if [ "$(uname)" = "Darwin" ]; then
    echo "  • Double-click  Lantern  in ${APP%/Lantern.app}  (or ⌘-Space and type Lantern)"
elif [ "${BUILD_GTK:-0}" = "1" ]; then
    echo "  • Launch Lantern from your app menu, or run: ~/.lantern/bin/lantern-gtk"
else
    echo "  • Run: ~/.lantern/bin/lantern-gui   then open http://localhost:3999"
    echo "  • The window opens at http://localhost:3999 — only this machine can reach it."
fi
echo "  • Other machines running Lantern on this network appear automatically."
echo
echo "Try it right now with a second instance on this Mac:"
echo "  ~/.lantern/bin/lantern-gui --name Second --data-dir ~/.lantern2 \\"
echo "      --discovery-port 3940 --targets 3939,3940 --gui-port 4000"
echo "  (your main instance needs --targets 3939,3940 too for same-machine chat;"
echo "   across two different machines the defaults just work)"
