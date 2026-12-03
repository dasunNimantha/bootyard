# Security

## Reporting a vulnerability

Please report vulnerabilities privately through GitHub's "Report a
vulnerability" (Security → Advisories) on this repository, not in a public
issue. You'll get an answer within a week.

## What network booting can and can't protect

PXE and the boot protocols it relies on (DHCP, TFTP, HTTP, NBD, SMB) have
no authentication or encryption that firmware supports. bootyard is meant
for a **trusted LAN or a dedicated provisioning VLAN**. On such a network:

- **Anyone on the network can boot and read every image.** The ISO
  folder is served read-only over HTTP, NBD and SMB to any client. Don't
  put images there that contain secrets.
- **Boot traffic can be tampered with** by anyone who can intercept it.
  With Secure Boot on, the firmware only runs Microsoft-signed loaders
  (iPXE, shim, wimboot and the ISOs' own signed loaders), but initrds,
  boot configurations and the Windows PE extras are not signed.
- **The SMB password is not a secret from the network.** Windows PE gets
  the read-only share's password (`<state_dir>/smb-password`) in a file
  served to every booting client. It only keeps out casual SMB clients;
  the share never allows writes.
- **The answer file is public.** `[windows] unattend` is served without
  authentication to any client that boots Windows. Never put passwords,
  product keys or domain-join credentials you care about in it.
- **DHCP.** In `full` and `proxy` mode bootyard answers DHCP on its
  interface. Run `full` only where it is the network's sole DHCP server;
  `off` leaves DHCP to your router.

## The admin UI

- HTTPS on port 8443 with a self-signed certificate (`<state_dir>/tls/`);
  plain HTTP only with `insecure_http = true`, behind a TLS proxy.
- **No login by default** (`[ui] auth = false`): anyone who can reach port
  8443 can change what machines boot. Forms are protected against
  cross-site requests in either mode. Set `auth = true` on any network
  you don't fully trust: then Argon2id passwords (at least 12 characters),
  12-hour sessions stored only as hashes, per-address login throttling, and
  an audit log of every change.

## How bootyard limits damage

- Runs as the unprivileged `bootyard` user with a single capability,
  `CAP_NET_BIND_SERVICE`; the systemd unit adds a read-only system, a
  system-call filter and no access to devices, kernel tunables or other
  processes. The ISO folder is only ever opened read-only.
- Boot services listen on the configured interface's address only.
- Connection limits and timeouts on NBD and TFTP, header timeouts on HTTP;
  ISO parsing is
  bounded and a malformed image can't take the server down.
- Releases: every asset, including `install.sh` and the service files, is
  listed in `SHA256SUMS` and has signed build provenance
  (`gh attestation verify <file> -R dasunNimantha/bootyard`). The installer
  checks every file it downloads against `SHA256SUMS`.
