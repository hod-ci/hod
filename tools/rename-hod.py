#!/usr/bin/env python3
"""Rename Kiln to Hod across the tracked tree.

Deterministic and re-runnable: a branch made before the rename runs this on
itself (`python3 -I tools/rename-hod.py`), commits, then rebases onto main.
Standard library only. Afterwards regenerate the generated files
(`just gen`, `just openapi`, `just ui-types`, `.sqlx/`) and run
`.hod/no-old-name.sh`.

Paths and contents get the same rules: a few exact strings first, then
KILN -> HOD, Kiln -> Hod, kiln -> hod.
"""

import os
import subprocess
import sys

# Exact strings, longest first, before the plain case rules.
EXACT = [
    ("ghcr.io/itayporezky/kiln/components/", "registry.hod.sh/c/"),
    ("ghcr.io/itayporezky/kiln/components", "ghcr.io/hod-ci/components"),
    ("itayporezky/kiln", "hod-ci/hod"),
    ("KilnMark", "Mark"),
    ("dev.kiln.", "sh.hod."),
    ("application/vnd.kiln.", "application/vnd.hod."),
]
CASES = [("KILN", "HOD"), ("Kiln", "Hod"), ("kiln", "hod")]

# Never rewritten: this script and the guard that allows it.
SKIP = {"tools/rename-hod.py", ".hod/no-old-name.sh"}
# Regenerated afterwards; rewriting their bytes would corrupt them
# (`.sqlx/` file names are hashes of the query text, descriptors are
# length-prefixed protobuf).
REGENERATED_PREFIXES = (".sqlx/",)
REGENERATED = {"crates/kiln-proto/descriptors.binpb", "crates/hod-proto/descriptors.binpb"}


def rename(s: str) -> str:
    for old, new in EXACT:
        s = s.replace(old, new)
    for old, new in CASES:
        s = s.replace(old, new)
    return s


def rename_bytes(b: bytes) -> bytes:
    for old, new in EXACT + CASES:
        b = b.replace(old.encode(), new.encode())
    return b


def main() -> int:
    root = subprocess.run(
        ["git", "rev-parse", "--show-toplevel"], check=True, capture_output=True, text=True
    ).stdout.strip()
    os.chdir(root)
    files = subprocess.run(
        ["git", "ls-files", "-z"], check=True, capture_output=True
    ).stdout.decode().split("\0")
    touched: list[str] = []
    moved = rewritten = 0
    for path in filter(None, files):
        if path in SKIP or not os.path.isfile(path) or os.path.islink(path):
            continue
        regenerated = path in REGENERATED or path.startswith(REGENERATED_PREFIXES)
        new_path = rename(path)
        with open(path, "rb") as f:
            data = f.read()
        new_data = data if regenerated else rename_bytes(data)
        if new_path == path and new_data == data:
            continue
        if new_data != data:
            with open(path, "wb") as f:
                f.write(new_data)
            rewritten += 1
        if new_path != path:
            if os.path.exists(new_path):
                print(f"refusing to overwrite {new_path} (from {path})", file=sys.stderr)
                return 1
            os.makedirs(os.path.dirname(new_path) or ".", exist_ok=True)
            os.rename(path, new_path)
            moved += 1
            touched.append(new_path)
            # Drop directories the move left empty.
            d = os.path.dirname(path)
            while d and not os.listdir(d):
                os.rmdir(d)
                d = os.path.dirname(d)
        touched.append(path)
    for i in range(0, len(touched), 200):
        subprocess.run(["git", "add", "-A", "--", *touched[i : i + 200]], check=True)
    print(f"moved {moved} paths, rewrote {rewritten} files")

    left = subprocess.run(
        ["git", "grep", "-I", "-l", "-i", "kiln", "--", "."]
        + [f":!{p}" for p in sorted(SKIP)]
        + [":!.sqlx/", ":!crates/hod-proto/descriptors.binpb"],
        capture_output=True,
        text=True,
    ).stdout
    if left:
        print("still mentions kiln:\n" + left, file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
