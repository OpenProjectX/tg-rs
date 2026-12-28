"""Full fork exercised on a disposable emulator."""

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
    for _ in range(20):
        layout = dump()
        labels = [n.get("text") or n.get("content-desc","") for n in layout.iter()]
        if "Turn on notifications" in labels or any("send you notifications?" in label or "access photos and videos" in label for label in labels):
            adb("shell","input","keyevent","4")
            continue
        for n in layout.iter():
            if re.fullmatch(pattern, n.get("text") or n.get("content-desc", "")):
                return n
        time.sleep(0.2)
    raise AssertionError("Missing UI element " + pattern)


wait("Messaging server")
tree = dump()
click(tree.find(".//*[@class='android.widget.EditText']"))
adb("shell", "input", "text", os.environ.get("TCK_ENDPOINT", "http://insecure.example"))
adb("shell", "input", "keyevent", "4")
click(wait("Continue"))
if "TCK_PIN" not in os.environ:
    wait("Enter an HTTPS origin.*")
    print("PASS custom server rejects cleartext")
    raise SystemExit()
pin = wait("[A-Z0-9]{4}-?[A-Z0-9]{4}").get("text")
Path(os.environ["TCK_PIN"]).write_text(pin)
wait("Chats")
def restart():
    pkg = "org.telegram.messenger.beta"
    adb("shell","am","force-stop",pkg)
    adb("shell","am","start","-W","-n",pkg+"/org.telegram.ui.LaunchActivity")
    wait("Chats")
restart()
print("PASS cold restart without another sign-in")
if "TCK_COMMUNITY" in os.environ:
    click(wait("People"))
    wait("Departments")
    click(wait("Accounts(?:, .*)?"))
    click(wait("Add account"))
    wait("Messaging server")
    field=dump().find(".//*[@class='android.widget.EditText']")
    click(field)
    adb("shell","input","keyevent","123")
    adb("shell","input","keyevent",*(["67"]*len(field.get("text",""))))
    adb("shell","input","text",os.environ["TCK_COMMUNITY"])
    adb("shell","input","keyevent","4")
    click(wait("Continue"))
    wait("Join your community")
    for i,value in enumerate(["personal",os.environ["TCK_KEY"]]):
        click(dump().findall(".//*[@class='android.widget.EditText']")[i])
        adb("shell","input","text",value)
        adb("shell","input","keyevent","4")
    click(wait("Sign in"))
    wait("Chats")
    restart()
    click(wait("People"))
    wait("Contacts")
    assert "Departments" not in [n.get("text") for n in dump().iter()]
    click(wait("Accounts(?:, .*)?"))
    click(wait("(?i).*alice.*127.*"))
    wait("Chats")
    print("PASS community and enterprise accounts survive restart and switch")

# The native RecyclerView draws the preview itself. Only the search field
# above the first row has a stable accessibility node on all Android versions.
search=wait("Search Chats")
x,y,r,b=map(int,re.findall(r"\d+",search.get("bounds")))
time.sleep(2)
adb("shell","input","tap",str((x+r)//2),str(b+(b-y)))
wait("(?is).*From the server.*")
click(wait("Message"))
adb("shell", "input", "text", "android-reply")
time.sleep(2)
# The native Send node includes transparent padding on its left.
x,y,r,b=map(int,re.findall(r"\d+",wait("Send").get("bounds")))
adb("shell","input","tap",str(r-(b-y)//2),str((y+b)//2))
wait("(?is).*android-reply.*Sent at.*")
click(wait("Go back"))
wait("Search Chats")
click(wait("More options"))
click(wait("Saved Messages"))
wait("Message")
time.sleep(3)
click(wait("Message"))
adb("shell", "input", "text", "private-note")
time.sleep(2)
x,y,r,b=map(int,re.findall(r"\d+",wait("Send").get("bounds")))
adb("shell","input","tap",str(r-(b-y)//2),str((y+b)//2))
wait("(?is).*private-note.*Sent at.*")
print("PASS native dialogs, history, reply and Saved Messages")
click(wait("Go back"))
wait("Search Chats")
click(wait("People"))
wait("Departments")
wait("(?i)bob(?:, .*)?")
print("PASS organization directory")
click(wait("(?i)bob(?:, .*)?"))
wait("Message")
wait("(?is).*android-reply.*")
print("PASS open colleague directly from People")
click(wait("Go back"))
wait("Departments")
time.sleep(1)
click(wait("New group"))
wait("Create group .*")
click(wait("(?i)bob.*"))
click(wait(r"Create group \(1\)"))
click(wait("Group name"))
adb("shell", "input", "text", "Platform")
adb("shell", "input", "keyevent", "4")
click(wait("(?i)create"))
wait("Message")
click(wait("Message"))
adb("shell", "input", "text", "group-note")
time.sleep(2)
x,y,r,b=map(int,re.findall(r"\d+",wait("Send").get("bounds")))
adb("shell","input","tap",str(r-(b-y)//2),str((y+b)//2))
wait("(?is).*group-note.*Sent at.*")
print("PASS native group creation and messaging")

offline=Path(os.environ["TCK_PIN"]).with_suffix(".offline")
offline.touch()
click(wait("Message"))
adb("shell","input","text","offline-note")
time.sleep(2)
x,y,r,b=map(int,re.findall(r"\d+",wait("Send").get("bounds")))
adb("shell","input","tap",str(r-(b-y)//2),str((y+b)//2))
time.sleep(4)
restart()
time.sleep(4)
offline.unlink()
time.sleep(16)

if os.getenv("TG_NTFY_URL"):
    pkg="org.telegram.messenger.beta"
    adb("shell","pm","grant",pkg,"android.permission.POST_NOTIFICATIONS")
    adb("shell","input","keyevent","3")
    time.sleep(3)
    pid=adb("shell","pidof",pkg).decode().strip()
    listener=adb("shell","pidof",pkg+":workpush").strip()
    assert listener and pid.isdigit()
    # Reclaim only the disposable test application's UI process, without force-stopping its package.
    adb("shell","run-as",pkg,"kill","-9",pid)
    time.sleep(2)
    assert adb("shell","pidof",pkg+":workpush").strip()==listener
    assert subprocess.run(["adb","shell","pidof",pkg]).returncode!=0
    Path(os.environ["TCK_PIN"]).with_suffix(".wake").touch()
    for _ in range(30):
        if b"private-ntfy-test" in adb("shell","dumpsys","notification","--noredact"):
            print("PASS ntfy received after main process death")
            break
        time.sleep(1)
    else:
        raise AssertionError("No notification after main process death")
