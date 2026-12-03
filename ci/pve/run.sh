#!/bin/sh
# From the laptop: optionally rebuild + deploy bootyard to the test CT, run a
# byt.sh scenario on pve, and fetch the frames, events and a contact sheet.
#   ci/pve/run.sh [--deploy] VMID NAME 'STEPS'
set -eu
cd "$(dirname "$0")/../.."
PVE=${BYT_PVE:?set BYT_PVE to the Proxmox host, e.g. root@pve}
CT=127
OUT=${BYT_OUT:-target/pve-runs}
if [ "${1:-}" = --deploy ]; then
	shift
	docker run --rm -u "$(id -u):$(id -g)" -e HOME=/tmp -e CARGO_HOME=/cargo -v "$HOME/.cargo/registry:/cargo/registry" \
		-v "$PWD:/src" -w /src -e CARGO_TARGET_DIR=/src/target/alpine rust:1-alpine \
		sh -c 'cargo build -q --release --locked -p bootyard' 2>&1 | grep -v -e '^info' -e '^warn' -e 'auto-install' -e 'rustup' || true
	scp -q target/alpine/release/bootyard "$PVE:/root/bootyard.new"
	# Push under a new name and rename: a running binary can't be overwritten.
	ssh "$PVE" "pct push $CT /root/bootyard.new /usr/local/bin/bootyard.new --perms 755 && rm /root/bootyard.new && pct exec $CT -- sh -c 'mv /usr/local/bin/bootyard.new /usr/local/bin/bootyard && systemctl restart bootyard && sleep 1 && systemctl is-active bootyard'" 2>&1 | grep -v -e perl -e LC_ -e LANG -e locale -e 'are supported' -e '^\s' -e 'Please check' -e 'Falling back'
	want=$(sha256sum target/alpine/release/bootyard | cut -c1-16)
	have=$(ssh "$PVE" "pct exec $CT -- sha256sum /usr/local/bin/bootyard" 2>/dev/null | cut -c1-16)
	[ "$want" = "$have" ] || { echo "deploy FAILED: CT has $have, built $want" >&2; exit 1; }
	scp -q ci/pve/byt.sh "$PVE:/root/byt/byt.sh"
	echo "deployed"
fi
VMID=$1 NAME=$2 STEPS=$3
ssh "$PVE" "LC_ALL=C bash /root/byt/byt.sh $VMID $NAME '$STEPS'" 2>/dev/null
rm -rf "${OUT:?}/$NAME"; mkdir -p "$OUT"
scp -q -r "$PVE:/root/byt/runs/$NAME" "$OUT/"
echo "--- events"; cat "$OUT/$NAME/events.log"
python3 ci/pve/sheet.py "$OUT/$NAME"
