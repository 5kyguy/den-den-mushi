# Security

den-den-mushi is a per-user desktop daemon. This file describes what it
trusts, what it stores, and how to report a problem.

## Trust model

The daemon runs as you, on your D-Bus **session** bus. It owns
`org.freedesktop.Notifications`, which carries only the freedesktop
notification interface, and serves the control interface
`com.skyguy.DenDenMushi` at `/com/skyguy/DenDenMushi` under its own bus
name, `com.skyguy.DenDenMushi`, on a second connection.

The session bus does not authenticate callers beyond "a process running as
this user in this session". Any such process can:

- send notifications, including critical ones and ones that use the
  `r2-d2-*` hints the r2-d2 desktop sets;
- call every control method: dismiss or invoke cards, read or clear
  history, change do not disturb, settings, and per-app rules.

So the daemon treats every session-bus client as you. It is not a security
boundary between programs you run, and it does not try to be one. A
program that should not be able to do these things should not get access
to your session bus (for example, run it in a sandbox with a filtered bus
proxy).

## Running a program on click

The `r2-d2-exec-argv` hint asks the daemon to run a program when a card is
activated. Because any session-bus client can send it, it is off by
default. It runs only a program that `exec_allowlist` in `config.toml`
names by absolute path, matched literally, and only when you activate the
card itself: a click, or Enter or Space while the card has keyboard focus.
The control interface (`Invoke`, `InvokeHistory`) never runs it. The sender
still controls the arguments, so never allowlist shells, interpreters, or
URI/file openers. See the README section "Running a program on click".

## Local storage

Everything stays on the machine; the daemon makes no network requests.

- History: `$XDG_STATE_HOME/den-den-mushi/history.json` (mode `0600`,
  directory `0700`), written by renaming a temporary file. It holds the
  app name, icon name or path, summary, body, urgency, time, and actions of
  every saved notification, so it can contain message previews, codes, and
  other private text. Set `history_persist = false` to keep history in
  memory only, `history_max = 0` to keep none, or run
  `den-den-mushi history clear`. Senders that set the freedesktop
  `transient` hint are never saved.
- Rules: `~/.config/den-den-mushi/rules.toml` (mode `0600`).
- Do not disturb: `$XDG_STATE_HOME/den-den-mushi/dnd`.

## Notification content

Summaries are shown as plain text. Bodies are parsed as the freedesktop
markup subset and rebuilt before GTK sees them: only a short list of
formatting tags is kept, `<span>` keeps color and style attributes only,
`<img>` and unknown tags are dropped, and stray `<` or `&` are escaped. A
link (`<a href>`) shows its text underlined; the daemon never opens a URL
from a notification.

GTK never opens an icon path a client sends. The bus side reads an icon
file only when it is a regular file of at most 8 MiB, decodes it with
gdk-pixbuf, refuses images over 4096 px a side, and hands the card a copy
of at most 128 px a side. `image-data` is refused over 512 px a side or
2 MiB and sampled down to the same 128 px. An icon that fails a check shows
the fallback glyph. History keeps the icon path, never pixel data.

## Reporting a vulnerability

Please do not open a public issue. Report it privately through
[GitHub's vulnerability reporting](https://github.com/5kyguy/den-den-mushi/security/advisories/new)
for this repository, with the version (`den-den-mushi --version`), what you
sent or ran, and what happened.
