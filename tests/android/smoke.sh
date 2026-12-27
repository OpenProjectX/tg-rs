#!/usr/bin/env bash
# Build the actual fork. Only the debug variant gets the disposable localhost CA.
set -euo pipefail
cd "$(dirname "$0")/../.."
root=$PWD
export JAVA_HOME=${JAVA_HOME:-$HOME/.jdks/temurin-17.0.17}
export PATH=$JAVA_HOME/bin:$ANDROID_HOME/platform-tools:$PATH
: "${ANDROID_SERIAL:?Set ANDROID_SERIAL to an isolated emulator}"
[[ "$ANDROID_SERIAL" == emulator-* ]]
pkg=org.telegram.messenger.beta
if adb shell pm path "$pkg" | grep -q package; then
    echo 'Use a disposable emulator without Telegram Beta installed' >&2
    exit 1
fi
cd ../Telegram-Android
out=$(mktemp -d)
trap 'rm -rf "$out"' EXIT
options=()
if [[ -n "${TCK_CERT:-}" ]]; then
    export TCK_OVERLAY=$out
    mkdir -p "$out/res/raw" "$out/res/xml"
    cp "$TCK_CERT" "$out/res/raw/tg_fixture.pem"
    cat >"$out/res/xml/tg_fixture.xml" <<'XML'
<network-security-config>
  <domain-config><domain>127.0.0.1</domain><trust-anchors><certificates src="@raw/tg_fixture"/></trust-anchors></domain-config>
</network-security-config>
XML
    cat >"$out/test.gradle" <<'GRADLE'
beforeProject { p ->
    if (p.path == ':TMessagesProj_App') {
        p.pluginManager.withPlugin('com.android.application') {
            p.androidComponents.finalizeDsl { android ->
                def overlay = new File(System.getenv('TCK_OVERLAY'))
                def debug = android.sourceSets.getByName('debug')
                def manifest = new File(overlay, 'AndroidManifest.xml')
                manifest.text = debug.manifest.srcFile.text.replace('<application', '<application android:networkSecurityConfig="@xml/tg_fixture"')
                debug.manifest.srcFile(manifest)
                debug.res.srcDir(new File(overlay, 'res'))
            }
        }
    }
}
GRADLE
    options=(-I "$out/test.gradle")
fi
./gradlew :TMessagesProj_App:assembleAfatDebug -Pandroid.injected.build.abi=x86_64 --max-workers=4 --console=plain --warn "${options[@]}"
adb install --no-incremental -t TMessagesProj_App/build/intermediates/apk/afat/debug/app.apk
trap 'adb uninstall "$pkg"; rm -rf "$out"' EXIT
adb shell am start -W -n "$pkg/org.telegram.ui.LaunchActivity"
sleep 3
python3 "$root/tests/android/enter.py"
