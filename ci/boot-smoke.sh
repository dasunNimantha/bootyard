#!/bin/sh
# Boot smoke test with real firmware (QEMU): bootyard serves full DHCP on a
# private bridge; a SeaBIOS VM (QEMU's own iPXE ROM, so the iPXE upgrade
# path runs) and an OVMF VM with Secure Boot on and Microsoft's keys
# enrolled must both reach bootyard's menu.
#
#   sudo ci/boot-smoke.sh path/to/bootyard [out-dir]
#
# Needs: qemu-system-x86, ovmf, ipxe-qemu, iproute2. Uses KVM when there is
# /dev/kvm, plain emulation otherwise.
set -eu
BIN=$(realpath "${1:?usage: $0 path/to/bootyard [out-dir]}")
OUT=$(realpath -m "${2:-target/boot-smoke}")
BR=br-byt
NET=10.98.0
rm -rf "$OUT" && mkdir -p "$OUT/iso" "$OUT/state"
log() { echo "boot-smoke: $*"; }

cleanup() {
	set +e
	[ -n "${BPID:-}" ] && kill "$BPID" 2>/dev/null
	for t in tapbyt0 tapbyt1; do ip link del "$t" 2>/dev/null; done
	ip link del "$BR" 2>/dev/null
}
trap cleanup EXIT

ip link add "$BR" type bridge
ip addr add "$NET.1/24" dev "$BR"
ip link set "$BR" up
for t in tapbyt0 tapbyt1; do
	ip tuntap add "$t" mode tap
	ip link set "$t" master "$BR" up
done

cat >"$OUT/config.toml" <<EOF
interface = "$BR"
iso_dir = "$OUT/iso"
state_dir = "$OUT/state"
[dhcp]
mode = "full"
range = ["$NET.100", "$NET.150"]
[menu]
timeout_secs = 0
[ui]
listen = "127.0.0.1:18443"
EOF
"$BIN" serve --config "$OUT/config.toml" >"$OUT/bootyard.log" 2>&1 &
BPID=$!
sleep 2
kill -0 "$BPID" || { cat "$OUT/bootyard.log"; exit 1; }

ACCEL=tcg
[ -w /dev/kvm ] && ACCEL=kvm
log "accelerator: $ACCEL"

# Waits until bootyard logged the menu for MAC, or fails after SECS.
wait_menu() { # mac secs
	i=0
	while [ $i -lt "$2" ]; do
		grep -q "client=$1 stage=\"menu\"" "$OUT/bootyard.log" && return 0
		sleep 1
		i=$((i + 1))
	done
	return 1
}

run_vm() { # name mac tap qemu-args...
	name=$1 mac=$2 tap=$3
	shift 3
	qemu-system-x86_64 -accel "$ACCEL" -m 512 -display none \
		-monitor unix:"$OUT/$name.mon",server,nowait \
		-netdev tap,id=n0,ifname="$tap",script=no,downscript=no \
		-device e1000,netdev=n0,mac="$mac" -boot n "$@" \
		>"$OUT/$name.qemu.log" 2>&1 &
	echo $!
}

shot() { # name
	echo "screendump $OUT/$1.ppm" | socat - UNIX-CONNECT:"$OUT/$1.mon" >/dev/null 2>&1 || true
}

fail=0

log "BIOS (SeaBIOS + QEMU's iPXE ROM)"
VPID=$(run_vm bios 52:54:00:00:00:01 tapbyt0 -machine pc)
if wait_menu 52:54:00:00:00:01 240; then log "BIOS: menu reached"; else log "BIOS: no menu"; fail=1; fi
sleep 3
shot bios
kill "$VPID" 2>/dev/null || true

log "UEFI with Secure Boot (OVMF, Microsoft keys)"
CODE=/usr/share/OVMF/OVMF_CODE_4M.secboot.fd
cp /usr/share/OVMF/OVMF_VARS_4M.ms.fd "$OUT/uefi.vars.fd"
VPID=$(run_vm uefi 52:54:00:00:00:02 tapbyt1 \
	-machine q35,smm=on -global driver=cfi.pflash01,property=secure,value=on \
	-drive if=pflash,format=raw,unit=0,readonly=on,file="$CODE" \
	-drive if=pflash,format=raw,unit=1,file="$OUT/uefi.vars.fd")
if wait_menu 52:54:00:00:00:02 300; then log "UEFI SB: menu reached"; else log "UEFI SB: no menu"; fail=1; fi
grep "client=52:54:00:00:00:02 stage=\"script\"" "$OUT/bootyard.log" | grep -q "Secure Boot on" \
	&& log "UEFI SB: client reports Secure Boot on" || { log "UEFI SB: Secure Boot not reported on"; fail=1; }
sleep 3
shot uefi
kill "$VPID" 2>/dev/null || true

log "boot events:"
grep 'stage=' "$OUT/bootyard.log" | sed 's/^[^ ]* *//' | cut -c1-160
exit $fail
