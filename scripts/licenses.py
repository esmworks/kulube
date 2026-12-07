#!/usr/bin/env python3
"""Writes the licenses of every crate built into kulube and its agent, for the release archive.

Usage: scripts/licenses.py OUTPUT [TARGET...]

The targets are the program's and the agent's (by default the macOS program and the arm64 agent).

Each license text a crate carries (LICENSE*, LICENCE*, COPYING*, NOTICE*, UNLICENSE) is written once, after the
list of crates that carry it. A crate published without a text takes the one kept in scripts/licenses/ under its
repository's name, copied from that repository. Failing that, a crate offered under the Apache License 2.0 is taken
under it; its text is kulube's own LICENSE, which the archive carries. Any other crate without a text is an
error, since shipping its code without one would break its license.
"""

import hashlib
import json
import pathlib
import subprocess
import sys

DEFAULT_TARGETS = ["aarch64-apple-darwin", "aarch64-unknown-linux-musl"]
NAMES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE")
KEPT = pathlib.Path(__file__).parent / "licenses"


def shipped(target):
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--filter-platform", target],
        check=True, capture_output=True, text=True,
    ).stdout
    meta = json.loads(out)
    nodes = {n["id"]: n for n in meta["resolve"]["nodes"]}
    packages = {p["id"]: p for p in meta["packages"]}
    seen, stack = set(), list(meta["workspace_members"])
    while stack:
        current = stack.pop()
        if current in seen:
            continue
        seen.add(current)
        for dep in nodes[current]["deps"]:
            if any(kind["kind"] is None for kind in dep["dep_kinds"]):
                stack.append(dep["pkg"])
    return [packages[i] for i in seen if packages[i]["source"] is not None]


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    crates = {}
    for target in sys.argv[2:] or DEFAULT_TARGETS:
        for package in shipped(target):
            crates[(package["name"], package["version"])] = package
    texts, carriers, missing, apache = {}, {}, [], []
    for key in sorted(crates):
        package = crates[key]
        folder = pathlib.Path(package["manifest_path"]).parent
        files = sorted(f for f in folder.iterdir() if f.is_file() and f.name.upper().startswith(NAMES))
        kept = KEPT / f"{(package.get('repository') or '').rstrip('/').rsplit('/', 1)[-1]}.txt"
        if not files and kept.is_file():
            files = [kept]
        if not files:
            options = [part.strip(" ()") for part in package["license"].replace("/", " OR ").split(" OR ")]
            if "Apache-2.0" in options:
                apache.append(f"{key[0]} {key[1]} ({package['license']})")
            else:
                missing.append(f"{key[0]} {key[1]}")
            continue
        for file in files:
            text = file.read_text(errors="replace").strip()
            digest = hashlib.sha256(text.encode()).hexdigest()
            texts[digest] = text
            carriers.setdefault(digest, []).append(f"{key[0]} {key[1]} ({package['license']}), {file.name}")
    if missing:
        sys.exit("no license text in: " + ", ".join(missing))
    parts = ["Third-party software in kulube and its agent\n", "=" * 44 + "\n\n"]
    if apache:
        parts.append(
            "\n".join(apache)
            + "\n\nUsed under the Apache License 2.0; its text is the LICENSE file beside this one.\n\n"
            + "-" * 80 + "\n\n"
        )
    for digest, text in sorted(texts.items(), key=lambda item: carriers[item[0]][0]):
        parts.append("\n".join(carriers[digest]) + "\n\n" + text + "\n\n" + "-" * 80 + "\n\n")
    pathlib.Path(sys.argv[1]).write_text("".join(parts))
    print(f"{len(crates)} crates, {len(texts)} license texts, {len(apache)} under kulube's Apache-2.0 text")


main()
