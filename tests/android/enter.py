"""Only invoked by smoke.sh from the isolated disposable test application."""

import os, re, subprocess, time
import xml.etree.ElementTree as ET
from pathlib import Path


def adb(*args):
    return subprocess.check_output(["adb", *args], timeout=25)


def dump():
    adb("shell", "uiautomator", "dump", "/sdcard/tgrs.xml")
    return ET.fromstring(adb("exec-out", "cat", "/sdcard/tgrs.xml"))


def click(v):
    x, y, r, b = map(int, re.findall(r"\d+", v.attrib["bounds"]))
    adb("shell", "input", "tap", str((x + r) // 2), str((y + b) // 2))


def wait(pattern):
    for _ in range(9):
        layout = dump()
        labels = [n.get("text", "") for n in layout.iter()]
        for n in layout.iter():
            if re.fullmatch(pattern, n.get("text") or n.get("content-desc", "")):
                return n
        time.sleep(0.2)
    raise AssertionError(labels)


tree = dump()
click(tree.find(".//*[@class='android.widget.EditText']"))
adb("shell", "input", "text", os.environ["TCK_ENDPOINT"])
adb("shell", "input", "keyevent", "4")
click(tree.find(".//*[@text='Continue']"))
pin = wait("[A-Z0-9]{4}-?[A-Z0-9]{4}").get("text")
Path(os.environ["TCK_PIN"]).write_text(pin)
wait("Chats")
wait("From the server")
click(wait("bob"))
assert wait("From the server") is not None
click(dump().find(".//*[@class='android.widget.EditText']"))
adb("shell", "input", "text", "android-reply")
adb("shell", "input", "keyevent", "4")
click(wait("Send"))
wait("android-reply")
adb("shell", "input", "keyevent", "4")
wait("You: android-reply")
click(wait("Saved Messages"))
wait("Keep notes here.*")
click(dump().find(".//*[@class='android.widget.EditText']"))
adb("shell", "input", "text", "private-note")
adb("shell", "input", "keyevent", "4")
click(wait("Send"))
wait("private-note")
adb("shell", "input", "keyevent", "4")
wait("private-note")
click(wait("Contacts"))
wait("bob")
click(wait("Settings"))
wait("Sign out")
adb("shell", "input", "keyevent", "4")
wait("You: android-reply")
print("PASS Android device grant, directory, incoming message and reply")
