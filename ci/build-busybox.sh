#!/bin/sh
# Builds a static busybox (musl, Alpine) for the initrd hook from the pinned
# source in assets/manifest.toml. Output: assets/dist/busybox.x86_64 (and
# busybox.aarch64 when run with ARCH=aarch64 on a host with qemu binfmt).
set -eu
cd "$(dirname "$0")/.."
ARCH=${ARCH:-x86_64}
case "$ARCH" in x86_64) PLAT=linux/amd64 ;; aarch64) PLAT=linux/arm64 ;; *) echo "ARCH?" >&2; exit 2 ;; esac
src=assets/dist/download/busybox-src
[ -f "$src" ] || ci/fetch-assets.sh
out=assets/dist/busybox.$ARCH
docker run --rm --platform "$PLAT" -v "$PWD:/w" -w /tmp alpine:3.23 sh -euc '
	apk add -q build-base linux-headers perl bzip2 >/dev/null
	tar xjf /w/'"$src"'
	cd busybox-*
	make -s defconfig >/dev/null
	# Static, and without applets that do not build against current kernel
	# headers or are not needed in an initrd.
	sed -i \
		-e "s/^# CONFIG_STATIC is not set/CONFIG_STATIC=y/" \
		-e "s/^CONFIG_TC=y/# CONFIG_TC is not set/" \
		-e "s/^CONFIG_FEATURE_TC_INGRESS=y/# CONFIG_FEATURE_TC_INGRESS is not set/" \
		.config
	make -s oldconfig </dev/null >/dev/null
	grep -q "^CONFIG_NBDCLIENT=y" .config || { echo "nbd-client applet missing" >&2; exit 1; }
	grep -q "^CONFIG_UDHCPC=y" .config || { echo "udhcpc applet missing" >&2; exit 1; }
	make -s -j"$(nproc)" >/dev/null 2>&1 || make -j1
	strip busybox
	cp busybox /w/'"$out"'
	chown '"$(id -u):$(id -g)"' /w/'"$out"'
'
file "$out" | cut -d, -f1-3
