#!/usr/bin/env bash
set -eu
cd "$(dirname "$0")/../.."
td=${TD_ROOT:-../td}
mkdir -p target/tck
c++ -std=c++17 -O2 -fno-rtti -I"$td" -I"$td/tdutils" -I"$td/build/tdutils" -I"$td/tdactor" -I"$td/td/generate/auto" tests/tck/td.cpp "$td/build/libtdmtproto.a" "$td/build/tdutils/libtdutils.a" -lcrypto -lssl -lz -pthread -o target/tck/td
cargo build --locked --manifest-path tests/tck/grammers/Cargo.toml --target-dir target/tck
