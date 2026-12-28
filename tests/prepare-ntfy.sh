#!/bin/bash
set -euo pipefail
file=ntfy_2.39.0_linux_amd64.tar.gz
mkdir -p target/ntfy
cd target/ntfy
curl -fsSL --retry 4 -o "$file" "https://github.com/binwiederhier/ntfy/releases/download/v2.39.0/$file"
echo "42fa440d6a6fa141eb1a7e4ae410be9d47e42589401b861f68cfbb5d93b9c7bb  $file" | sha256sum -c -
tar -xzf "$file" ntfy_2.39.0_linux_amd64/ntfy
