#!/bin/bash
# Run in a new iOS simulator. Pass a compatible device type and runtime.
set -euo pipefail
cd "$(dirname "$0")"
umask 077
work=$(mktemp -d)
sim=$(xcrun simctl create "MediaPairing-$$" "$1" "$2")
cleanup() {
    if [[ -n ${server:-} ]]; then
        kill "$server" 2>/dev/null || true
        wait "$server" 2>/dev/null || true
    fi
    xcrun simctl delete "$sim"
    rm -rf "$work"
}
trap cleanup EXIT
app="$work/Probe.app"
mkdir "$app"
cat > "$app/Info.plist" <<'PLIST'
<plist version="1.0"><dict>
<key>CFBundleExecutable</key><string>Probe</string>
<key>CFBundleIdentifier</key><string>invalid.example.MediaProbe</string>
<key>CFBundlePackageType</key><string>APPL</string>
<key>CFBundleVersion</key><string>1</string>
<key>UIDeviceFamily</key><array><integer>1</integer></array>
<key>UILaunchScreen</key><dict/>
<key>MinimumOSVersion</key><string>16.0</string>
</dict></plist>
PLIST
cat > "$work/entitlements.plist" <<'PLIST'
<plist version="1.0"><dict>
<key>application-identifier</key><string>EXAMPLE123.invalid.example.MediaProbe</string>
<key>keychain-access-groups</key><array><string>EXAMPLE123.invalid.example.MediaProbe</string></array>
</dict></plist>
PLIST
# Simulator processes read entitlements from the Mach-O section.
xcrun --sdk iphonesimulator swiftc -swift-version 6 -target arm64-apple-ios16.0-simulator \
    -Xlinker -sectcreate -Xlinker __TEXT -Xlinker __entitlements -Xlinker "$work/entitlements.plist" \
    Sources/MediaPairing/*.swift Tests/Probe.swift -o "$app/Probe"
codesign --force --sign - "$app"
xcrun simctl bootstatus "$sim" -b > /dev/null
# Trust this short-lived certificate in the disposable simulator only.
cat > "$work/tls.cnf" <<'CONF'
[req]
distinguished_name = dn
prompt = no
x509_extensions = tls
[dn]
CN = localhost
[tls]
basicConstraints = critical,CA:TRUE
subjectAltName = IP:127.0.0.1,DNS:localhost
extendedKeyUsage = serverAuth
CONF
openssl req -new -x509 -nodes -newkey rsa:2048 -sha256 -days 1 -config "$work/tls.cnf" \
    -keyout "$work/key.pem" -out "$work/cert.pem" 2>"$work/openssl.log"
xcrun simctl keychain "$sim" add-root-cert "$work/cert.pem"
fixture="$PWD/Tests/host.py"
(cd "$work" && exec python3 "$fixture") &
server=$!
for ((i=0; i<30; i++)); do
    kill -0 "$server"
    if test -s "$work/port"; then break; fi
    sleep 1
done
test -s "$work/port"
SIMCTL_CHILD_TEST_PORT=$(cat "$work/port")
export SIMCTL_CHILD_TEST_PORT
xcrun simctl install "$sim" "$app"
for ((i=0; i<3; i++)); do
    if xcrun simctl launch "$sim" invalid.example.MediaProbe 2>"$work/launch"; then break; fi
    sleep 2
done
if [[ $i == 3 ]]; then
    cat "$work/launch"
    exit 1
fi
result="$(xcrun simctl get_app_container "$sim" invalid.example.MediaProbe data)/Documents/result"
for ((i=0; i<60; i++)); do
    if test -f "$result"; then
        cat "$result"
        grep -Fqx 'MediaPairing passed' "$result"
        exit
    fi
    sleep 1
done
exit 1
