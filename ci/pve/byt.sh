#!/bin/bash
# bootyard test harness, run ON the Proxmox host.
#
#   byt.sh VMID NAME 'STEPS'
#
# Records the VM's screen every second (keeping only frames that change)
# for the whole run, while STEPS drive it. STEPS is a ';'-separated list:
#   start | stop
#   wait REGEX [SECS]   wait until a bootyard log line matches (default 120 s)
#   keys K1 K2 ...      qm sendkey, 0.3 s apart (up, down, ret, esc, ...)
#   sleep SECS
#   shot                force a frame now
#   next ISO            make the VM's next menu boot ISO (relative path)
#   keep                leave the VM running at the end (default: stop it)
# Output: /root/byt/runs/NAME/{frames/*.ppm,events.log,timeline.txt}
set -u
VMID=$1 NAME=$2 STEPS=$3
KEEP=0
CT=${BYT_CT:-127}
OUT=/root/byt/runs/$NAME
rm -rf "$OUT"; mkdir -p "$OUT/frames"
T0=$(date +%s.%N)
SINCE=$(date '+%Y-%m-%d %H:%M:%S')
ts() { awk -v t0="$T0" -v t="$(date +%s.%N)" 'BEGIN{printf "%6.1f", t-t0}'; }
log() { echo "$(ts)  $*" | tee -a "$OUT/timeline.txt"; }

record() {
	local last="" n=0
	while [ -e "$OUT/.rec" ]; do
		local f="$OUT/frames/tmp.ppm"
		qm monitor "$VMID" <<<"screendump $f" >/dev/null 2>&1
		if [ -s "$f" ]; then
			local h; h=$(md5sum <"$f" | cut -c1-12)
			if [ "$h" != "$last" ]; then
				n=$((n + 1)); mv "$f" "$OUT/frames/$(printf %04d $n)_$(ts | tr -d ' ').ppm"; last=$h
			else rm -f "$f"; fi
		fi
		sleep 1
	done
}

events() { pct exec "$CT" -- journalctl -u bootyard --since "$SINCE" --no-pager -o cat 2>/dev/null; }

touch "$OUT/.rec"
IFS=';' read -ra parts <<<"$STEPS"
for step in "${parts[@]}"; do
	set -- $step
	cmd=${1:-}; shift || true
	case "$cmd" in
	start)
		qm stop "$VMID" >/dev/null 2>&1
		ok=0
		for i in 1 2 3 4 5 6 7 8 9 10; do
			qm start "$VMID" >/dev/null 2>&1
			qm status "$VMID" | grep -q running && { ok=1; break; }
			sleep 2
		done
		[ $ok = 1 ] || { log "FAILED to start VM $VMID"; rm -f "$OUT/.rec"; exit 1; }
		record & log "start VM $VMID (fresh)" ;;
	stop) qm stop "$VMID" >/dev/null 2>&1; log "stop" ;;
	wait)
		re=$1; secs=${2:-120}; end=$(( $(date +%s) + secs )); ok=0
		while [ "$(date +%s)" -lt "$end" ]; do
			if events | grep -qE "$re"; then ok=1; break; fi
			sleep 0.5
		done
		[ $ok = 1 ] && log "saw /$re/" || log "TIMEOUT waiting for /$re/ ($secs s)" ;;
	keys) for k in "$@"; do qm sendkey "$VMID" "$k"; sleep 0.3; done; log "keys $*" ;;
	sleep) sleep "$1"; log "slept $1" ;;
	next)
		mac=$(qm config "$VMID" | sed -n 's/^net0: [a-z0-9]*=\([0-9A-Fa-f:]*\).*/\1/p' | tr 'A-F:' 'a-f-')
		pct exec "$CT" -- sh -c "mkdir -p /var/lib/bootyard/next && printf '%s' '$*' > /var/lib/bootyard/next/$mac"
		log "next boot of $mac: $*" ;;
	shot) qm monitor "$VMID" <<<"screendump $OUT/frames/9999_$(ts | tr -d ' ')_shot.ppm" >/dev/null 2>&1; log "shot" ;;
	keep) KEEP=1; log "VM will be left running" ;;
	"") ;;
	*) log "unknown step: $cmd" ;;
	esac
done
rm -f "$OUT/.rec"; sleep 1.5
[ "${KEEP:-0}" = 1 ] || qm stop "$VMID" >/dev/null 2>&1
events | sed 's/^[^ ]* *//' >"$OUT/events.log"
log "done: $(ls "$OUT/frames" | wc -l) frames"
