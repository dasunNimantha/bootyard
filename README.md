# bootyard

[![CI](https://github.com/dasunNimantha/bootyard/actions/workflows/ci.yml/badge.svg)](https://github.com/dasunNimantha/bootyard/actions/workflows/ci.yml)

**Network-boot any ISO.** Put ISO files in a folder; bootyard boots them over
the network on x86-64 BIOS and UEFI machines, with Secure Boot on: Linux live
systems and installers, and Windows Setup. (ARM64 is planned.)

Work in progress (pre-0.1). Design notes: [docs/spikes.md](docs/spikes.md).

- Open source (GPL-3.0-or-later), no encrypted blobs: the boot loaders are
  upstream iPXE and wimboot binaries, Microsoft-signed, pinned by sha256.
- Runs unprivileged: one static binary that only needs to bind low ports.

## Admin UI

bootyard serves an admin UI at **https://SERVER:8443/** (self-signed
certificate, kept in `<state_dir>/tls/`). It shows boots live, the images
with what they boot on, and every machine seen; per machine you can pick a
default image or boot an image once.

There is no login by default: anyone who can reach the UI can use it
(forms are still protected against cross-site requests). Keep port 8443
on a trusted network, or turn the login on with `auth = true`. Then the
first start prints a one-time setup token, also stored in
`<state_dir>/setup-token` (default `/var/lib/bootyard/setup-token`): open the
UI, enter it and create the admin. Forgot the password? `bootyard
reset-admin` removes the account and the next start makes a new token.

```toml
[ui]
listen = "0.0.0.0:8443"   # default
insecure_http = false     # plain HTTP: only behind a TLS proxy, or for tests
auth = false              # true: require an admin login
```

Before exposing bootyard anywhere, read [SECURITY.md](SECURITY.md).

## License

GPL-3.0-or-later. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
