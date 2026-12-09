#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2026 Gianluca Boiano
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Build soulfind at the commit soulseek-rs's CI pins, and print the binary's path.
#
#   scripts/build-soulfind.sh [DEST_DIR]
#
# DEST_DIR defaults to $SOULFIND_DIR, then to target/soulfind. Needs a D
# toolchain (`ldc2` and `dub` on PATH) and the SQLite development library.
set -euo pipefail

# The soulfind commit the suites are known to pass against (the same pin as
# michel/soulseek-rs's .github/workflows/ci.yml). Move it on purpose, in a pull
# request of its own.
SOULFIND_REV="${SOULFIND_REV:-27b577dc131025708b2fdc31acc214f70e50f9b6}"

root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
dest="$(realpath -m "${1:-${SOULFIND_DIR:-$root/target/soulfind}}")"
# Absolute, because the tests run from their crate's directory.
bin="$dest/bin/soulfind"

# One marker per revision: a rebuilt pin is a different file, not a stale one.
if [[ -x "$bin" && "$(cat "$dest/.rev" 2>/dev/null || true)" == "$SOULFIND_REV" ]]; then
    echo "$bin"
    exit 0
fi

rm -rf "$dest"
mkdir -p "$dest"
{
    git init --quiet "$dest"
    git -C "$dest" fetch --quiet --depth 1 https://github.com/soulfind-dev/soulfind.git "$SOULFIND_REV"
    git -C "$dest" checkout --quiet FETCH_HEAD
    dub build :server --root "$dest"
} >&2
test -x "$bin"
echo "$SOULFIND_REV" >"$dest/.rev"
echo "$bin"
