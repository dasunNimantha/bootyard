#!/bin/sh
# bootyard installer for Alpine (OpenRC) and Debian/Ubuntu (systemd).
#
#   sh install.sh                           install the latest release
#   sh install.sh --binary ./bootyard       install a local binary instead
#   sh install.sh --interface eth1          serve this interface (default: the
#                                           one with the default route)
#   sh install.sh --dhcp proxy|full|off     DHCP mode for a new config
#                                           (default proxy: works next to the
#                                           router's own DHCP server)
#   sh install.sh --iso-dir /srv/isos       where the ISO files are
#   sh install.sh --uninstall [--purge]
#
# bootyard runs as the `bootyard` user with one privilege: binding ports
# below 1024. An existing /etc/bootyard/config.toml is never overwritten
# (the admin UI edits it).
set -eu

REPO="dasunNimantha/bootyard"
BIN=/usr/local/bin/bootyard
ETC=/etc/bootyard
STATE=/var/lib/bootyard
USER_NAME=bootyard

binary=""
version="latest"
iface=""
dhcp="proxy"
iso_dir="/srv/bootyard/iso"
uninstall=0
purge=0

say() { printf '%s\n' "bootyard-install: $*"; }
die() { printf '%s\n' "bootyard-install: error: $*" >&2; exit 1; }

while [ $# -gt 0 ]; do
	case "$1" in
	--binary) binary=${2:?}; shift 2 ;;
	--version) version=${2:?}; shift 2 ;;
	--interface) iface=${2:?}; shift 2 ;;
	--dhcp) dhcp=${2:?}; shift 2 ;;
	--iso-dir) iso_dir=${2:?}; shift 2 ;;
	--uninstall) uninstall=1; shift ;;
	--purge) purge=1; shift ;;
	-h|--help) sed -n '2,15p' "$0"; exit 0 ;;
	*) die "unknown option: $1" ;;
	esac
done
case "$dhcp" in proxy|full|off) ;; *) die "--dhcp must be proxy, full or off" ;; esac
# Both end up in config.toml and in shell commands: no quotes, backslashes
# or control characters.
case "$iso_dir" in /*) ;; *) die "--iso-dir must be an absolute path" ;; esac
case "$iso_dir" in *[\'\"\\]*|*[[:cntrl:]]*) die "--iso-dir must not contain quotes, backslashes or control characters" ;; esac
case "$iface" in *[!A-Za-z0-9._@-]*) die "--interface: not an interface name" ;; esac

[ "$(id -u)" = 0 ] || die "run as root"

if command -v apk >/dev/null 2>&1; then os=alpine
elif command -v apt-get >/dev/null 2>&1; then os=debian
else die "unsupported system: need Alpine (apk) or Debian/Ubuntu (apt)"
fi
if [ -d /run/systemd/system ]; then init=systemd
elif command -v openrc-run >/dev/null 2>&1 || [ -x /sbin/openrc-run ]; then init=openrc
else die "unsupported init system: need systemd or OpenRC"
fi

if [ "$uninstall" = 1 ]; then
	if [ "$init" = systemd ]; then
		systemctl disable --now bootyard >/dev/null 2>&1 || true
		rm -f /etc/systemd/system/bootyard.service
		systemctl daemon-reload
	else
		rc-service bootyard stop >/dev/null 2>&1 || true
		rc-update del bootyard default >/dev/null 2>&1 || true
		rm -f /etc/init.d/bootyard
	fi
	rm -f "$BIN"
	if [ "$purge" = 1 ]; then
		rm -rf "$STATE" "$ETC" /var/log/bootyard
		deluser "$USER_NAME" 2>/dev/null || userdel "$USER_NAME" 2>/dev/null || true
		say "removed bootyard, its config and its state (the ISO folder is kept)"
	else
		say "removed bootyard; $ETC and $STATE are kept (--purge removes them; the ISO folder is never touched)"
	fi
	exit 0
fi

# 1. The binary.
if [ "$os" = alpine ]; then apk add --quiet --no-progress ca-certificates curl
else
	export DEBIAN_FRONTEND=noninteractive
	command -v curl >/dev/null 2>&1 || { apt-get update -qq; apt-get install -y -qq --no-install-recommends ca-certificates curl >/dev/null; }
fi
if [ "$version" = latest ]; then base="https://github.com/$REPO/releases/latest/download"
else base="https://github.com/$REPO/releases/download/$version"; fi
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
sums_fetched=0
# Downloads a release asset into $tmp and checks it against SHA256SUMS.
download() { # asset
	if [ "$sums_fetched" = 0 ]; then
		curl -fsSL -o "$tmp/SHA256SUMS" "$base/SHA256SUMS" || die "checksum download failed"
		sums_fetched=1
	fi
	curl -fsSL -o "$tmp/$1" "$base/$1" || die "download of $1 failed"
	(cd "$tmp" && grep " $1\$" SHA256SUMS | sha256sum -c -) >/dev/null 2>&1 || die "checksum mismatch for $1"
}
if [ -n "$binary" ]; then
	install -m 0755 "$binary" "$BIN.new"
else
	case "$(uname -m)" in
	x86_64|amd64) arch=x86_64 ;;
	aarch64|arm64) arch=aarch64 ;;
	*) die "no release build for $(uname -m); build from source and use --binary" ;;
	esac
	asset="bootyard-$arch-linux-musl"
	say "downloading $asset ($version)"
	download "$asset"
	install -m 0755 "$tmp/$asset" "$BIN.new"
fi
"$BIN.new" --version >/dev/null || die "the binary doesn't run on this system"
mv "$BIN.new" "$BIN"
say "installed $($BIN --version)"

# 2. User, directories, config.
if ! id "$USER_NAME" >/dev/null 2>&1; then
	if [ "$os" = alpine ]; then
		addgroup -S "$USER_NAME"
		adduser -S -D -H -h "$STATE" -s /sbin/nologin -G "$USER_NAME" "$USER_NAME"
	else
		useradd --system --home-dir "$STATE" --no-create-home --shell /usr/sbin/nologin --user-group "$USER_NAME"
	fi
fi
install -d -m 0700 -o "$USER_NAME" -g "$USER_NAME" "$STATE"
# The admin UI saves settings here.
install -d -m 0750 -o "$USER_NAME" -g "$USER_NAME" "$ETC"
chown "$USER_NAME":"$USER_NAME" "$ETC"
if [ -z "$iface" ]; then
	iface=$(ip -4 route show default 2>/dev/null | sed -n 's/.* dev \([^ ]*\).*/\1/p' | head -n1)
	[ -n "$iface" ] || iface=$(ip -4 -o addr show scope global 2>/dev/null | awk '{print $2; exit}')
	[ -n "$iface" ] || die "can't find a network interface; use --interface"
fi
if [ ! -f "$ETC/config.toml" ]; then
	{
		echo "# bootyard configuration. See https://github.com/$REPO#configuration"
		echo "interface = \"$iface\""
		echo "iso_dir = \"$iso_dir\""
		echo "state_dir = \"$STATE\""
		echo
		echo "[dhcp]"
		echo "mode = \"$dhcp\"   # proxy: next to the router's DHCP; full: hand out addresses; off: the router points PXE clients here"
		if [ "$dhcp" = full ]; then
			echo "# range = [\"192.168.1.100\", \"192.168.1.150\"]   # required for full mode"
		fi
	} > "$ETC/config.toml"
	if [ "$dhcp" = full ]; then
		say "DHCP full mode needs a range: edit $ETC/config.toml, then restart bootyard"
	fi
else
	say "keeping the existing $ETC/config.toml"
fi
chown "$USER_NAME":"$USER_NAME" "$ETC/config.toml"
chmod 0640 "$ETC/config.toml"
if [ ! -d "$iso_dir" ]; then
	install -d -m 0755 "$iso_dir"
	say "created $iso_dir: put ISO files there (folders become submenus)"
elif ! su -s /bin/sh "$USER_NAME" -c 'test -r "$1" && test -x "$1"' -- sh "$iso_dir" 2>/dev/null; then
	say "warning: the $USER_NAME user can't read $iso_dir; give it read access (bootyard never changes your files)"
fi

# 3. Service. The service file comes from this script's folder, or from the
# release being installed (verified like the binary).
src=$(dirname "$0")/packaging
fetch() { # repo-path release-asset dest mode
	if [ -f "$src/$1" ]; then install -m "$4" "$src/$1" "$3"; return; fi
	download "$2"
	install -m "$4" "$tmp/$2" "$3"
}
if [ "$init" = systemd ]; then
	fetch systemd/bootyard.service bootyard.service /etc/systemd/system/bootyard.service 0644
	systemctl daemon-reload
	systemctl enable bootyard >/dev/null 2>&1
	systemctl restart bootyard
else
	fetch openrc/bootyard bootyard.openrc /etc/init.d/bootyard 0755
	rc-update add bootyard default >/dev/null 2>&1
	rc-service bootyard restart >/dev/null 2>&1 || rc-service bootyard start
fi

# 4. Where to go next.
i=0
while [ ! -s "$STATE/setup-token" ] && [ ! -s "$STATE/bootyard.db" ] && [ $i -lt 50 ]; do sleep 0.2; i=$((i + 1)); done
addr=$(ip -4 -o addr show dev "$iface" 2>/dev/null | awk '{print $4}' | cut -d/ -f1 | head -n1)
echo
say "serving $iface (${addr:-no IPv4 address}), DHCP $dhcp, ISOs from $iso_dir"
if [ -s "$STATE/setup-token" ]; then
	say "open https://${addr:-<server>}:8443/ (self-signed certificate) and enter this setup token:"
	echo
	echo "    $(cat "$STATE/setup-token")"
	echo
else
	say "admin UI: https://${addr:-<server>}:8443/"
fi
