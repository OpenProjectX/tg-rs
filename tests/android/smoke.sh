#!/usr/bin/env bash
# Disposable launcher containing only the unmodified Android enterprise Activity.
set -euo pipefail
cd "$(dirname "$0")/../.."
export JAVA_HOME=${JAVA_HOME:-$HOME/.jdks/temurin-17.0.17}
export PATH=$JAVA_HOME/bin:$ANDROID_HOME/build-tools/36.0.0:$ANDROID_HOME/platform-tools:$PATH
: "${ANDROID_SERIAL:?Set ANDROID_SERIAL to an isolated emulator}"
[[ "$ANDROID_SERIAL" == emulator-* ]]
out=$(mktemp -d)
src=$PWD/../Telegram-Android/TMessagesProj/src/main/java/org/telegram/ui/EnterpriseActivity.java
jar=$ANDROID_HOME/platforms/android-36/android.jar
root=$PWD
cd "$out"
mkdir classes dex
javac --release 8 -cp "$jar" -d classes "$src" "$root/tests/android/EnterpriseStyle.java"
cat > AndroidManifest.xml <<'MANIFEST'
<manifest xmlns:android="http://schemas.android.com/apk/res/android" package="org.tgrs.workspacetest">
 <uses-permission android:name="android.permission.INTERNET" />
 <application android:theme="@android:style/Theme.Material.Light.NoActionBar">
  <activity android:name="org.telegram.ui.EnterpriseActivity" android:exported="true" />
 </application>
</manifest>
MANIFEST
d8 --lib "$jar" --output dex --min-api 23 classes/org/telegram/ui/*.class
if [[ -n "${TCK_CERT:-}" ]]; then
    mkdir -p res/raw res/xml
    cp "$TCK_CERT" res/raw/testca.pem
    echo '<network-security-config><base-config><trust-anchors><certificates src="@raw/testca" /></trust-anchors></base-config></network-security-config>' >res/xml/fixture.xml
    sed -i 's|<application |<application android:networkSecurityConfig="@xml/fixture" |' AndroidManifest.xml
    aapt2 compile --dir res -o resources.zip
fi
aapt2 link ${TCK_CERT:+resources.zip} -I "$jar" --min-sdk-version 23 --target-sdk-version 36 --manifest AndroidManifest.xml -o base.apk
(cd dex; zip -q ../base.apk classes.dex)
keytool -genkeypair -keyalg RSA -alias debug -dname CN=Test -keystore debug.jks -storepass android -keypass android -validity 1 >/dev/null
zipalign -f 4 base.apk app.apk
apksigner sign --ks debug.jks --ks-pass pass:android app.apk
adb install app.apk
trap 'adb uninstall org.tgrs.workspacetest' EXIT
adb shell am start -W -n org.tgrs.workspacetest/org.telegram.ui.EnterpriseActivity
sleep 1
if [[ -n "${TCK_CERT:-}" ]]; then
    python3 "$root/tests/android/enter.py"
    exit
fi
dump() { adb shell uiautomator dump /sdcard/tgrs.xml >/dev/null; adb exec-out cat /sdcard/tgrs.xml > layout.xml; }
dump
grep -q 'Custom server' layout.xml
python3 - <<'PY'
import subprocess,xml.etree.ElementTree as ET,re
def click(v):
    x,y,r,b=map(int,re.findall(r'\d+',v.attrib['bounds']))
    subprocess.run(['adb','shell','input','tap',str((x+r)//2),str((y+b)//2)],check=True)
tree=ET.parse('layout.xml')
click(tree.find(".//*[@class='android.widget.EditText']"))
subprocess.run(['adb','shell','input','text','http://insecure.example'],check=True)
subprocess.run(['adb','shell','input','keyevent','4'],check=True)
click(tree.find(".//*[@text='Continue']"))
PY
dump
grep -q 'Enter an HTTPS origin' layout.xml
echo "PASS custom server picker and rejection of cleartext origin"
