#!/bin/sh
# Kiln was renamed Hod on 2026-12-02 (tools/rename-hod.py). A branch made
# before then must run the script on itself before rebasing; this fails if
# it didn't. The gitleaks files name paths and passwords in old commits.
# Delete this and the script once no such branch is left.
set -eu
cd "$(dirname "$0")/.."
if git rev-parse --git-dir >/dev/null 2>&1; then
    found=$(git grep -l -i kiln -- . ':!tools/rename-hod.py' ':!.hod/no-old-name.sh' \
        ':!.gitleaks.toml' ':!.gitleaksignore' || true)
else
    # A pipeline checkout may have no .git: search the tree, skipping
    # build output and installed packages.
    found=$(grep -rli kiln . --exclude-dir=.git --exclude-dir=target \
        --exclude-dir=node_modules --exclude-dir=.dev --exclude-dir=rust \
        --exclude=rename-hod.py --exclude=no-old-name.sh \
        --exclude=.gitleaks.toml --exclude=.gitleaksignore || true)
fi
if [ -n "$found" ]; then
    echo "$found"
    echo "these files still say kiln: run python3 -I tools/rename-hod.py"
    exit 1
fi
