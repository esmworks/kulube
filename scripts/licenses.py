#!/usr/bin/env python3
"""Writes the licenses of every crate built into kulube, its agent and its desktop app, for what is shipped.

Usage: scripts/licenses.py OUTPUT [TARGET...] [--in FOLDER TARGET...]...

The targets are the program's and the agent's (by default the macOS program and the arm64 agent). The desktop app is
a workspace of its own: `--in apps/desktop aarch64-apple-darwin` adds the crates built into it for that target.

Each license text a crate carries (LICENSE*, LICENCE*, COPYING*, NOTICE*, UNLICENSE) is written once, after the list
of crates that carry it. A crate published without a text takes the one at the root of the git repository it is
taken from, or the one kept in scripts/licenses/ under its repository's name, copied from that repository. Failing
that, a crate offered under the Apache License 2.0 is taken under it. The Apache License's text is always written,
kept in scripts/apache-license-2.0.txt, since kulube's own license is MIT and the kernel configuration that ships
with it began under Apache 2.0 (see NOTICE). Any other crate without a text is an error, since shipping its code
without one would break its license.
"""

import hashlib
import json
import pathlib
import subprocess
import sys

DEFAULT_TARGETS = ["aarch64-apple-darwin", "aarch64-unknown-linux-musl"]
NAMES = ("LICENSE", "LICENCE", "COPYING", "NOTICE", "UNLICENSE")
KEPT = pathlib.Path(__file__).parent / "licenses"
APACHE = pathlib.Path(__file__).parent / "apache-license-2.0.txt"


def shipped(target, folder=None):
    out = subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--filter-platform", target],
        check=True, capture_output=True, text=True, cwd=folder,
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


def texts_in(folder):
    return sorted(f for f in folder.iterdir() if f.is_file() and f.name.upper().startswith(NAMES))


def main():
    if len(sys.argv) < 2:
        sys.exit(__doc__)
    crates = {}
    builds, folder, args = [], None, sys.argv[2:]
    while args:
        if args[0] == "--in" and len(args) > 1:
            folder, args = args[1], args[2:]
            continue
        builds.append((args[0], folder))
        args = args[1:]
    if not any(folder is None for _, folder in builds):
        builds = [(target, None) for target in DEFAULT_TARGETS] + builds
    for target, folder in dict.fromkeys(builds):
        for package in shipped(target, folder):
            crates[(package["name"], package["version"])] = package
    texts, carriers, missing, apache = {}, {}, [], []
    for key in sorted(crates):
        package = crates[key]
        folder = pathlib.Path(package["manifest_path"]).parent
        files = texts_in(folder)
        # A crate taken from a git repository's workspace keeps its license at the repository's root.
        if not files and package["source"].startswith("git+"):
            for parent in folder.parents:
                files = texts_in(parent)
                if files or (parent / ".git").exists() or parent.name.startswith(".") or parent == parent.parent:
                    break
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
    parts = ["Third-party software shipped with kulube\n", "=" * 39 + "\n\n"]
    # The kernel configuration began under Apache 2.0 (NOTICE), so its text goes in even when no crate needs it.
    parts.append(
        "\n".join(["kulube-kernel.config (see NOTICE)"] + apache)
        + "\n\nUsed under the Apache License 2.0:\n\n"
        + APACHE.read_text().strip()
        + "\n\n" + "-" * 80 + "\n\n"
    )
    for digest, text in sorted(texts.items(), key=lambda item: carriers[item[0]][0]):
        parts.append("\n".join(carriers[digest]) + "\n\n" + text + "\n\n" + "-" * 80 + "\n\n")
    pathlib.Path(sys.argv[1]).write_text("".join(parts))
    print(f"{len(crates)} crates, {len(texts)} license texts, {len(apache)} under the Apache-2.0 text")


main()
