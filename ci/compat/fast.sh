#!/bin/sh
# Fast ISO check: fetches only the first HEAD_MB of an ISO (by HTTP range,
# the rest of the file stays a hole in a sparse file) and runs
# `bootyard check --json` on it. ISO layout, boot loaders, initrds and kernel
# command lines are at the front of the image, so this finds most
# incompatibilities without downloading gigabytes.
#
#   ci/compat/fast.sh ID path/to/bootyard OUT_DIR [HEAD_MB]
#
# Runs on CI runners: never on a developer machine's disk or network.
set -u
cd "$(dirname "$0")/../.."
id=${1:?usage: $0 ID bootyard OUT_DIR [HEAD_MB]}
bin=$(realpath "${2:?}")
out=${3:?}
head_mb=${4:-700}
mkdir -p "$out"
entry=$(jq -c --arg id "$id" '.[] | select(.id==$id)' ci/compat/isos.json)
[ -n "$entry" ] || { echo "no such id: $id" >&2; exit 2; }
# Some images keep their boot files late: a larger head for those.
more=$(printf '%s' "$entry" | jq -r '.head_mb // empty')
[ -n "$more" ] && [ "$more" -gt "$head_mb" ] && head_mb=$more
name=$(printf '%s' "$entry" | jq -r .name)
url=$(printf '%s' "$entry" | jq -r '.url // empty')
index=$(printf '%s' "$entry" | jq -r '.index // empty')
pattern=$(printf '%s' "$entry" | jq -r '.pattern // empty')

stop() { # message: record a failure before the ISO could be checked
	jq -nc --arg id "$id" --arg name "$name" --arg url "$url" --arg m "$1" \
		'{id:$id, name:$name, url:$url, ok:false, problems:[$m]}' >"$out/$id.json"
	echo "FAIL $id: $1"
	exit 1
}

if [ -z "$url" ]; then
	# Optional: newest version folder first ("subdir" pattern), the file inside
	# it ("pattern"); "base" is the download prefix when it differs from the index.
	subdir=$(printf '%s' "$entry" | jq -r '.subdir // empty')
	base=$(printf '%s' "$entry" | jq -r '.base // empty')
	sub=
	if [ -n "$subdir" ]; then
		page=$(curl -fsSL --retry 3 --max-time 60 "$index") || stop "download page not reachable: $index"
		sub=$(printf '%s' "$page" | grep -oE "$subdir" | sort -uV | tail -1)
		[ -n "$sub" ] || stop "no folder matching $subdir at $index"
	fi
	page=$(curl -fsSL --retry 3 --max-time 60 "$index$sub") || stop "download page not reachable: $index$sub"
	file=$(printf '%s' "$page" | grep -oE "$pattern" | sort -uV | tail -1)
	[ -n "$file" ] || stop "no file matching $pattern at $index$sub"
	url="${base:-$index}$sub$file"
fi
echo "$id: $url"

# Total size from a one-byte range request (mirrors and redirectors are
# flaky: a few attempts).
size=
for _ in 1 2 3 4 5; do
	size=$(curl -fsSL --retry 2 --max-time 60 -r 0-0 -D - -o /dev/null "$url" 2>/dev/null |
		tr -d '\r' | awk 'tolower($1)=="content-range:" { split($NF, a, "/"); s = a[2] } END { print s }')
	case "$size" in '' | *[!0-9]*) sleep 10 ;; *) break ;; esac
done
case "$size" in '' | *[!0-9]*) stop "can't get the size of $url (no range support?)" ;; esac

dir=$(mktemp -d)
f=$dir/$(basename "${url%%\?*}")
want=$((head_mb * 1048576))
[ "$want" -gt "$size" ] && want=$size
# Resumable: slow mirrors cut transfers short, so each attempt continues
# where the last one stopped. `head -c` ends the transfer at the wanted size
# even if a server ignores the range.
: >"$dir/part"
try=0
while [ "$(wc -c <"$dir/part")" -lt "$want" ] && [ "$try" -lt 8 ]; do
	try=$((try + 1))
	have=$(wc -c <"$dir/part")
	curl -fsSL --max-time 600 --speed-limit 51200 --speed-time 30 -r "$have-$((want - 1))" "$url" |
		head -c "$((want - have))" >>"$dir/part" || true
done
[ "$(wc -c <"$dir/part")" -ge "$want" ] || stop "short download after $try attempts: got $(wc -c <"$dir/part") of $want bytes"
truncate -s "$size" "$f"
dd if="$dir/part" of="$f" conv=notrunc status=none
rm -f "$dir/part"
touch -d '-1 minute' "$f"

mkdir -p "$dir/iso" "$dir/state"
mv "$f" "$dir/iso/"
cat >"$dir/config.toml" <<TOML
interface = "lo"
iso_dir = "$dir/iso"
state_dir = "$dir/state"
TOML
# Diagnostics for CI logs: what the boot configs of an unrecognised image say.
if command -v isoinfo >/dev/null 2>&1 && [ "${DIAG:-0}" = 1 ]; then
	echo "--- diag $id: files"
	isoinfo -i "$dir/iso/$(ls "$dir/iso")" -R -f 2>/dev/null | grep -iE '\.(cfg|conf)$|loader|syslinux|grub' | head -60
	for c in $(isoinfo -i "$dir/iso/$(ls "$dir/iso")" -R -f 2>/dev/null | grep -iE '(loader/entries/.*\.conf|syslinux/.*\.cfg|grub/grub\.cfg|isolinux/.*\.cfg)$' | head -8); do
		echo "--- diag $id: $c"
		isoinfo -i "$dir/iso/$(ls "$dir/iso")" -R -x "$c" 2>/dev/null | head -c 3000
	done
fi
res=$("$bin" check --json --config "$dir/config.toml" 2>"$dir/err") || stop "bootyard check failed: $(head -c 300 "$dir/err")"
[ -n "$res" ] || stop "bootyard found no image"
printf '%s\n' "$res" | head -n1 |
	jq -c --arg id "$id" --arg name "$name" --arg url "$url" --argjson head "$head_mb" \
		'. + {id:$id, name:$name, url:$url, head_mb:$head}' >"$out/$id.json"
cat "$out/$id.json"
rm -rf "$dir"
[ "$(jq -r .ok "$out/$id.json")" = true ]
