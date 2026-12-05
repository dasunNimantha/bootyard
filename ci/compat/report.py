#!/usr/bin/env python3
"""Turns the per-ISO JSON results into a Markdown table.

    report.py RESULTS_DIR > compatibility.md
"""
import json
import pathlib
import sys

rows = []
for p in sorted(pathlib.Path(sys.argv[1]).glob("**/*.json")):
    try:
        rows.append(json.loads(p.read_text()))
    except ValueError:
        continue
rows.sort(key=lambda r: (not r.get("ok", False), r.get("name", r.get("id", ""))))

ok = sum(1 for r in rows if r.get("ok"))
print(f"## ISO compatibility: {ok} of {len(rows)} images pass the fast check\n")
print("The fast check reads the first part of each ISO and checks that bootyard "
      "recognises it, finds its boot loaders, initrds and kernel command lines, "
      "and can build its network boot image. It does not boot the image.\n")
print("| Image | Result | Type | BIOS | UEFI | Secure Boot | initrds | Kernel lines patched | Notes |")
print("|---|---|---|---|---|---|---|---|---|")


def file_name(r):
    return r.get("image") or (r.get("url") or "").rsplit("/", 1)[-1]


for r in rows:
    name = r.get("name", r.get("id", "?"))
    fam = r.get("family")
    kind = (r.get("kind") or "").capitalize()
    kind = f"{kind} ({fam})" if kind and fam and fam != "unknown" else kind or "-"
    efi = r.get("efi") or []
    unsigned = r.get("efi_unsigned") or []
    sb = "-" if not efi else ("works" if not unsigned else "turn off")
    notes = "; ".join(r.get("problems") or []) or file_name(r)
    print("| {} | {} | {} | {} | {} | {} | {} | {} | {} |".format(
        name,
        "pass" if r.get("ok") else "**FAIL**",
        kind,
        "yes" if r.get("bios") else "no",
        ", ".join(efi) if efi else "no",
        sb,
        r.get("initrds", "-"),
        r.get("patched_configs", "-"),
        notes.replace("|", "/"),
    ))
