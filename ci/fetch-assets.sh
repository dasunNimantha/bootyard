#!/bin/sh
# Download the pinned upstream binaries listed in assets/manifest.toml, check
# their sha256 and unpack them into assets/dist/. Safe to re-run: files that
# are already present and correct are not downloaded again.
set -eu
cd "$(dirname "$0")/.."
out=assets/dist
mkdir -p "$out/download"
awk -F' = ' '
	/^\[\[asset\]\]/ { if (name) print name, url, sha; name = url = sha = "" }
	/^name/ { gsub(/"/, "", $2); name = $2 }
	/^url/ { gsub(/"/, "", $2); url = $2 }
	/^sha256/ { gsub(/"/, "", $2); sha = $2 }
	END { if (name) print name, url, sha }
' assets/manifest.toml | while read -r name url sha; do
	f="$out/download/$name"
	if [ -f "$f" ] && echo "$sha  $f" | sha256sum -c - >/dev/null 2>&1; then continue; fi
	echo "fetching $name"
	curl -fsSL --retry 3 -o "$f.part" "$url"
	echo "$sha  $f.part" | sha256sum -c - >/dev/null || { echo "sha256 mismatch for $name" >&2; rm -f "$f.part"; exit 1; }
	mv "$f.part" "$f"
done
rm -rf "$out/ipxe" && mkdir -p "$out/ipxe"
tar xzf "$out/download/ipxeboot" -C "$out/ipxe" --strip-components=1
cp "$out/download/wimboot" "$out/download/wimboot.arm64" "$out/download/wimboot.i386" "$out/"
echo "assets ready in $out"
