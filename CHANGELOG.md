# Changelog

All notable changes to **den-den-mushi** are documented here.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

GitHub Releases for each version are published from the matching section below;
see the [Releases page](https://github.com/5kyguy/den-den-mushi/releases).

## [0.4.0] - 2026-12-27

### Added

- A menu entry: `packaging/den-den-mushi.desktop` opens the notification
  panel (`den-den-mushi panel`). The icon is the 16×16 pixel mark, also
  installed at 48×48 and 128×128 under `packaging/icons/`. `install.sh`
  installs the entry and the hicolor icons (`DDM_DESKTOP_DIR`,
  `DDM_ICON_DIR`) and rewrites `Exec` and `TryExec` to the absolute
  binary path. The pacman package installs them under `/usr/share`.
  The release tarball carries both. A leftover v0.2.0 SVG icon is
  removed on install and uninstall.

### Security

- `r2-d2-exec-argv` is off by default. It runs only a program that
  `exec_allowlist` in `config.toml` names by absolute path, matched
  literally (a symlink is not widened to its target), and only on a left
  click on the card. `Invoke`, `InvokeHistory`, `den-den-mushi invoke`,
  panel clicks, and action buttons never run it. `SetSettings` cannot
  change the list. The sender controls `argv[1..]`; do not allowlist
  interpreters, shells, or URI/file openers.

### Changed

- **Breaking for bus callers:** the control interface
  (`com.skyguy.DenDenMushi` at `/com/skyguy/DenDenMushi`) moved off the
  `org.freedesktop.Notifications` bus name onto its own name,
  `com.skyguy.DenDenMushi`, held on a second connection. Callers that sent
  to `org.freedesktop.Notifications` must use the new destination. The
  freedesktop interface itself is unchanged.
- `--replace` replaces the owner of both names.
- Upgrading from v0.3.0 requires restarting the daemon
  (`den-den-mushi --replace`).
- `contrib/dbus/com.skyguy.DenDenMushi.service` pairs the optional
  activation file with the new name.
- Notification bodies keep the freedesktop markup subset. Links show as
  underlined text and are never opened. A bare `&` or `<` stays visible.
- `den-den-mushi --version` (and `-V`) prints the version.

### Fixed

- History fields are capped, the saved log is bounded, and writes happen
  off the bus thread. Icon files are read only as bounded regular files
  and decoded before the card sees them. `image-data` is size-checked and
  downscaled. History text strips terminal escapes and bidi controls.
- Cards size to their body, including `<br>`, and stop reserving empty
  lines. Cards and history rows expose accessible names. Keyboard focus
  can dismiss a card and act on a history row.
- Exec children are reaped. Do-not-disturb writes share one atomic path.
  State files are skipped when neither `HOME` nor the XDG dir is an
  absolute path. `dnd` fails when the daemon is up but unreadable.

## [0.3.0] - 2026-12-15

### Removed

- The panel's GTK settings page, the gear button that flipped to it, and
  the `ShowSettings` control-API member. Runtime settings stay on the
  bus (`Settings` / `SetSettings`); the GUI for them lives in the r2-d2
  quickshell panel instead.
- The Settings menu entry (`packaging/den-den-mushi.desktop`) and the snail
  icon that went with it (`packaging/den-den-mushi.svg`). Release tarballs
  carry no `packaging/` directory any more. Install and uninstall drop any
  leftover entry and icon from v0.2.0.

### Changed

- `den-den-mushi settings` prints the settings report (effective value
  and source per field). `settings set FIELD VALUE` and
  `settings reset FIELD` write through `SetSettings`; `--json` prints
  the report verbatim.

### Fixed

- A daemon that `--replace` takes the bus name from now exits. It used to
  keep running without the name for the rest of the session, so every
  upgrade left a second copy behind — with any cards it had on screen
  stuck in place.

## [0.2.0] - 2026-12-01

### Added

- Runtime settings core: a `$XDG_STATE_HOME/den-den-mushi/settings.json`
  overlay for the fields the daemon can change while running (the
  timeouts, `history_max`, `history_persist`, `motion`, `margin`), layered
  overlay > `config.toml` > default. `config.toml` stays read-only.
- The daemon follows edits to the overlay live, the same follow
  `theme.json` and the do-not-disturb file get: timeouts apply to
  notifications that arrive after, the history cap trims immediately and
  signals `HistoryChanged`, a persistence switch moves the file, motion
  applies to the next animation, and the margin re-anchors the stack.
  `namespace` stays read once at startup, coupled to the r2-d2 blur rule.
- Overlay writes are atomic renames with the same `0600` / `0700` modes
  as `history.json`; an empty overlay deletes the file, and an unparsable
  one is ignored.
- Control-API members for settings: `Settings()` returns the effective
  values with their sources (`default` / `config` / `override`);
  `SetSettings(json)` patches the overlay — absent field unchanged,
  `null` resets to the `config.toml` value, a value overrides; unknown
  fields and wrong types are rejected — writes the file, and applies it
  live; `SettingsChanged` is emitted when the running settings change;
  `ShowSettings()` opens the panel without toggling it.
- `den-den-mushi settings` calls `ShowSettings`, with a clear error when
  the daemon is not running.
- A settings page in the panel: the gear button in the header flips the
  panel to it, the page's back row flips back, and `ShowSettings` opens
  the panel already on it. Its rows are the DND switch, both timeouts,
  the history cap, the persistence switch, the animation switch, and the
  screen margin. Values come from `Settings` and changes go through
  `SetSettings` immediately — no Save button, like the rules editor.
  Switch rows commit on toggle, spin rows on Enter or focus-out; a row
  whose field is overridden gets a dot and a `reset` that sends a `null`
  patch; the margin row's blank value follows the gaps again.
  `SettingsChanged` refreshes the page, so the CLI, a hand edit, or
  another dashboard moves its rows live.
- A menu entry: `packaging/den-den-mushi.desktop` (Settings, running
  `den-den-mushi settings`) and a flat snail icon
  `packaging/den-den-mushi.svg` — a mini card in the default theme's
  monochrome palette, fixed because a static icon cannot follow
  `theme.json`. `install.sh` installs both (`DDM_DESKTOP_DIR`,
  `DDM_ICON_DIR`) and rebuilds the desktop database and icon cache
  warn-only; the pacman package installs them under `/usr/share`; the
  release tarball carries both.

## [0.1.1] - 2026-11-12

### Added

- Curl-driven install script for GitHub Releases (`scripts/install.sh`), with
  uninstall, version pinning, and a user-unit restart.
- Release automation: pushing a `v*` tag now builds and publishes the GitHub
  release in CI, with notes taken from the matching changelog section.

## [0.1.0] - 2026-10-30

Initial release.

### Added

- Freedesktop notification daemon for Hyprland: cards on a gtk4-layer-shell
  overlay in the top-right, in JetBrainsMono Nerd Font, colored by the r2-d2
  palette.
- Card motion: enter, exit, replace, and critically damped restack animations.
- Do-not-disturb, history, and dismiss-all controls.
- AUR packaging (`den-den-mushi`), MIT license, and release scripts.

[0.4.0]: https://github.com/5kyguy/den-den-mushi/compare/v0.3.0...v0.4.0
[0.3.0]: https://github.com/5kyguy/den-den-mushi/compare/v0.2.0...v0.3.0
[0.2.0]: https://github.com/5kyguy/den-den-mushi/compare/v0.1.1...v0.2.0
[0.1.1]: https://github.com/5kyguy/den-den-mushi/compare/v0.1.0...v0.1.1
[0.1.0]: https://github.com/5kyguy/den-den-mushi/releases/tag/v0.1.0
