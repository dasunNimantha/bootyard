# Testing

## Unit tests

`cargo test --workspace` covers DHCP parsing and replies (per mode,
architecture and relay), leases, TFTP (options, tsize probe, windowsize,
block rollover, write refusal), HTTP Range, menu generation, the catalog and
the virtual TFTP paths. Run `ci/fetch-assets.sh` first: the loaders are
embedded at build time.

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
log. Example:

    ci/pve/run.sh --deploy 951 bios-ubuntu \
      'start; wait stage="menu" 60; keys up ret; wait stage="boot" 20; sleep 45; shot'

Matrix passed on 2026-12-03 (menu reached):

| DHCP mode | UEFI x64 + Secure Boot | BIOS (iPXE ROM upgraded) |
|---|---|---|
| full | yes | yes |
| proxy (dnsmasq gives addresses) | yes | yes |
| off (dnsmasq points here) | yes | yes |

Not covered by VMs: a real BIOS PXE ROM (non-iPXE) loading
`bios/undionly.kpxe`. That needs physical hardware.
