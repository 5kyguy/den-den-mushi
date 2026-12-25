#!/usr/bin/env bash
# Publish packaging/PKGBUILD and .SRCINFO to the AUR as den-den-mushi.
#
#   scripts/aur-publish.sh
#
# Requires an AUR account whose SSH key is registered:
#   https://aur.archlinux.org/register/  then  My Account -> SSH PubKeys

set -euo pipefail
cd "$(dirname "$0")/.."

fail() { echo "aur-publish: $*" >&2; exit 1; }

PKGNAME=den-den-mushi
VERSION="$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -1)"
[ -n "$VERSION" ] || fail "could not read the version from Cargo.toml"
[ -f packaging/.SRCINFO ] || fail "packaging/.SRCINFO is missing (run: makepkg --printsrcinfo > packaging/.SRCINFO)"

PKGVER="$(sed -n 's/^pkgver=\(.*\)$/\1/p' packaging/PKGBUILD | head -1)"
PKGREL="$(sed -n 's/^pkgrel=\(.*\)$/\1/p' packaging/PKGBUILD | head -1)"
SRCINFO_VER="$(sed -n 's/^[[:space:]]*pkgver = \(.*\)$/\1/p' packaging/.SRCINFO | head -1)"
SRCINFO_REL="$(sed -n 's/^[[:space:]]*pkgrel = \(.*\)$/\1/p' packaging/.SRCINFO | head -1)"

[ -n "$PKGVER" ] || fail "could not read pkgver from packaging/PKGBUILD"
[ -n "$PKGREL" ] || fail "could not read pkgrel from packaging/PKGBUILD"
[ "$PKGVER" = "$VERSION" ] || fail "packaging/PKGBUILD pkgver $PKGVER does not match Cargo.toml $VERSION"
[ "$SRCINFO_VER" = "$VERSION" ] || fail "packaging/.SRCINFO pkgver $SRCINFO_VER does not match Cargo.toml $VERSION"
[ "$SRCINFO_REL" = "$PKGREL" ] || fail "packaging/.SRCINFO pkgrel $SRCINFO_REL does not match packaging/PKGBUILD pkgrel $PKGREL"
git rev-parse -q --verify "refs/tags/v$VERSION" >/dev/null || fail "git tag v$VERSION is missing"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT

echo "aur-publish: cloning aur.archlinux.org/$PKGNAME"
git clone --quiet "ssh://aur@aur.archlinux.org/${PKGNAME}.git" "$WORK/$PKGNAME"

cp packaging/PKGBUILD packaging/.SRCINFO "$WORK/$PKGNAME/"
git -C "$WORK/$PKGNAME" add PKGBUILD .SRCINFO
git -C "$WORK/$PKGNAME" commit --quiet -m "v$VERSION-$PKGREL"

echo "aur-publish: pushing"
git -C "$WORK/$PKGNAME" push --quiet

echo "aur-publish: $PKGNAME $VERSION on the AUR"
echo "aur-publish: https://aur.archlinux.org/packages/$PKGNAME"
