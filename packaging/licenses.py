#!/usr/bin/env python3
"""Prints the licenses of everything that is built into the program. They ask to be passed on with it."""
import json, os, platform, subprocess, sys

target = f"{platform.machine()}-unknown-linux-gnu"
meta = json.loads(subprocess.check_output(["cargo", "metadata", "--format-version", "1", "--locked", "--filter-platform", target]))
packages = {p["id"]: p for p in meta["packages"]}
needs = {n["id"]: [d["pkg"] for d in n["deps"] if any(k["kind"] is None for k in d["dep_kinds"])] for n in meta["resolve"]["nodes"]}
found, todo = set(), [i for i, p in packages.items() if p["name"] == "my-ftp"]
while todo:
    i = todo.pop()
    if i not in found:
        found.add(i)
        todo += needs[i]

def license_files(package):
    folder = os.path.dirname(package["manifest_path"])
    for name in sorted(os.listdir(folder)):
        path = os.path.join(folder, name)
        if name.upper().startswith(("LICEN", "COPYING", "COPYRIGHT", "NOTICE")) and os.path.isfile(path):
            yield open(path, encoding="utf-8", errors="replace").read().strip()


used = sorted((packages[i] for i in found if packages[i]["source"]), key=lambda p: (p["name"], p["version"]))
own = {p["id"]: list(license_files(p)) for p in used}
apache = next(t for texts in own.values() for t in texts if "Apache License" in t[:200] and "END OF TERMS AND CONDITIONS" in t)
texts = {}
print("My FTP contains the following software of other people.\n")
for p in used:
    print(f"{p['name']} {p['version']}: {p['license']}, {p['repository'] or 'https://crates.io/crates/' + p['name']}")
    found_texts = own[p["id"]]
    if not found_texts:
        # Some packages forget the file. Their main package has it, or the license is a standard text.
        same = [q for q in used if own[q["id"]] and q["license"] == p["license"] and p["name"].startswith(q["name"] + "-")]
        found_texts = own[same[0]["id"]] if same else [apache] if "Apache-2.0" in p["license"] else []
    if not found_texts:
        sys.exit(f"No license text for {p['name']}")
    for text in found_texts:
        texts.setdefault(" ".join(text.split()), (text, []))[1].append(f"{p['name']} {p['version']}")
for text, names in texts.values():
    print(f"\n{'=' * 78}\n{', '.join(names)}\n{'=' * 78}\n\n{text}")
