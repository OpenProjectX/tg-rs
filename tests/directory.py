"""Run the same LDAPI configuration as the deployment in two disposable containers."""

from contextlib import ExitStack
import os
import secrets
import subprocess
import tempfile
from pathlib import Path
from urllib.parse import quote
from containers import DockerContainer, container, port, wait
from e2e import BIN, node
from recovery import ready
from tck import api, web
from chat import Client, f

BASE = "ou=people,dc=tg,dc=openprojectx,dc=org"


def main():
    with ExitStack() as stack:
        folder = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        directory = stack.enter_context(
            DockerContainer("tg-rs-openldap:test").with_volume_mapping(
                str(folder), "/run/slapd", "rw"
            )
        )
        ldap = directory.get_wrapped_container()
        wait(
            directory,
            lambda: (
                ldap.exec_run("ldapwhoami -Q -Y EXTERNAL -H ldapi:///").exit_code == 0
            ),
        )

        def modify(ldif):
            result = ldap.exec_run(
                [
                    "sh",
                    "-ec",
                    'printf "%s\\n" "$1" | ldapmodify -Q -Y EXTERNAL -H ldapi:///',
                    "test",
                    ldif,
                ]
            )
            assert result.exit_code == 0, result.output[:120]

        assert (
            ldap.exec_run(
                "ldapadd -Q -Y EXTERNAL -H ldapi:/// -f /directory.ldif"
            ).exit_code
            == 0
        )
        password = secrets.token_hex(24)
        dn = "uid=alice," + BASE

        def add():
            modify(f"""dn: {dn}
changetype: add
objectClass: inetOrgPerson
uid: alice
cn: Alice Smith
sn: Smith
userPassword: {password}
""")

        add()
        db_password = secrets.token_hex(20)
        db = stack.enter_context(
            container("postgres:17-alpine", 5432).with_env(
                "POSTGRES_PASSWORD", db_password
            )
        )
        ready(db)
        env = dict(
            TG_AUTH="ldap",
            TG_LOCAL_ONLY="0",
            TG_LDAP_REALM="test",
            TG_LDAP_BASE_DN=BASE,
            TG_LDAP_URL="ldapi://" + quote(str(folder / "ldapi"), safe=""),
            TG_MASTER_KEY=secrets.token_hex(32),
            DATABASE_URL=f"postgres://postgres:{db_password}@127.0.0.1:{port(db, 5432)}/postgres",
        )
        subprocess.run([BIN, "migrate"], env=dict(os.environ, **env), check=True)
        one, _ = stack.enter_context(node(**env))
        two, _ = stack.enter_context(node(**env))
        assert api(one, "config") == dict(auth="ldap", files=False)
        assert (
            web.post(
                one + "/v1/session", headers={"Authorization": "Bearer bad"}, timeout=5
            ).status_code
            == 401
        )

        def login(name, pw, status=200):
            r = web.post(
                one + "/v1/session/ldap",
                json=dict(username=name, password=pw),
                headers={"X-TG-Layer": "233"},
                timeout=7,
            )
            assert r.status_code == status, r.status_code
            if status == 200:
                return r.json()

        for uid, pw in [
            ("alice", ""),
            ("alice", "wrong"),
            ("missing", password),
            ("alice,dc=test", password),
            ("*", password),
        ]:
            login(uid, pw, 401)
        a = login("alice", password)
        assert Client(two, a).call(f.updates.GetStateRequest()).pts == 0
        assert api(two, "dialogs", a)["user_id"] == a["user_id"]
        assert login("ALICE", password)["user_id"] == a["user_id"]
        api(two, "logout", a, {})
        api(one, "dialogs", a, status=401)
        modify(f"dn: {dn}\nchangetype: delete\n")
        login("alice", password, 401)
        add()
        assert login("alice", password)["user_id"] != a["user_id"]
        ldap.stop(timeout=2)
        login("alice", password, 503)
        print(
            "PASS OpenLDAP bind, validation, account isolation, cross-node MTProto, logout and outage"
        )


if __name__ == "__main__":
    main()
