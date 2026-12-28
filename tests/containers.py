"""Disposable PostgreSQL, HTTPS Keycloak and MinIO. Never expose test ports off loopback."""

import json
import os
import secrets
import subprocess
import tempfile
import time
from contextlib import contextmanager, ExitStack
from pathlib import Path

os.environ.setdefault("TESTCONTAINERS_RYUK_DISABLED", "true")
import requests
from testcontainers.core.container import DockerContainer


def port(c, n):
    c.get_wrapped_container().reload()
    if c.get_wrapped_container().status != "running":
        raise RuntimeError(str(c.get_logs())[-1000:])
    return c.get_wrapped_container().ports[f"{n}/tcp"][0]["HostPort"]


def container(image, n):
    return DockerContainer(image).with_bind_ports(n, ("127.0.0.1", None))


def wait(c, check):
    for _ in range(180):
        c.get_wrapped_container().reload()
        if c.get_wrapped_container().status != "running":
            break
        try:
            if check():
                return
        except requests.RequestException:
            pass
        time.sleep(0.5)
    raise RuntimeError(str(c.get_logs())[-1500:])


def realm(secret, password):
    return dict(
        realm="staff",
        enabled=True,
        sslRequired="all",
        accessTokenLifespan=900,
        clientScopes=[
            dict(
                name="tg.chat",
                protocol="openid-connect",
                attributes={"include.in.token.scope": "true"},
                protocolMappers=[
                    dict(
                        name="subject",
                        protocol="openid-connect",
                        protocolMapper="oidc-sub-mapper",
                        config={
                            "access.token.claim": "true",
                            "introspection.token.claim": "true",
                        },
                    ),
                    dict(
                        name="username",
                        protocol="openid-connect",
                        protocolMapper="oidc-usermodel-property-mapper",
                        config={
                            "user.attribute": "username",
                            "claim.name": "preferred_username",
                            "jsonType.label": "String",
                            "access.token.claim": "true",
                            "introspection.token.claim": "true",
                        },
                    ),
                    dict(
                        name="aud",
                        protocol="openid-connect",
                        protocolMapper="oidc-audience-mapper",
                        config={
                            "included.client.audience": "chat",
                            "access.token.claim": "true",
                            "introspection.token.claim": "true",
                        },
                    ),
                ],
            )
        ],
        clients=[
            dict(
                clientId="chat",
                secret=secret,
                protocol="openid-connect",
                publicClient=False,
            ),
            dict(
                clientId="mobile",
                publicClient=True,
                protocol="openid-connect",
                directAccessGrantsEnabled=True,
                attributes={"oauth2.device.authorization.grant.enabled": "true"},
                defaultClientScopes=["tg.chat"],
            ),
        ],
        users=[
            dict(
                username=name,
                enabled=True,
                firstName=name,
                lastName="Tester",
                email=name + "@example.test",
                emailVerified=True,
                credentials=[dict(type="password", value=password, temporary=False)],
            )
            for name in ["alice", "bob", "eve"]
        ],
    )


@contextmanager
def services():
    with ExitStack() as stack:
        temp = Path(stack.enter_context(tempfile.TemporaryDirectory()))
        cert = temp / "cert.pem"
        key = temp / "key.pem"
        subprocess.run(
            [
                "openssl",
                "req",
                "-x509",
                "-newkey",
                "rsa:2048",
                "-nodes",
                "-days",
                "1",
                "-subj",
                "/CN=localhost",
                "-addext",
                "subjectAltName=IP:127.0.0.1",
                "-addext",
                "basicConstraints=critical,CA:FALSE",
                "-out",
                cert,
                "-keyout",
                key,
            ],
            check=True,
            stderr=subprocess.DEVNULL,
        )
        key.chmod(0o644)
        password = secrets.token_hex(16)
        secret = secrets.token_hex(24)
        (temp / "staff-realm.json").write_text(json.dumps(realm(secret, password)))
        kc = stack.enter_context(
            container("quay.io/keycloak/keycloak:26.4.7", 8443)
            .with_volume_mapping(str(temp), "/opt/keycloak/data/import", "ro")
            .with_kwargs(user=str(os.getuid()))
            .with_command(
                "start-dev --import-realm --http-enabled=false --https-certificate-file=/opt/keycloak/data/import/cert.pem --https-certificate-key-file=/opt/keycloak/data/import/key.pem"
            )
        )
        pg = stack.enter_context(
            container("postgres:17-alpine", 5432).with_env(
                "POSTGRES_PASSWORD", password
            )
        )
        bucket = temp / "bucket"
        bucket.mkdir(mode=0o777)
        bucket.chmod(0o777)
        (bucket / "testmedia").mkdir()
        (bucket / "testmedia").chmod(0o777)
        s3 = stack.enter_context(
            container(
                "cgr.dev/chainguard/minio@sha256:c993248207127cc1e7d551822093bfc1c23b11b23fa27dea9b97544de95571b7",
                9000,
            )
            .with_env("MINIO_ROOT_USER", "tgadmin")
            .with_env("MINIO_ROOT_PASSWORD", password)
            .with_volume_mapping(str(bucket), "/data", "rw")
            .with_kwargs(user=str(os.getuid()))
            .with_command("server /data")
        )
        web = requests.Session()
        web.trust_env = False
        web.verify = str(cert)
        issuer = f"https://127.0.0.1:{port(kc, 8443)}/realms/staff"
        endpoint = f"http://127.0.0.1:{port(s3, 9000)}"
        wait(
            pg,
            lambda: (
                pg.get_wrapped_container()
                .exec_run("pg_isready -U postgres -h 127.0.0.1")
                .exit_code
                == 0
            ),
        )
        wait(s3, lambda: web.get(endpoint + "/minio/health/live", timeout=2).ok)
        wait(
            kc,
            lambda: web.get(issuer + "/.well-known/openid-configuration", timeout=2).ok,
        )
        config = web.get(issuer + "/.well-known/openid-configuration", timeout=5).json()
        assert config["issuer"] == issuer and config["device_authorization_endpoint"]

        def token(name):
            r = web.post(
                config["token_endpoint"],
                data=dict(
                    client_id="mobile",
                    grant_type="password",
                    username=name,
                    password=password,
                    scope="openid tg.chat",
                ),
                timeout=10,
            )
            r.raise_for_status()
            bearer = r.json()["access_token"]
            info = web.post(
                config["introspection_endpoint"],
                data={"token": bearer},
                auth=("chat", secret),
                timeout=5,
            ).json()
            assert (
                info.get("sub")
                and info.get("active")
                and "tg.chat" in info.get("scope", "")
                and "chat" in info.get("aud", [])
            ), {k: info.get(k) for k in ("active", "aud", "scope", "iss", "sub")}
            return bearer

        def approve(pin):
            from bs4 import BeautifulSoup
            from urllib.parse import urljoin

            session = requests.Session()
            session.trust_env = False
            session.verify = str(cert)
            r = session.get(issuer + "/device", params={"user_code": pin}, timeout=10)
            for _ in range(6):
                r.raise_for_status()
                page = BeautifulSoup(r.content, "html.parser")
                form = page.find("form")
                if not form:
                    assert any(
                        w in page.get_text().lower()
                        for w in ("success", "complete", "granted", "close")
                    ), page.get_text()[:250]
                    return
                url = urljoin(r.url, form["action"])
                assert url.startswith(issuer + "/")
                fields = {
                    v["name"]: v.get("value", "")
                    for v in form.select("input[type=hidden][name]")
                }
                fields.update(
                    username="alice", password=password, user_code=pin, accept="Yes"
                )
                r = session.post(url, data=fields, timeout=10)
            raise AssertionError("device authorization did not finish")

        token.approve = approve
        env = dict(
            TG_LOCAL_ONLY="0",
            TG_ISSUER=issuer,
            TG_CLIENT_ID="chat",
            TG_CLIENT_SECRET=secret,
            TG_AUDIENCE="chat",
            TG_PUBLIC_CLIENT_ID="mobile",
            SSL_CERT_FILE=str(cert),
            TG_INTROSPECTION_URL=config["introspection_endpoint"],
            TG_MASTER_KEY=secrets.token_hex(32),
            DATABASE_URL=f"postgres://postgres:{password}@127.0.0.1:{port(pg, 5432)}/postgres",
            TG_S3_ENDPOINT=endpoint,
            TG_BUCKET="testmedia",
            TG_S3_KEY="tgadmin",
            TG_S3_SECRET=password,
        )
        subprocess.run(
            [os.environ.get("TG_BIN", "target/debug/tg-rs"), "migrate"],
            env=dict(os.environ, **env),
            check=True,
        )
        if os.environ.get("TCK_UNIVERSAL"):
            env["TCK_KEY"] = subprocess.check_output(
                [os.environ.get("TG_BIN","target/debug/tg-rs"),"invite","personal"],
                env=dict(os.environ,**env,TG_PROFILE="community"),text=True
            ).strip()
        role_password = secrets.token_hex(24)
        grants = Path("deploy/grants.sql").read_text()
        status, output = pg.get_wrapped_container().exec_run(
            [
                "psql",
                "-U",
                "postgres",
                "-v",
                "ON_ERROR_STOP=1",
                "-c",
                f"CREATE ROLE tg_runtime LOGIN PASSWORD '{role_password}';\n" + grants,
            ]
        )
        if status:
            raise RuntimeError(output.decode()[-300:])
        env["DATABASE_URL"] = (
            f"postgres://tg_runtime:{role_password}@127.0.0.1:{port(pg, 5432)}/postgres"
        )
        yield env, token
