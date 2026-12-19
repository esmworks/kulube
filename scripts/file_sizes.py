#!/usr/bin/env python3
"""Holds the project's rule that a file passing about 1000 lines of code gets no new work (CLAUDE.md).

A file's code is its lines before its test module (`#[cfg(test)]` over a `mod` in Rust). The files already past
the limit are listed in scripts/file_sizes.txt with their size; such a file may shrink but not grow, and no other file
may pass the limit. `--update` writes the list again from the files as they are now, for after a file was split or
shrank; it never lets a listed file grow. With no list, `--update` starts one from the files as they are.
"""

import os
import sys

LIMIT = 1000
ROOT = os.path.normpath(os.path.join(os.path.dirname(os.path.abspath(__file__)), ".."))
LIST = os.path.join(ROOT, "scripts", "file_sizes.txt")
WHERE = ["crates", "apps"]
KINDS = (".rs",)
# Written by tools or kept as they came from elsewhere, not by hand.
SKIP_DIRS = {"target", "vendor", "node_modules", "dist"}
SKIP_FILES = set()


def code_lines(path):
    with open(path, encoding="utf-8", errors="replace") as f:
        lines = f.readlines()
    # The tests are the module under `#[cfg(test)]`; that line over a `use` or a helper is code's.
    for i, line in enumerate(lines):
        if line.startswith("#[cfg(test)]") and i + 1 < len(lines) and lines[i + 1].lstrip().startswith(("mod ", "pub mod ", "pub(crate) mod ")):
            return i
    return len(lines)


def sizes():
    out = {}
    for top in WHERE:
        for folder, dirs, files in os.walk(os.path.join(ROOT, top)):
            dirs[:] = sorted(d for d in dirs if d not in SKIP_DIRS and not d.startswith("."))
            for name in files:
                if not name.endswith(KINDS):
                    continue
                path = os.path.join(folder, name)
                rel = os.path.relpath(path, ROOT).replace(os.sep, "/")
                # A file of tests is all tests.
                if rel not in SKIP_FILES and "/tests/" not in rel and "/Tests/" not in rel:
                    out[rel] = code_lines(path)
    return out


def listed():
    known = {}
    if os.path.exists(LIST):
        with open(LIST, encoding="utf-8") as f:
            for line in f:
                line = line.strip()
                if line and not line.startswith("#"):
                    path, size = line.rsplit(" ", 1)
                    known[path] = int(size)
    return known


def write(known):
    with open(LIST, "w", encoding="utf-8") as f:
        f.write("# Files past the limit of scripts/file_sizes.py, with their lines of code; each may shrink, not grow.\n")
        for path in sorted(known):
            f.write(f"{path} {known[path]}\n")


def main():
    now = sizes()
    known = listed()
    grew = []
    for path, size in sorted(now.items()):
        if size <= LIMIT:
            continue
        if path not in known:
            grew.append(f"{path}: {size} lines of code, past {LIMIT}; put new work in a module of its own")
        elif size > known[path]:
            grew.append(f"{path}: {size} lines of code, up from {known[path]}; it is past {LIMIT}, so new work goes in a module of its own")
    if "--update" in sys.argv:
        # With no list yet, the files as they are start it.
        if grew and known:
            print("\n".join(grew))
            print("The list is not written while a file grew.")
            return 1
        write({p: s for p, s in now.items() if s > LIMIT})
        print(f"wrote {os.path.relpath(LIST, ROOT)}")
        return 0
    if grew:
        print("\n".join(grew))
        return 1
    smaller = [p for p, s in known.items() if now.get(p, 0) < s]
    if smaller:
        print(f"{len(smaller)} listed files shrank; `python3 scripts/file_sizes.py --update` keeps them there.")
    return 0


if __name__ == "__main__":
    sys.exit(main())
