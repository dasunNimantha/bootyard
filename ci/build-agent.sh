#!/bin/sh
# Builds yard-agent.exe (the WinPE agent) for x86-64 Windows with MinGW.
# Output: assets/dist/yard-agent.x86_64.exe
set -eu
cd "$(dirname "$0")/.."
IMG=bootyard-mingw:1
if ! docker image inspect "$IMG" >/dev/null 2>&1; then
	docker build -q -t "$IMG" - >/dev/null <<'DOCKERFILE'
FROM rust:1-bookworm
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends gcc-mingw-w64-x86-64 >/dev/null && rm -rf /var/lib/apt/lists/* \
 && rustup target add x86_64-pc-windows-gnu
DOCKERFILE
fi
# target/ is made here, as the caller: if Docker created it, it would be
# root-owned and cargo could not write target/debug afterwards.
mkdir -p target/win
# As root: rust-toolchain.toml selects its own toolchain, which needs the
# target added; the output is handed back to the caller afterwards.
docker run --rm -e CARGO_HOME=/cargo \
	-v "$HOME/.cargo/registry:/cargo/registry" -v "$PWD:/src" -w /src \
	-e CARGO_TARGET_DIR=/src/target/win "$IMG" sh -euc '
	rustup target add x86_64-pc-windows-gnu >/dev/null 2>&1
	cargo build -q --release --locked -p yard-agent --target x86_64-pc-windows-gnu
	chown -R '"$(id -u):$(id -g)"' /src/target /cargo/registry
'
mkdir -p assets/dist
cp target/win/x86_64-pc-windows-gnu/release/yard-agent.exe assets/dist/yard-agent.x86_64.exe
file assets/dist/yard-agent.x86_64.exe | cut -d, -f1-2
