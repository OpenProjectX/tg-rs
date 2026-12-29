"""Provision an isolated Stalwart submission identity without printing its credential."""
import os
import pathlib
import secrets
import smtplib
import ssl
import sys

sys.path.insert(0,"/opt/stalwart/pilot-tools")
from admin_api import create, get

os.umask(0o077)
cfg = pathlib.Path("/etc/tg-community/delivery.env")
name = "community"
host = "mx1.openprojectx.org"
domain = "openprojectx.org"
address = name+"@"+domain
did = next(d["id"] for d in get("Domain") if d["name"] == domain)
if not cfg.exists():
    if any(a["name"]==name and a["domainId"]==did for a in get("Account")):
        raise SystemExit("Address already exists, refusing to reassign")
    password = secrets.token_hex(32)
    pending = cfg.with_suffix(".pending")
    with pending.open("x") as out:
        out.write(f"TG_SMTP_HOST={host}\nTG_SMTP_USER={address}\nTG_SMTP_FROM={address}\nTG_SMTP_PASSWORD={password}\n")
    create("Account", {"@type":"User","name":name,"domainId":did,
        "credentials":{"0":{"@type":"Password","secret":password}}})
    pending.rename(cfg)
password = next(l.split("=",1)[1] for l in cfg.read_text().splitlines() if l.startswith("TG_SMTP_PASSWORD="))
with smtplib.SMTP_SSL(host,465,timeout=12,context=ssl.create_default_context()) as smtp:
    smtp.login(address,password)
print("Stalwart authenticated over TLS")
