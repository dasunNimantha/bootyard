#!/bin/sh
# End-to-end test of install.sh and bootyard in a real distro container:
# first-run setup through the web UI, a project with secrets, a scoped
# machine identity, and `bootyard run` with a pinned certificate.
#
# Usage: ci/e2e.sh alpine|debian|bookworm|ubuntu path/to/static/bootyard
set -eu
cd "$(dirname "$0")/.."
distro=${1:?usage: $0 alpine|debian|bookworm|ubuntu path/to/bootyard}
bin=$(realpath "${2:?usage: $0 alpine|debian|bookworm|ubuntu path/to/bootyard}")
name=bootyard-e2e-$distro-$$
trap 'docker rm -f "$name" >/dev/null 2>&1 || true' EXIT
mounts="-v $PWD:/src:ro -v $bin:/opt/bootyard-bin/bootyard:ro"

case "$distro" in
alpine)
	# OpenRC services under a reaping init.
	docker run -d --init --name "$name" $mounts alpine:3.23 sleep infinity >/dev/null
	docker exec "$name" sh -c 'apk add --quiet --no-progress openrc curl xorriso iproute2 >/dev/null && mkdir -p /run/openrc && touch /run/openrc/softlevel'
	;;
debian|bookworm|ubuntu)
	image=debian:trixie
	[ "$distro" = bookworm ] && image=debian:bookworm
	[ "$distro" = ubuntu ] && image=ubuntu:24.04
	# Build a throwaway image with systemd as PID 1.
	docker build -q -t "bootyard-e2e-$distro" - >/dev/null <<DOCKERFILE
FROM $image
ENV DEBIAN_FRONTEND=noninteractive
RUN apt-get update -qq && apt-get install -y -qq --no-install-recommends systemd systemd-sysv curl ca-certificates procps xorriso iproute2 >/dev/null && rm -rf /var/lib/apt/lists/*
STOPSIGNAL SIGRTMIN+3
CMD ["/sbin/init"]
DOCKERFILE
	docker run -d --name "$name" --privileged --cgroupns=host -v /sys/fs/cgroup:/sys/fs/cgroup:rw \
		--tmpfs /run --tmpfs /run/lock $mounts "bootyard-e2e-$distro" >/dev/null
	for _ in $(seq 1 50); do
		docker exec "$name" systemctl is-system-running 2>/dev/null | grep -qE 'running|degraded' && break
		sleep 0.2
	done
	;;
*) echo "unknown distro $distro" >&2; exit 2 ;;
esac

docker exec -i "$name" sh -s < ci/e2e-body.sh
