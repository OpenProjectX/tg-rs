# Verification

Run from tg-rs on Linux with a local Docker daemon, Python 3.12, stable Rust, OpenSSL development headers, CMake, a C++17 compiler and zlib. Keep ../td alongside this checkout. Grammers test dependencies are vendored at the revision in README.md. Use an isolated environment without production secrets. The Testcontainers fixtures publish random ports on loopback and use temporary bind mounts. They clean up on normal exit. Ryuk is disabled by default, so an interrupted process can leave disposable resources.

```bash
python3 -m venv .venv
source .venv/bin/activate
pip install -r tests/requirements.txt
export PYTHONPATH=client:tests TG_BIN=target/release/tg-rs
cargo fmt --check
cargo clippy --locked --all-targets -- -D warnings
cargo test --locked
cargo build --locked --release
# If the sibling TDLib build is absent
cmake -S ../td -B ../td/build -DCMAKE_BUILD_TYPE=Release
cmake --build ../td/build --target tdmtproto -j 4
tests/tck/build.sh
python tests/tck.py
docker build -f tests/openldap.Dockerfile -t tg-rs-openldap:test .
python tests/directory.py
tests/run.sh
python tests/recovery.py
python tests/restore.py
TG_SENDERS=12 TG_SECONDS=65 python tests/load.py
```

- tests/directory.py uses a local Unix socket from an OpenLDAP Testcontainer with the deployed schema and ACLs. It checks credential validation, empty passwords, username reuse, cross-replica sessions, MTProto access, logout and directory outages.
- The compatibility kit starts two processes, PostgreSQL 17, Keycloak over TLS and MinIO. It uses TDLib Transport and Grammers crypto for encrypted state, contact search, send, duplicate retry and history RPCs, validates replay rejection and uses Telethon for additional TL methods. It covers the workspace API, room permissions, attachment authorization and revocation. Both native helpers start with a provisioned device key. Full TDLib or Grammers client login is outside this suite.
- The Rust tests include an isolated key negotiation round trip and deterministic malformed frame coverage. Keep a separate gate for continuous fuzzing and independent protocol review.
- tests/run.sh covers restricted grants, mocked IdP failures, restart, concurrent fan-in and offboarding. tests/recovery.py uses Testcontainers to kill its disposable synchronous primary, promote after confirmed exit, and verify in-process recovery. tests/failover.sh exercises manual promotion.
- tests/load.py uses a fresh PostgreSQL container, two nodes and paced encrypted sends to one recipient. It checks continuity and message contents after the run. The result includes Python, HTTP and loopback overhead. This is a correctness soak at a fixed rate, with a maximum of 780 seconds per run due to session expiry.

## Android checks

Use a disposable, unlocked emulator with API 36, Android build tools 36.0.0 and JDK 17. Set ANDROID_HOME, JAVA_HOME and ANDROID_SERIAL to your test environment. Keep the Python environment above active.

```bash
export PATH="$ANDROID_HOME/platform-tools:$PATH"
tests/android/smoke.sh
python tests/android/device.py
```

The account test provisions an invitation on a second test endpoint, signs into the community and work profiles in one APK, restarts Android, then switches back to the work account. The test-only Keycloak realm issues 15-minute access tokens to cover emulator startup.

The harness builds the full sibling Android fork with the x86_64 debug variant. Use an emulator without Telegram Beta installed. The first check rejects cleartext. The second uses a temporary debug manifest overlay to trust only the disposable certificate for 127.0.0.1, forwards loopback ports over adb, approves the device grant in Keycloak and checks the reply on the server. The overlay is outside the source tree. Release builds never use it.

## Local evaluation on 2026-12-27

The release binary passed five Rust tests, strict Clippy, the two-node TCK with TDLib 28c6f2e9c and Grammers b2840bd, and the restricted-role integration suite. The Docker image built locally. Both Android debug ABIs passed signature checks. The x86_64 fork launched on an emulator. The isolated activity passed the device flow and two-way chat test.

| Drill | Observation |
|---|---|
| Paced fan-in, shared host with concurrent builds and tests | 744 messages from 12 senders in 65.3 seconds, contiguous IDs and matching contents. Send p50 40.29 ms, p95 185.56 ms, p99 276.44 ms. |
| Synchronous standby | Local harness confirmed primary exit, promoted the standby and switched the endpoint. Same process recovered in 0.81 seconds. |
| tests/restore.py | Restored pg_dump into a new PostgreSQL container, rotated the root, cleared device records, rejected old credentials, checked snapshot boundary, retried an earlier send and verified new writes. Excludes object storage and WAL replay. |

These observations establish functional behavior on one machine. Measure latency under the intended concurrency, database size, WAN conditions and fault model before setting an SLO.

The dependency check upgraded object_store to 0.14.3 and quick-xml to 0.42.0. cargo audit still exits nonzero for libsqlite3-sys and rsa in Cargo.lock. Neither appears in the enabled build graph under `cargo tree --locked --target all -i libsqlite3-sys` or `cargo tree --locked --target all -i rsa`. Recheck before enabling additional SQLx features. The active object_store dependency also brings in chrono 0.4.46, flagged as unmaintained. Track upstream changes and recheck the lockfile before deployment.
