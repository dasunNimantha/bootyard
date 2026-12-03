# Testing

## Unit tests

`cargo test --workspace` covers DHCP parsing and replies (per mode,
architecture and relay), leases, TFTP (options, tsize probe, windowsize,
block rollover, write refusal), HTTP Range, menu generation, the catalog and
the virtual TFTP paths. Run `ci/fetch-assets.sh` first: the loaders are
embedded at build time.

### Admin UI

`src/web/tests.rs` drives the admin router in-process (tower `oneshot`, no
sockets): setup with the token, login and its per-address throttle, CSRF
rejection, pages needing a session (htmx gets `HX-Redirect`), escaping,
boot once (writes `<state_dir>/next/<mac>`, refuses unknown images and
`../` paths, is used by the next menu once), the per-machine default
changing the generated menu, the events pager, forgetting a machine, the
embedded assets and the password change ending sessions. `src/store.rs`
has its own tests for the SQLite store.

A quick manual check without root, in a user and network namespace (only
`lo` exists there):

    cat > /tmp/by.toml <<EOF
    interface = "lo"
    iso_dir = "/tmp/by/iso"
    state_dir = "/tmp/by/state"
    [dhcp]
    mode = "off"
    [windows]
    smb_port = 1445
    [ui]
    listen = "127.0.0.1:8443"
    EOF
    mkdir -p /tmp/by/iso && unshare -rn sh -c 'ip link set lo up; target/debug/bootyard serve --config /tmp/by.toml & sleep 2; curl -sk https://127.0.0.1:8443/setup | grep -c "Setup token"; kill %1'

The log shows the setup token on the first start.

## Real firmware on Proxmox

Everything that talks to firmware is checked on real firmware.

- **Network:** isolated bridge `vmbr9` on the pve host, with no uplink and no host address.
- **CT 127 `bootyard-test`:** runs the dev build as a systemd service. Config `/etc/bootyard/config.toml`, ISOs at `/srv/iso` (read-only).
- **CT 959 `byt-router`:** dnsmasq at 10.99.0.254, standing in for a home router in the `proxy` and `off` tests.
- **VM 950 `byt-uefi-sb`:** OVMF with Secure Boot and Microsoft keys, vTPM, e1000e NIC (WinPE has no virtio driver).
- **VM 951 `byt-bios`:** SeaBIOS. Its NIC boot ROM is QEMU's iPXE 1.20.1, which bootyard upgrades to its own pinned iPXE.

`ci/pve/run.sh [--deploy] VMID NAME 'STEPS'` builds the static binary,
deploys it (and checks its sha256 in the CT), then runs `ci/pve/byt.sh` on
pve. byt.sh starts the VM fresh and records a screenshot every second,
keeping only frames that changed. It waits on bootyard's boot events and
sends keys when they arrive. Results go to a contact sheet plus the event
log (in `target/pve-runs/`, or `$BYT_OUT`). Set `BYT_PVE` to the Proxmox
host (`root@<host>`) first. Example:

    BYT_PVE=root@pve ci/pve/run.sh --deploy 951 bios-ubuntu \
      'start; wait stage="menu" 60; keys up ret; wait stage="boot" 20; sleep 45; shot'

Matrix passed on 2026-12-03 (menu reached):

| DHCP mode | UEFI x64 + Secure Boot | BIOS (iPXE ROM upgraded) |
|---|---|---|
| full | yes | yes |
| proxy (dnsmasq gives addresses) | yes | yes |
| off (dnsmasq points here) | yes | yes |

Not covered by VMs: a real BIOS PXE ROM (non-iPXE) loading
`bios/undionly.kpxe`. That needs physical hardware.

### Slice 2: virtual images (2026-12-03)

Every Linux ISO is served as a virtual image with each initrd moved past the
end of the ISO and extended by a cpio archive (empty for now). The goal:
reach the same point as booting the raw ISO, which is the distro's initrd
running and looking for its live medium (found over NBD in slice 3).

| ISO | UEFI x64 + Secure Boot | BIOS |
|---|---|---|
| Ubuntu 26.04 (casper) | initrd running (splash) | initrd running (splash) |
| Mint 22.2 (casper) | GRUB → kernel → initrd, waits for medium | — |
| SystemRescue 13.03 (archiso) | unsigned: shown as "needs Secure Boot off" | archiso hooks, waits for RESCUE1303 |
| Manjaro 25.0.3 (archiso) | unsigned: shown as "needs Secure Boot off" | archiso hooks, waits for MANJARO_CINNAMON |
| Kali 2026.1 installer (d-i) | unsigned: shown as "needs Secure Boot off" | installer language screen |

Use `next ISO` in byt.sh scenarios to pick an image by name (writes the
one-shot `<state_dir>/next/<mac>` file); counting menu keys breaks when
entries are greyed out.

### Slice 3: Linux live over NBD (2026-12-03)

The hook (`rdinit=/bootyard/init`) loads the distribution's own NIC and nbd
modules, runs DHCP, attaches the virtual image as `/dev/nbd0` and hands over
to the distribution's init. That init finds its medium by label or by
scanning.

| ISO | UEFI x64 + Secure Boot | BIOS |
|---|---|---|
| Ubuntu 26.04 | live desktop + installer | live desktop + installer |
| Mint 22.2 | live Cinnamon desktop | — |
| Manjaro 25.0.3 | unsigned (needs Secure Boot off) | live desktop ("Welcome to Manjaro") |
| SystemRescue 13.03 | unsigned (needs Secure Boot off) | root shell (autologin) |
| Kali 2026.1 installer | unsigned | installer starts, then needs its CD: not yet (the d-i initrd has no NIC/nbd modules) |

Fixes found on the way:
- appended archives must start 4-byte aligned (initrds are zero-padded to 512);
- syslinux resolves relative paths against a working directory that `CONFIG` can move, so relative paths are tried against every parent folder;
- QEMU's iPXE ROM is upgraded to the pinned iPXE first.

### Slice 4: Windows (2026-12-03)

Windows 11 IoT Enterprise LTSC 2024, UEFI + Secure Boot (VM 950, e1000e,
vTPM, 64 GB SATA disk):
- **Boot:** signed wimboot loads BCD, boot.sdi and boot.wim from the ISO's UDF extents. `yard-agent` (no console) maps bootyard's read-only SMB 3.1.1 share (signing required), attaches the ISO as a virtual DVD (D:) and runs Setup from it.
- **Unattended install:** with `[windows] unattend = ...`, Setup ran with no questions (disk wiped, image index 1) and installed to the disk. After the reboot it reached Windows OOBE; the test answer file has no region settings.
- **Quick re-PXE after a reset:** found a stale-connection problem (WinPE reuses its first source port). Fixed with SMB TCP keep-alive (10 s) plus a 5-minute agent retry; two boots back to back both reached Setup.
- **Test VMs:** "Boot from local disk" (`exit`) needs the disk in the VM's firmware boot order (`qm set 950 --boot "order=net0;sata0"`), as on real PCs.

Not yet tested: Windows on BIOS, the `bypass_win11` option, WinPE-based
rescue ISOs (Hiren's etc.).
