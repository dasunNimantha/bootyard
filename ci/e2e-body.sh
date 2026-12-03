# End-to-end checks, run as root inside a container after the init system is
# up. Run by ci/e2e.sh; expects /src (repo) and /opt/bootyard-bin/bootyard.
set -eu
fail() { echo "E2E FAIL: $*"; exit 1; }

# A small Linux-like ISO to serve.
mkdir -p /tmp/isotree/boot/grub /tmp/isotree/casper /tmp/isotree/EFI/BOOT /srv/iso/Linux
printf 'menuentry x {\n linux /casper/vmlinuz quiet\n initrd /casper/initrd\n}\n' > /tmp/isotree/boot/grub/grub.cfg
head -c 300000 /dev/urandom > /tmp/isotree/casper/initrd
head -c 100000 /dev/urandom > /tmp/isotree/casper/vmlinuz
printf 'MZ' > /tmp/isotree/EFI/BOOT/BOOTX64.EFI
xorriso -as mkisofs -quiet -R -J -V E2E -o /srv/iso/Linux/e2e.iso /tmp/isotree 2>/dev/null || fail "xorriso"
touch -t "$(date -d @$(($(date +%s) - 120)) +%Y%m%d%H%M.%S)" /srv/iso/Linux/e2e.iso

iface=$(ip -4 route show default | sed -n 's/.* dev \([^ ]*\).*/\1/p' | head -n1)
sh /src/install.sh --binary /opt/bootyard-bin/bootyard --interface "$iface" --dhcp off --iso-dir /srv/iso > /var/tmp/install.log 2>&1 \
	|| { sed 's/^/  | /' /var/tmp/install.log; fail "install.sh failed"; }
sed 's/^/  | /' /var/tmp/install.log
grep -q "setup token" /var/tmp/install.log || fail "no setup token printed"

echo "== unprivileged, one capability"
pid=""
for _ in $(seq 1 50); do pid=$(pgrep -f 'bootyard serve' | head -n1); [ -n "$pid" ] && break; sleep 0.2; done
[ -n "$pid" ] || fail "bootyard not running"
[ "$(stat -c %U /proc/$pid)" = bootyard ] || fail "runs as $(stat -c %U /proc/$pid)"
capeff=$(awk '/^CapEff/{print $2}' /proc/$pid/status)
[ "$capeff" = 0000000000000400 ] || fail "capabilities $capeff, want only cap_net_bind_service"
[ "$(stat -c '%a %U' /var/lib/bootyard)" = "700 bootyard" ] || fail "state dir: $(stat -c '%a %U' /var/lib/bootyard)"
[ "$(stat -c '%a' /etc/bootyard/config.toml)" = 640 ] || fail "config mode"

echo "== ports"
for _ in $(seq 1 50); do ss -ltn | grep -q ':8443 ' && break; sleep 0.2; done
for p in 80 445 8443 10809; do ss -ltn | grep -q ":$p " || fail "tcp $p not listening"; done
ss -lun | grep -q ':69 ' || fail "tftp not listening"

echo "== images"
bootyard check --config /etc/bootyard/config.toml | grep -q 'Linux/e2e.iso.*Linux (Casper)' || { bootyard check --config /etc/bootyard/config.toml; fail "ISO not analysed"; }

addr=$(ip -4 -o addr show dev "$iface" | awk '{print $4}' | cut -d/ -f1 | head -n1)
B=http://$addr
echo "== boot menu, TFTP, HTTP ranges"
menu=$(curl -fsS "$B/boot.ipxe?mac=52-54-00-12-34-56&buildarch=x86_64&platform=efi&version=2.0.0")
echo "$menu" | grep -q 'item iso0 e2e.iso' || { echo "$menu"; fail "ISO not in menu"; }
echo "$menu" | grep -q "sanboot --no-describe $B/iso/Linux/e2e.iso" || fail "sanboot line"
curl -fsS -o /tmp/shim.efi "tftp://$addr/x64/shim.efi" || fail "tftp"
[ "$(head -c 2 /tmp/shim.efi)" = MZ ] || fail "tftp shim not a PE file"
[ "$(curl -fsS -r 0-2047 "$B/iso/Linux/e2e.iso" | wc -c)" = 2048 ] || fail "range read"
curl -fsS -o /dev/null "$B/iso/..%2F..%2Fetc%2Fpasswd" 2>/dev/null && fail "path traversal"

echo "== admin UI"
U=https://127.0.0.1:8443
J=/tmp/jar
c() { curl -sk -b $J -c $J "$@"; }
csrf() { sed -n 's/.*name="csrf" value="\([^"]*\)".*/\1/p' | head -n1; }
t=$(c $U/setup | csrf)
code=$(c -o /dev/null -w '%{http_code}' --data-urlencode "csrf=$t" --data-urlencode "token=$(cat /var/lib/bootyard/setup-token)" \
	--data-urlencode username=admin --data-urlencode "password=e2e password 123" --data-urlencode "password2=e2e password 123" $U/setup)
[ "$code" = 303 ] || fail "setup returned $code"
c $U/images | grep -q 'e2e.iso' || fail "image not in the UI"

echo "== restart keeps everything"
if [ -d /run/systemd/system ]; then systemctl restart bootyard; else rc-service bootyard restart >/dev/null 2>&1; fi
sleep 2
rm -f $J; t=$(c $U/login | csrf)
[ "$(c -o /dev/null -w '%{http_code}' --data-urlencode "csrf=$t" --data-urlencode username=admin --data-urlencode "password=e2e password 123" $U/login)" = 303 ] || fail "login after restart"

echo "== resources"
p=$(pgrep -f 'bootyard serve' | head -n1)
echo "   bootyard serve: $(awk '/VmRSS/{print $2" "$3}' /proc/$p/status)"
echo "E2E OK"
