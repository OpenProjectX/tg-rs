#!/usr/bin/env bash
set -euo pipefail
cd "$(dirname "$0")/../.."
fetch() {
    local repo=$1 url=$2 revision=$3
    test ! -e "$repo"
    git init -q "$repo"
    git -C "$repo" fetch --depth 1 "$url" "$revision"
    git -C "$repo" checkout --detach "$revision"
}
fetch ../td https://github.com/tdlib/td.git 28c6f2e9c045372d50217919bf5768b7fbbe0294
fetch ../grammers https://codeberg.org/Lonami/grammers.git b2840bdc1db78047a874ea9dab8996b566097bc4
cmake -S ../td -B ../td/build -DCMAKE_BUILD_TYPE=Release
cmake --build ../td/build --target tdmtproto -j 3
