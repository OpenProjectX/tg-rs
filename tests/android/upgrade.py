"""Upgrade an already enrolled disposable emulator without granting new permissions."""
import os
import subprocess
import sys
import time
import xml.etree.ElementTree as ET

pkg = "org.openprojectx.messenger"
if not os.environ.get("ANDROID_SERIAL","").startswith("emulator-"):
    raise SystemExit("Select an isolated emulator with ANDROID_SERIAL")


def adb(*args):
    return subprocess.check_output(["adb", *args], timeout=120)


def restart(expected):
    adb("shell","am","force-stop",pkg)
    adb("shell","am","start","-W","-n",pkg+"/org.telegram.ui.LaunchActivity")
    for _ in range(25):
        adb("shell","uiautomator","dump","/sdcard/tgrs-upgrade.xml")
        root=ET.fromstring(adb("exec-out","cat","/sdcard/tgrs-upgrade.xml"))
        labels={n.get("text") or n.get("content-desc") for n in root.iter()}
        if "Messaging server" in labels:
            raise AssertionError("session lost on startup")
        if "Chats" in labels and expected in labels:
            return
        if any("send you notifications?" in (s or "") for s in labels):
            adb("shell","input","keyevent","4")
        time.sleep(.25)
    raise AssertionError("expected navigation missing")


if __name__=="__main__":
    restart("People")
    if sys.argv[1:]!=["--before"]:
        assert b"Success" in adb("install","--no-incremental","-r",sys.argv[1])
        restart("Home")
        restart("Home")
        print("PASS in-place signed upgrade and subsequent restart retained enterprise session")
