# den-den-mushi

A freedesktop notification daemon for Hyprland. Cards sit in the top-right
on a layer-shell overlay, in JetBrainsMono Nerd Font, colored by the r2-d2
palette.

The look follows the Hokum notification cards (stacked, flat, app line,
title, body, quiet action pills). This is an independent GTK program. It
does not use Hokum's code or Anomaly's Rune.

## Stack

GTK 4, [gtk4-layer-shell](https://github.com/wmww/gtk4-layer-shell), and
zbus.

Rune can host a Wayland layer-shell overlay, and Hokum is built on it.
That overlay is placed on the top or bottom edge of the primary display.
The chapter shipped with Rune still says interactive Wayland overlays are
unavailable; a later note wakes idle clicks, and that still is not a
top-right stack under a bar, inset by Hyprland's gaps, with a freedesktop
notification server. Rune would mean compiling that whole engine and then
building the shell behavior on top of it.

GTK 4 is the same CSS world as the walker and GTK templates in r2-d2. The
stylesheet in `contrib/r2-d2/` is filled by `r2-d2-theme-apply` with
`{{colors.<role>.default.hex}}`, then loaded through a `CssProvider`. zbus
owns `org.freedesktop.Notifications`, and the daemon's control interface
under its own name, `com.skyguy.DenDenMushi`. The layer namespace is
`r2-d2-notifications`, which is the namespace the Hyprland blur rule in
r2-d2 already matches.

## Releases

Install the latest release (Linux, x86_64):

```bash
curl -fsSL https://raw.githubusercontent.com/5kyguy/den-den-mushi/main/scripts/install.sh | bash
```

The script downloads the release tarball, verifies it against the release
`SHA256SUMS`, installs the binary to `~/.local/bin`, the user unit to
`~/.config/systemd/user/`, the menu entry to `~/.local/share/applications/`,
and the icons under `~/.local/share/icons/hicolor/`, and restarts the daemon
if it was running. The menu entry runs `den-den-mushi panel`. Neither the
script nor the package below installs
`contrib/dbus/org.freedesktop.Notifications.service` — D-Bus activation
would fight any other notification server claiming the name.

```bash
# start it (first install)
systemctl --user enable --now den-den-mushi.service
# update / uninstall
curl -fsSL https://raw.githubusercontent.com/5kyguy/den-den-mushi/main/scripts/install.sh | bash
curl -fsSL https://raw.githubusercontent.com/5kyguy/den-den-mushi/main/scripts/install.sh | bash -s -- --uninstall
```

Updating re-runs the installer; uninstalling keeps the history, rules, and
config. `DDM_BIN_DIR`, `DDM_UNIT_DIR`, `DDM_DESKTOP_DIR`, and `DDM_ICON_DIR`
install elsewhere. `DDM_ICON_DIR` is the hicolor theme directory. A leftover
v0.2.0 SVG icon is removed on install and uninstall.

On Arch, `packaging/` builds a pacman package instead — binary in
`/usr/bin/`, the packaged unit in `/usr/lib/systemd/user/` (not enabled by
default), the menu entry, the hicolor icons, license, and README:

```bash
git clone https://github.com/5kyguy/den-den-mushi
cd den-den-mushi/packaging && makepkg -si
```

The package will be published to the AUR as `den-den-mushi` once account
registration reopens; until then the PKGBUILD ships in the repo and as a
release asset.

Releases are tagged `vX.Y.Z`, the version from `Cargo.toml`, and carry a
prebuilt binary tarball (the binary, `contrib/`, the menu entry, the icons,
README, and LICENSE), the `PKGBUILD`, and `SHA256SUMS` on GitHub. Cutting
one: bump the version in `Cargo.toml`, add the matching `CHANGELOG.md`
section, then tag and push — CI (`.github/workflows/release.yml`) builds and
publishes the release from the changelog:

```bash
git tag vX.Y.Z && git push origin main vX.Y.Z
scripts/aur-publish.sh    # pushes packaging/PKGBUILD + .SRCINFO to the AUR
```

`aur-publish` needs an AUR account with the SSH key registered. Nothing in
this repo touches a running desktop; users update through the installer,
the package, or the manual build below.

## Build

Arch, which is what r2-d2 runs:

```bash
sudo pacman -S gtk4 gtk4-layer-shell ttf-jetbrains-mono-nerd
cargo build --release
install -Dm755 target/release/den-den-mushi ~/.local/bin/den-den-mushi
```

Rust 1.85 or newer. The font family the stylesheet asks for is
`JetBrainsMono Nerd Font`. Without that font the text still renders, and the
app glyphs do not.

Ubuntu 24.04 does not package gtk4-layer-shell. Build
[v1.1.1](https://github.com/wmww/gtk4-layer-shell/releases/tag/v1.1.1) or
newer (`-Dvapi=false` if `vapigen` is absent) and install it somewhere
`pkg-config` can see `gtk4-layer-shell-0`.

## Run

```bash
den-den-mushi
```

The process takes `org.freedesktop.Notifications` on the session bus, and
`com.skyguy.DenDenMushi` for its control interface. The r2-d2 shell's
Quickshell notification server claims that same freedesktop name. Run one
of them. `den-den-mushi --replace` asks to replace the current owner of
both names, and the replaced daemon then exits, so an upgrade leaves no
second copy behind.
`den-den-mushi --version` (or `-V`) prints the version.

```bash
notify-send -a Spotify "Now playing" "Jet Plane — local file"
notify-send -u critical -a System "Disk failing" "Back up the home volume"
notify-send -a Venmo -A pay=Pay -A decline=Decline "Gary requested \$40" "for the thing"
```

Left click runs the `default` action. Right click dismisses. The × stays
hidden until the pointer is on the card, then it dismisses too. Action
buttons invoke their own keys; they wrap onto a second row rather than
widen the card, a label past 24 characters ends in an ellipsis with the
full text in its tooltip, and a card draws at most six of them. A thin
accent line along the bottom tracks the timeout and pauses while the
pointer is on the card. Critical notifications never auto-expire, even if
the sender asked for a timeout. `replaces_id` updates the open card.

At most 8 cards are on screen at once (`MAX_CARDS` in `src/ui.rs`). A
ninth closes the oldest card with reason 1, as if it had expired; it stays
in history.

Low-battery notifications (category `device.battery`, or a "low battery"
summary) use the warning color. Critical uses danger. Low urgency steps
back: a muted edge, timeout line, and app name.

The body is the freedesktop markup subset. `<b>`, `<i>`, `<u>`, `<s>`,
`<tt>`, `<sub>`, `<sup>`, `<small>`, `<big>`, and `<span>` (color, weight,
style, underline, and strikethrough only) are kept. `<a href>` shows its
text underlined; the card does not open links. `<br>` is a line break,
`<img>` and unknown tags are dropped with their text kept, and a bare `&` or
`<` shows as itself. A card shows three body lines and a history row two,
counting explicit line breaks; the last line ends in an ellipsis when
there is more.

Screen readers get each card as a status (an alert when critical), named
by app and summary, with the body as its description. Cards do not take
keyboard focus from the app you are typing in, so the keyboard path is a
compositor binding to `den-den-mushi dismiss` and `invoke` (see Hyprland
below). Where a card does get focus (an ordinary window when layer shell
is missing), Esc or Delete dismisses it and Enter or Space runs its default
action.

### Do not disturb

```bash
den-den-mushi dnd          # toggle
den-den-mushi dnd on
den-den-mushi dnd off
den-den-mushi dnd status
den-den-mushi dnd status --json
den-den-mushi dnd --json --watch
```

`--json` prints one object per line, `{"dnd":true}` or `{"dnd":false}`.
`--watch` prints the current state, then another line each time it changes,
and exits on SIGINT or when the pipe closes. A bar follows it with
`den-den-mushi dnd --json --watch`. `--watch` on its own does not toggle.
`dnd on --json --watch` turns it on, prints that, then keeps watching.

Low and normal notifications are dropped. Critical notifications still show,
and so do toasts whose app name is `r2-d2-action`, `k2so`, or
`den-den-mushi`, matching the desktop's own action confirmations. The choice
is stored in `$XDG_STATE_HOME/den-den-mushi/dnd`.

### Dismiss and invoke

```bash
den-den-mushi dismiss       # close the newest card
den-den-mushi dismiss --all
den-den-mushi invoke        # default action on the newest card, then close it
```

`dismiss` emits `NotificationClosed` with reason 2 (dismissed by the user).
`invoke` emits `ActionInvoked` with key `default` only when the newest card
offered that action, then closes it with reason 2. A card with no default
action is only dismissed. A left click sends the action in the same case.
Right click on a card dismisses that card, also with reason 2. An empty
stack is a no-op. `invoke` never runs an `r2-d2-exec-argv` program; only
activating the card itself does, with a left click or with Enter or Space
while it has keyboard focus (see [Running a program on click](#running-a-program-on-click)).

### History

Every notification the daemon receives is kept, newest first, including
ones do-not-disturb suppresses (those are stored already dismissed). A
notification with the freedesktop `transient` hint set is shown and not
saved. That includes boolean `true` and the `1` from
`notify-send -h int:transient:1`. The fields are the id, app name, icon,
summary, body, urgency, Unix
timestamp, actions, and whether it was dismissed. Dismissed means
freedesktop close reason 2 (the user, `dismiss`, or `invoke`). Expiry and a
client `CloseNotification` stay in the list with `dismissed` false.

Ids keep going after a restart. The next id is one past the highest id
already in the file, and a saved id is never issued again while that entry
exists. `RemoveHistory` and `InvokeHistory` therefore name one entry. A
`replaces_id` updates that entry only when the notification is still on
screen.

The icon is a glyph, a theme icon name, or a file path. Pixel data from
`image-data` is not stored; that notification keeps the fallback glyph.

```bash
den-den-mushi history
den-den-mushi history --json
den-den-mushi history --limit 20
den-den-mushi history clear
```

`--json` prints a JSON array, the same document `History` returns. Text
mode prints one notification per block. `--limit` keeps the newest entries.
`history clear` deletes the list.

The cap is `history_max` in `~/.config/den-den-mushi/config.toml` (default
100). Values above 10000 are clamped. `0` keeps nothing. When the cap
shrinks, older entries are dropped from memory and from disk.

```toml
history_max = 100
history_persist = true
```

`history_persist` defaults to true. Set it false to keep the list in memory
only; the state file is then neither read nor written.

The file is `$XDG_STATE_HOME/den-den-mushi/history.json` (mode `0600`,
directory `0700`). It is replaced by renaming a temporary file in that
directory, so a reader sees the previous list or the new one. The on-disk
document is `{"version": 1, "entries": [ ... ]}` with the newest entry
first. Clearing the list writes an empty `entries` array.

### Panel

```bash
den-den-mushi panel
```

That calls `TogglePanel` on `com.skyguy.DenDenMushi`. The daemon opens a
layer-shell panel on the right edge, 380px wide, inset by the same
`gaps_out` and bar reserved-top the cards use. It slides in over 200ms
and out over 140ms. Esc closes it, and so does a click outside once the
panel has taken keyboard focus (`keyboard-interactivity` is on-demand,
and only while the panel is open).

The header is the app-line style title (`NOTIFICATIONS`), a do-not-disturb
switch, and `Clear all`. Turning do not disturb on colors the switch track
with the accent and draws a thin accent line under the header. The search
field filters the list as you type, matching the app name, title, and
body. History is grouped by app, newest first, with a sticky header
(glyph, uppercase name, count). A row is the title and a relative time,
then the body clamped to two lines. A dismissed row (closed by hand, or
suppressed by mute or do not disturb) has a muted title and says so in its
tooltip. Hover shows ×, which calls `RemoveHistory`. A click calls
`InvokeHistory`. With keyboard focus, Tab moves between rows, Enter or
Space invokes, and Delete removes; focus shows × like hover does. An
empty list says `All caught up.`

The panel is a client of the control API below. It does not keep a
second copy of history or of do not disturb.

### Rules

The bottom of the panel is a collapsible list, one row per app that has
history or a saved rule: mute, a timeout (`default`, `5s`, `10s`,
`sticky`), and bypass do-not-disturb (the `BYPASS` column). Changes go through `SetRule` and
are written to `~/.config/den-den-mushi/rules.toml` immediately. The
daemon applies them on the next notification.

`config.toml` is read-only. `SetRule` does not rewrite it, so comments,
key order, and a symlink (for example into another repo) stay as they
are. `[[rules]]` in `config.toml` are defaults, used only when
`rules.toml` does not exist yet. Once `rules.toml` exists it is the
whole list, including after every rule has been cleared. The file is
replaced by renaming a temporary file in that directory. Its mode is
`0600`, and the directory mode is `0700`, same as the history file.

Mute does not pop the card up. The notification is still stored in
history, already dismissed, the same way do-not-disturb stores one,
unless the sender set `transient`. Mute wins over bypass and over a
critical urgency. Bypass shows the card while do-not-disturb is on.
`default` keeps the usual timeout. `5s` and `10s` replace it. `sticky`
does not auto-expire. A rule that is mute off, timeout `default`, and
bypass off is removed from `rules.toml`.

```toml
# ~/.config/den-den-mushi/rules.toml
[[rules]]
app = "Spotify"
muted = true
timeout = "5s"
bypass_dnd = false
```

### Control API

The commands above are clients of one interface, `com.skyguy.DenDenMushi`,
at `/com/skyguy/DenDenMushi`, under its own bus name
`com.skyguy.DenDenMushi`. The daemon serves it on a second connection, so
it is not reachable through `org.freedesktop.Notifications`, which carries
only the freedesktop notification interface. A control dashboard should call
this interface, not a second protocol. The interface is unauthenticated:
nothing on it runs an `r2-d2-exec-argv` program.

| Member | Role |
| --- | --- |
| `Dismiss(all: bool)` | Newest card, or every card |
| `Invoke()` | Default action when the newest card has one, then close it |
| `History()` | JSON array of saved notifications, newest first |
| `ClearHistory()` | Delete every saved notification |
| `RemoveHistory(id: u32)` | Delete one saved notification |
| `InvokeHistory(id: u32)` | Default action if that notification is still on screen |
| `HistoryChanged` | Emitted when the saved list changes |
| `TogglePanel()` | Show or hide the notification panel |
| `Settings()` | JSON of the changeable settings: effective value and source per field |
| `SetSettings(patch: String)` | Write a settings patch: absent field unchanged, `null` resets, value overrides. Applies live |
| `SettingsChanged` | Emitted when the running settings change |
| `Rules()` | JSON array of saved per-app rules |
| `SetRule(app, muted, timeout, bypass_dnd)` | Write one app's rule to `rules.toml`. `timeout` is `default`, `5s`, `10s`, or `sticky` |
| `RulesChanged` | Emitted when the saved rules change |
| `SetDoNotDisturb(on: bool)` | Writes do not disturb |
| `DoNotDisturb` | Read-only property. `PropertiesChanged` when it changes |
| `ReloadTheme()`, `Visible()`, `GetDoNotDisturb()` | Theme reload, on-screen ids, and the same flag as the property |

`Invoke` and `InvokeHistory` never run an `r2-d2-exec-argv` program.
`InvokeHistory` emits `ActionInvoked` with key `default` only when that id
is still on screen and the card offered a default action, then closes it
with reason 2. If it is still on screen but has no default action, it is
only dismissed. If the notification has already closed, the call does
nothing: the app was already told. `HistoryChanged` has no arguments; read
`History` again when it arrives. `SettingsChanged` is the same: read
`Settings` again.

```bash
busctl --user call com.skyguy.DenDenMushi /com/skyguy/DenDenMushi \
  com.skyguy.DenDenMushi Dismiss b false
busctl --user call com.skyguy.DenDenMushi /com/skyguy/DenDenMushi \
  com.skyguy.DenDenMushi History
busctl --user call com.skyguy.DenDenMushi /com/skyguy/DenDenMushi \
  com.skyguy.DenDenMushi ClearHistory
busctl --user get-property com.skyguy.DenDenMushi /com/skyguy/DenDenMushi \
  com.skyguy.DenDenMushi DoNotDisturb
busctl --user call com.skyguy.DenDenMushi /com/skyguy/DenDenMushi \
  com.skyguy.DenDenMushi Settings
busctl --user call com.skyguy.DenDenMushi /com/skyguy/DenDenMushi \
  com.skyguy.DenDenMushi SetSettings s '{"timeout_normal_ms": 9000}'
```

The panel calls these methods. This daemon does not change quickshell
or r2-d2.

The control interface has no access control of its own: any program on
your session bus can call it. [SECURITY.md](SECURITY.md) covers the trust
model, what is stored on disk, and how to report a problem.

### Hyprland

In `hyprland.conf`:

```ini
exec-once = den-den-mushi
bind = SUPER, N, exec, den-den-mushi panel
bind = SUPER SHIFT, N, exec, den-den-mushi dismiss
bind = SUPER CTRL, N, exec, den-den-mushi dismiss --all
bind = SUPER, A, exec, den-den-mushi invoke
```

Those binds are examples for this daemon. r2-d2's own Hyprland config, and
the quickshell bar that would run `den-den-mushi dnd --json --watch`, are
not changed here.

In r2-d2's `config/hypr/autostart.lua`, next to the other session programs:

```lua
hl.exec_cmd("uwsm-app -- den-den-mushi")
```

Cards anchor to the top-right. The inset from the screen edge is the full
`general:gaps_out` (the outer gap tiled windows already clear) plus the
focused monitor's reserved top from `hyprctl monitors -j`, which is the
bar's exclusive zone. Card padding, the gap between title and body, the
space above the action row, and the 8px between cards are in
`contrib/r2-d2/den-den-mushi.css`, not in the binary.

Override the screen inset in `~/.config/den-den-mushi/config.toml`:

```toml
margin = 8
namespace = "r2-d2-notifications"
timeout_low_ms = 4000
timeout_normal_ms = 5000
history_max = 100
history_persist = true
motion = true
```

`exec_allowlist` is also read only from this file; see
[Running a program on click](#running-a-program-on-click).

`motion` defaults to true. A card enters from 24px to the right and fades in
over 180ms (ease-out), and leaves the same way in reverse over 120ms
(ease-in). Cards below a dismissed one move up on a spring. `replaces_id`,
and a stack tag (`x-dunst-stack-tag` or `x-canonical-private-synchronous`,
same app), crossfade that card's content in place over 120ms. `motion = false`
skips those, the panel's slide, and the hover crossfades, and jumps to the
end state. GTK's own `gtk-enable-animations` (the desktop's reduced-motion
switch) turning off does the same, whatever `motion` says.

r2-d2 already blurs this layer. `config/hypr/looknfeel.lua` uses the current
`hl.layer_rule` form (the same one the Hyprland wiki documents for layer
rules), and the namespace matches:

```lua
hl.layer_rule({
  match = { namespace = "^(walker|r2-d2-notifications|r2-d2-osd)$" },
  blur = true,
  ignore_alpha = 0.1,
})
```

`blur` is a boolean and `ignore_alpha` is a float from 0 to 1. The old
`layerrule = blur, <namespace>` keyword is not the current syntax. On a
hyprlang config that does not use the lua helper, the equivalent block is:

```ini
layerrule {
    match:namespace = ^(r2-d2-notifications)$
    blur = on
    ignore_alpha = 0.1
}
```

This was checked against the Hyprland wiki's layer-rule page (the
`hl.layer_rule` examples) and against r2-d2's `hypr-looknfeel.lua`. It was
not applied on a running Hyprland: this environment has no Hyprland
compositor, so `hyprctl` gaps, reserved zones, and blur were not observed
live. Headless sway has neither Hyprland gaps nor layer rules.

### Running a program on click

A notification can carry an `r2-d2-exec-argv` hint: a JSON array of strings,
program first, such as `["/usr/bin/swappy", "-f", "/tmp/shot.png"]`. Any
program on the session bus can send that hint, so it is off by default. It
runs only when `config.toml` lists the program by absolute path:

```toml
exec_allowlist = ["/usr/bin/swappy", "/usr/local/bin/my-handler"]
```

The sender controls `argv[1..]`. Never allowlist interpreters, shells, or
URI/file openers (`sh`, `bash`, `env`, `python`, `xdg-open`).

- An empty or missing `exec_allowlist` turns the hint off. The hint is then
  ignored: it does not run and does not make the card clickable.
- The hint's program must be an absolute path to an existing, executable
  regular file. Relative names (`swappy`), missing files, directories, and
  anything not on the list are refused and logged, never run.
- The hint's program must equal a list entry literally. A symlink is not
  widened to its target, or to another name for the same file. The path is
  still resolved to confirm it exists. A relative list entry never matches.
  The listed path is what runs, with the rest of the array as arguments and
  no shell, so `argv[0]` stays as listed.
- Only activating the card itself runs it: a left click, or Enter or
  Space while the card has keyboard focus. `Invoke`, `InvokeHistory`,
  `den-den-mushi invoke`, a click in the history panel, and action buttons
  send `ActionInvoked` as usual but never run the program.
- `SetSettings` cannot change the list: edit `config.toml` and restart the
  daemon.

### Runtime settings

`config.toml` is read once at startup and never written. The fields that
can move while the daemon runs — `timeout_low_ms`, `timeout_normal_ms`,
`history_max`, `history_persist`, `motion`, and `margin` — have a second
home in an overlay, `$XDG_STATE_HOME/den-den-mushi/settings.json`, and the
effective value of a field is overlay > `config.toml` > default:

```json
{
  "timeout_normal_ms": 9000,
  "motion": false
}
```

The field names mirror `config.toml`. A field that is not in the file is
not overridden, so the file only holds what differs. When the last
override is removed the file is deleted and every field follows
`config.toml` again.

The daemon follows the file the same way it follows `theme.json` and the
do-not-disturb file: an edit is picked up within a couple of seconds,
without a restart. The write itself is a rename of a temporary file in
the same directory (file mode `0600`, directory `0700`, same as
`history.json`), so a reader sees the previous file or the new one, and a
crash mid-write leaves the previous one in place. A file that cannot be
parsed is ignored with a line on stderr; the settings then come from
`config.toml` alone.

What a change does while the daemon runs:

- the timeouts apply to notifications that arrive after it; cards already
  on screen keep their timer
- `history_max` takes effect at once: entries past the cap are dropped
  from the list and from the file, and `HistoryChanged` is emitted when
  entries were dropped
- `history_persist` turned on stores the list right away; turned off
  freezes the file exactly as it is
- `motion` applies to the animations that start after it; one already
  running finishes
- `margin` re-anchors the card stack and the panel on the next inset
  check

`namespace` is not changeable at runtime. The blur rule in r2-d2 matches
the namespace the daemon started with, so it is read once at startup and
a runtime change to it is ignored.

The control API is the writer. `SetSettings` takes a JSON object of the
changeable fields: a field absent from it is unchanged, `null` resets it
to the `config.toml` value, and a value overrides it. Unknown fields —
`namespace` included — and values of the wrong type are rejected; the
values are clamped the way `config.toml` is. The merged overlay is
written to `settings.json` and applied live through the same path a hand
edit takes, so the file and the running settings stay in step. A patch
records what it sets even when the value already matches — the report
then shows source `override` — but `SettingsChanged` is emitted only
when the running settings change. `Settings` returns the report the CLI
and any dashboard read:

```json
{"timeout_low_ms": {"value": 4000, "source": "default"},
 "timeout_normal_ms": {"value": 9000, "source": "override"}}
```

`den-den-mushi settings` prints the report (effective value and source per
field). `settings set FIELD VALUE` and `settings reset FIELD` write through
`SetSettings`; `--json` prints the report verbatim. On r2-d2 the GUI for
these fields is the quickshell notifications panel (the den-den-mushi bar
widget), which talks to the same control API through `r2-d2-notification-settings`.
A dashboard, the CLI, or a hand edit to `settings.json` all move the
running settings the moment the daemon applies the change. The per-app
rules stay in the notification history panel.

### systemd --user

For manual installs; Arch users who build the `packaging/` package with
`makepkg` get its unit in `/usr/lib/systemd/user/` instead.

```bash
mkdir -p ~/.config/systemd/user ~/.local/bin
install -Dm755 target/release/den-den-mushi ~/.local/bin/den-den-mushi
cp contrib/systemd/den-den-mushi.service ~/.config/systemd/user/
systemctl --user daemon-reload
systemctl --user enable --now den-den-mushi.service
```

`contrib/dbus/org.freedesktop.Notifications.service` is an optional session
service file for D-Bus activation. Do not install it while another
notification server is still starting. `contrib/dbus/com.skyguy.DenDenMushi.service`
is its pair for the control name, so a CLI call can start the daemon too;
install both or neither. `Exec=` in both `.service` files assumes
`~/.local/bin`; the AUR package installs `/usr/bin` instead.

## Theme

See [contrib/r2-d2/README.md](contrib/r2-d2/README.md). Short version: copy
the template into r2-d2's `config/theme/templates/`, register it in
`templates.toml`, and let `r2-d2-theme-apply` fill the dark roles. The
running daemon follows `$XDG_STATE_HOME/r2-d2/theme.json`, the rendered
stylesheet, and `den-den-mushi reload` / `SIGUSR1`.

A release that changes the template needs that copy repeated. A rendered
`~/.config/den-den-mushi/style.css` is read before the stylesheet built
into the binary, so a stale copy keeps the old look — unstyled new
widgets — even on a new binary.

## What was verified

On a headless sway (`WLR_BACKENDS=headless`, pixman), `notify-send` talks to
this daemon: capabilities, server info, a normal card, a critical card, a
stack of three (glyph, image, low battery), action buttons, `replaces_id`,
do-not-disturb, and a live recolor from `theme.json`. Screenshots are the
grim captures of that session. Pointer clicks were not driven; there is no
pointer device on that headless seat. Left click, right click, and the
action buttons are GTK gestures and buttons on the card.

A later capture on that same headless sway records three cards entering,
the middle one leaving while the card below springs up, and a `replaces_id`
crossfade. The layer-shell input region is the visible part of each card
during that motion. Clicks through the gap were not driven.

The runtime settings above are covered by the unit tests instead: overlay
round-trip and precedence, the atomic write and file modes, the live
timeout change on the next notification, the history trim with its
`HistoryChanged` signal, the persistence switch moving the file, and the
startup namespace surviving an apply. The settings members run on the
private session bus the control API is exercised on: `Settings` before
and after, a `SetSettings` patch with a value and a `null` reset, the
`SettingsChanged` signal, and rejected patches. The CLI parser for
`settings` / `settings set` / `settings reset` and the human-readable
report formatter are unit-tested too. The watch that ends a replaced daemon
is exercised on the same private bus: it stays quiet through an unrelated
signal and resolves the moment a `--replace` connection takes the name.

The installer itself then ran end to end against the real v0.1.1 release,
with every `DDM_*` directory under a scratch path and no session bus
reachable, so the live desktop was never touched: download,
`SHA256SUMS` verification, binary and unit install, warn-only
`systemctl` steps, and a full uninstall that removed everything it had
written. Later installs also drop any leftover v0.2.0 SVG icon. A release
cut — the CI build, the release assets, the tag push, and the AUR publish
— happens after this repo is pushed; nothing was released from here.
