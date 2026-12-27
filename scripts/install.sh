#!/usr/bin/env bash
# Install den-den-mushi from GitHub Releases (Linux, x86_64).
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/5kyguy/den-den-mushi/main/scripts/install.sh | bash
#   DDM_VERSION=v0.1.0 bash scripts/install.sh
#   curl -fsSL ... | bash -s -- --uninstall
#
# Environment:
#   DDM_VERSION     Release tag (e.g. v0.1.0) or "latest" (default)
#   DDM_BIN_DIR     Binary directory (default: ~/.local/bin)
#   DDM_UNIT_DIR    systemd user unit directory (default: ~/.config/systemd/user)
#   DDM_DESKTOP_DIR .desktop menu entry directory (default: ~/.local/share/applications)
#   DDM_ICON_DIR    hicolor icon theme directory (default: ~/.local/share/icons/hicolor)
#
# The script downloads the release tarball, verifies it against the release
# SHA256SUMS, installs the binary, the user unit, the menu entry, and its
# icons, and restarts the daemon if it was running. It never installs the
# D-Bus activation service — see the README. Uninstall keeps the history,
# rules, and config. A leftover SVG icon from v0.2.0 is removed on install
# and on uninstall.

set -euo pipefail

REPO="5kyguy/den-den-mushi"
BIN_DIR="${DDM_BIN_DIR:-${HOME}/.local/bin}"
UNIT_DIR="${DDM_UNIT_DIR:-${HOME}/.config/systemd/user}"
UNIT="den-den-mushi.service"
DESKTOP_DIR="${DDM_DESKTOP_DIR:-${HOME}/.local/share/applications}"
ICON_THEME="${DDM_ICON_DIR:-${HOME}/.local/share/icons/hicolor}"
DESKTOP="den-den-mushi.desktop"
ICON_NAME="den-den-mushi.png"
LEGACY_SVG="${HOME}/.local/share/icons/hicolor/scalable/apps/den-den-mushi.svg"
work=""
trap 'if [ -n "$work" ]; then rm -rf "$work"; fi' EXIT

err() {
  echo "den-den-mushi install: $*" >&2
  exit 1
}

need_cmd() {
  command -v "$1" >/dev/null 2>&1 || err "missing required command: $1"
}

api_get() {
  curl -fsSL \
    -H "Accept: application/vnd.github+json" \
    -H "X-GitHub-Api-Version: 2022-11-28" \
    "https://api.github.com/$1"
}

resolve_release_tag() {
  local version="${DDM_VERSION:-latest}"
  if [ "$version" = "latest" ]; then
    api_get "repos/${REPO}/releases/latest" | jq -r .tag_name
  else
    case "$version" in
      v*) echo "$version" ;;
      *) echo "v${version}" ;;
    esac
  fi
}

find_asset_url() {
  local tag="$1"
  api_get "repos/${REPO}/releases/tags/${tag}" \
    | jq -r '
        .assets[]
        | select(.name | test("^den-den-mushi-.*-x86_64-linux\\.tar\\.gz$"))
        | .browser_download_url
      ' \
    | head -n 1
}

verify_checksum() {
  local tarball_path="$1"
  local filename="$2"
  local tag="$3"
  local sums_url="https://github.com/${REPO}/releases/download/${tag}/SHA256SUMS"
  local sums_path="$4"
  local expected actual

  curl -fsSL "$sums_url" -o "$sums_path" \
    || err "SHA256SUMS not found for ${tag}"

  expected="$(awk -v file="$filename" '$2 == file { print $1; exit }' "$sums_path")"
  [ -n "$expected" ] || err "no checksum entry for ${filename} in SHA256SUMS"

  actual="$(sha256sum "$tarball_path" | awk '{ print $1 }')"
  [ "$actual" = "$expected" ] || err "checksum verification failed"
}

unit_ctl() {
  # systemctl steps warn instead of failing, so the script also works while
  # preparing a home directory without a running session manager.
  systemctl --user "$@" 2>/dev/null || echo "den-den-mushi install: systemctl --user $1 failed (no session manager?)" >&2
}

refresh_caches() {
  # The desktop database and icon cache are conveniences: a missing tool
  # or an unwritable cache warns instead of failing, the same tolerance
  # unit_ctl has. GTK falls back to the files themselves without them.
  if command -v update-desktop-database >/dev/null 2>&1; then
    update-desktop-database "$DESKTOP_DIR" 2>/dev/null \
      || echo "den-den-mushi install: update-desktop-database failed (ignored)" >&2
  fi
  if command -v gtk-update-icon-cache >/dev/null 2>&1; then
    gtk-update-icon-cache "$ICON_THEME" 2>/dev/null \
      || echo "den-den-mushi install: gtk-update-icon-cache failed (ignored)" >&2
  fi
}

# v0.2.0 shipped a scalable SVG. Drop it so the PNG sizes win the lookup.
remove_legacy_icon() {
  rm -f "$LEGACY_SVG"
}

install_icons() {
  local stage="$1"
  local size src
  for size in 16 48 128; do
    src="${stage}/packaging/icons/den-den-mushi-${size}.png"
    mkdir -p "${ICON_THEME}/${size}x${size}/apps"
    install -m 644 "$src" "${ICON_THEME}/${size}x${size}/apps/${ICON_NAME}"
  done
}

remove_icons() {
  local size
  for size in 16 48 128; do
    rm -f "${ICON_THEME}/${size}x${size}/apps/${ICON_NAME}"
  done
  remove_legacy_icon
}

uninstall() {
  echo "Removing den-den-mushi..."
  if systemctl --user is-active --quiet "$UNIT" 2>/dev/null; then
    unit_ctl stop "$UNIT"
  fi
  if systemctl --user is-enabled --quiet "$UNIT" 2>/dev/null; then
    unit_ctl disable "$UNIT"
  fi
  rm -f "${BIN_DIR}/den-den-mushi" "${UNIT_DIR}/${UNIT}" "${DESKTOP_DIR}/${DESKTOP}"
  remove_icons
  refresh_caches
  unit_ctl daemon-reload
  echo "Removed ${BIN_DIR}/den-den-mushi, ${UNIT_DIR}/${UNIT}, the menu entry, and the icons."
  echo "Kept config, rules, history, and do-not-disturb state:"
  echo "  ${XDG_CONFIG_HOME:-${HOME}/.config}/den-den-mushi/"
  echo "  ${XDG_STATE_HOME:-${HOME}/.local/state}/den-den-mushi/"
}

install_release() {
  local tag asset_url filename tarball_dir
  work="$(mktemp -d)"

  tag="$(resolve_release_tag)"
  [ -n "$tag" ] || err "could not resolve the latest release tag"
  asset_url="$(find_asset_url "$tag")"
  [ -n "$asset_url" ] || err "no Linux tarball found for ${tag}; check https://github.com/${REPO}/releases"
  filename="${asset_url##*/}"
  tarball_dir="${filename%-x86_64-linux.tar.gz}"

  echo "Downloading den-den-mushi ${tag}..."
  curl -fsSL "$asset_url" -o "${work}/${filename}"

  echo "Verifying checksum..."
  verify_checksum "${work}/${filename}" "$filename" "$tag" "${work}/SHA256SUMS"

  tar -C "$work" -xzf "${work}/${filename}"
  [ -d "${work}/${tarball_dir}" ] || err "unexpected tarball layout: ${tarball_dir} not found"

  local was_active=0
  if systemctl --user is-active --quiet "$UNIT" 2>/dev/null; then
    was_active=1
  fi

  mkdir -p "$BIN_DIR" "$UNIT_DIR"
  install -m 755 "${work}/${tarball_dir}/den-den-mushi" "${BIN_DIR}/den-den-mushi"
  sed "s|%h/.local/bin/den-den-mushi|${BIN_DIR}/den-den-mushi|" \
    "${work}/${tarball_dir}/contrib/systemd/${UNIT}" > "${UNIT_DIR}/${UNIT}"

  # The menu entry and its icons. Tarballs before this layout do not carry
  # them; a pinned old version installs the rest and skips the entry.
  if [ -f "${work}/${tarball_dir}/packaging/${DESKTOP}" ] \
    && [ -f "${work}/${tarball_dir}/packaging/icons/den-den-mushi-16.png" ] \
    && [ -f "${work}/${tarball_dir}/packaging/icons/den-den-mushi-48.png" ] \
    && [ -f "${work}/${tarball_dir}/packaging/icons/den-den-mushi-128.png" ]; then
    mkdir -p "$DESKTOP_DIR"
    # The entry's Exec and TryExec are rewritten to the absolute binary
    # path, the same rewrite the unit gets: a launcher started at login
    # can carry a PATH without BIN_DIR, and a PATH-relative entry then
    # never spawns.
    sed -e "s|^Exec=.*|Exec=${BIN_DIR}/den-den-mushi panel|" \
        -e "s|^TryExec=.*|TryExec=${BIN_DIR}/den-den-mushi|" \
        "${work}/${tarball_dir}/packaging/${DESKTOP}" > "${DESKTOP_DIR}/${DESKTOP}"
    chmod 644 "${DESKTOP_DIR}/${DESKTOP}"
    install_icons "${work}/${tarball_dir}"
    echo "Menu entry: ${DESKTOP_DIR}/${DESKTOP}"
  else
    echo "den-den-mushi install: ${tag} has no menu entry; skipping it." >&2
  fi
  remove_legacy_icon
  refresh_caches
  unit_ctl daemon-reload

  if [ "$was_active" = "1" ]; then
    unit_ctl restart "$UNIT"
    echo "Restarted ${UNIT}."
  fi

  if ! grep -qF -- ":${BIN_DIR}:" <<<":${PATH}:"; then
    echo
    echo "Add ${BIN_DIR} to your PATH, for example:"
    echo "  export PATH=\"${BIN_DIR}:\$PATH\""
  fi

  echo
  echo "den-den-mushi ${tag} installed."
  if [ "$was_active" = "0" ]; then
    echo "Start with: systemctl --user enable --now ${UNIT}"
  fi
  echo "D-Bus activation is not installed; the README explains when to add it."
  echo "Uninstall with: curl -fsSL https://raw.githubusercontent.com/${REPO}/main/scripts/install.sh | bash -s -- --uninstall"
}

main() {
  [ "$(uname -s)" = "Linux" ] || err "den-den-mushi installs on Linux only."
  case "$(uname -m)" in
    x86_64 | amd64) ;;
    *) err "unsupported architecture: $(uname -m) (x86_64 only)" ;;
  esac

  if [ "${1:-}" = "--uninstall" ]; then
    uninstall
    return
  fi
  [ "$#" -eq 0 ] || err "unknown argument: $1 (only --uninstall is supported)"

  need_cmd curl
  need_cmd jq
  need_cmd tar
  need_cmd sha256sum
  install_release
}

main "$@"
