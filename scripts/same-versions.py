#!/usr/bin/env python3
"""Checks that our projects use the same Rust and the same libraries. It only reads files.

    python3 scripts/same-versions.py <checkout> <checkout>...

It prints a table and exits 1 when a library that two of them use directly has not the same version in both,
or when a Cargo.lock has an older second version of a library that only our own crates ask for.
"""
import pathlib, re, sys, tomllib

# A library that may differ, or stay old in one Cargo.lock, and why.
ALLOWED = {}


def number(version):
    return [int(part) for part in re.findall(r"\d+", version.partition("+")[0])]


def read(root):
    """What a checkout uses directly, {name: versions}, and its old second versions, {name: "old, newest"}."""
    load = lambda path: tomllib.loads(path.read_text(encoding="utf-8"))
    manifest = load(root / "Cargo.toml")
    members = [path for glob in manifest.get("workspace", {}).get("members", []) for path in root.glob(glob)]
    ours = {load(path / "Cargo.toml").get("package", {}).get("name") for path in [root, *members]}
    packages = load(root / "Cargo.lock")["package"]
    versions, users = {}, {}
    for package in packages:
        versions.setdefault(package["name"], []).append(package["version"])
    for package in packages:
        for dependency in package.get("dependencies", []):
            # Cargo.lock writes the version only where the name alone is not clear.
            name, version = (dependency.split() + versions[dependency.split()[0]])[:2]
            users.setdefault((name, version), set()).add(package["name"])
    direct, old = {}, {}
    for (name, version), by in users.items():
        if name in ours or not by & ours:
            continue
        direct.setdefault(name, set()).add(version)
        newest = max(versions[name], key=number)
        if by <= ours and version != newest:
            old[name] = f"{version}, though {newest} is there"
    toolchain = root / "rust-toolchain.toml"
    direct["Rust"] = {load(toolchain)["toolchain"]["channel"] if toolchain.exists() else "not in rust-toolchain.toml"}
    return direct, old


if len(sys.argv) < 2:
    sys.exit(__doc__)
roots = [pathlib.Path(arg).resolve() for arg in sys.argv[1:]]
checkouts = [read(root) for root in roots]
rows = [["", *(root.name for root in roots)]]
for name in sorted({name for direct, _ in checkouts for name in direct} - ALLOWED.keys()):
    used = {frozenset(direct[name]) for direct, _ in checkouts if name in direct}
    if len(used) > 1 or any(name in old for _, old in checkouts):
        rows.append([name])
        for direct, old in checkouts:
            rows[-1].append(old.get(name) or " and ".join(sorted(direct.get(name, "-"), key=number)))
if len(rows) == 1:
    sys.exit(print("the same versions"))
widths = [max(map(len, column)) for column in zip(*rows)]
print("\n".join("  ".join(map(str.ljust, row, widths)).rstrip() for row in rows))
sys.exit(1)
