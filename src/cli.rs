//! Command-line parsing and do-not-disturb text.
//!
//! The daemon owns the live state. This module only decides what a command
//! means and how to print it.

use crate::history::HistoryEntry;
use crate::settings::{SettingSource, SettingsReport};
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DndAction {
    On,
    Off,
    Toggle,
    Status,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DndArgs {
    pub action: DndAction,
    pub json: bool,
    pub watch: bool,
}

impl DndArgs {
    /// `dnd` with no action toggles. `--watch` with no action only observes,
    /// so a bar can follow the state without flipping it when it starts.
    pub fn resolve(action: Option<DndAction>, json: bool, watch: bool) -> Self {
        let action = action.unwrap_or(if watch {
            DndAction::Status
        } else {
            DndAction::Toggle
        });
        Self {
            action,
            json,
            watch,
        }
    }
}

/// What `--version` and `-V` print: the package name and version.
pub fn version_line() -> String {
    format!("{} {}", env!("CARGO_PKG_NAME"), env!("CARGO_PKG_VERSION"))
}

pub fn parse_dnd_args(args: &[&str]) -> Result<DndArgs, String> {
    let mut action = None;
    let mut json = false;
    let mut watch = false;
    for arg in args {
        match *arg {
            "--json" => json = true,
            "--watch" => watch = true,
            "on" => assign_action(&mut action, DndAction::On)?,
            "off" => assign_action(&mut action, DndAction::Off)?,
            "toggle" => assign_action(&mut action, DndAction::Toggle)?,
            "status" => assign_action(&mut action, DndAction::Status)?,
            other => {
                return Err(format!(
                    "unknown dnd argument '{other}' (use on, off, toggle, status, --json, --watch)"
                ));
            }
        }
    }
    Ok(DndArgs::resolve(action, json, watch))
}

fn assign_action(slot: &mut Option<DndAction>, action: DndAction) -> Result<(), String> {
    if slot.is_some() {
        return Err("dnd takes only one of on, off, toggle, or status".into());
    }
    *slot = Some(action);
    Ok(())
}

/// `None` means the command does not change the state.
pub fn next_dnd(current: bool, action: DndAction) -> Option<bool> {
    match action {
        DndAction::On => Some(true),
        DndAction::Off => Some(false),
        DndAction::Toggle => Some(!current),
        DndAction::Status => None,
    }
}

/// One line of do-not-disturb state. JSON is a single object, `{"dnd":true}`.
pub fn format_dnd(on: bool, json: bool) -> String {
    if json {
        json!({ "dnd": on }).to_string()
    } else if on {
        "on".to_string()
    } else {
        "off".to_string()
    }
}

pub fn parse_dismiss_all(args: &[&str]) -> Result<bool, String> {
    let mut all = false;
    for arg in args {
        match *arg {
            "--all" => {
                if all {
                    return Err("dismiss --all was given twice".into());
                }
                all = true;
            }
            other => {
                return Err(format!(
                    "unknown dismiss argument '{other}' (use dismiss or dismiss --all)"
                ));
            }
        }
    }
    Ok(all)
}

pub fn parse_invoke_args(args: &[&str]) -> Result<(), String> {
    if let Some(extra) = args.first() {
        return Err(format!("invoke does not take arguments ('{extra}')"));
    }
    Ok(())
}

pub fn parse_panel_args(args: &[&str]) -> Result<(), String> {
    if let Some(extra) = args.first() {
        return Err(format!("panel does not take arguments ('{extra}')"));
    }
    Ok(())
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SettingsAction {
    /// Print the report.
    Show,
    /// Override one field.
    Set(String, String),
    /// Remove one field's override.
    Reset(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsArgs {
    pub action: SettingsAction,
    pub json: bool,
}

/// `settings` prints the report; `settings set FIELD VALUE` and
/// `settings reset FIELD` change one field. `--json` belongs to the report.
/// The value is checked here, so a typo exits before it reaches the bus;
/// the field name is the daemon's to judge, since it knows the list.
pub fn parse_settings_args(args: &[&str]) -> Result<SettingsArgs, String> {
    let usage = "use settings [--json], settings set FIELD VALUE, or settings reset FIELD";
    match args.first().copied() {
        None | Some("--json") => {
            if let Some(extra) = args.get(1) {
                return Err(format!("unknown settings argument '{extra}' ({usage})"));
            }
            Ok(SettingsArgs {
                action: SettingsAction::Show,
                json: args.first() == Some(&"--json"),
            })
        }
        Some("set") => {
            let Some([field, value]) = args.get(1..3) else {
                return Err(format!("settings set needs a field and a value ({usage})"));
            };
            if let Some(extra) = args.get(3) {
                return Err(format!(
                    "settings set takes one field and one value ('{extra}')"
                ));
            }
            settings_patch(field, value)?;
            Ok(SettingsArgs {
                action: SettingsAction::Set((*field).into(), (*value).into()),
                json: false,
            })
        }
        Some("reset") => {
            let Some([field]) = args.get(1..2) else {
                return Err(format!("settings reset needs a field ({usage})"));
            };
            if let Some(extra) = args.get(2) {
                return Err(format!("settings reset takes one field ('{extra}')"));
            }
            Ok(SettingsArgs {
                action: SettingsAction::Reset((*field).into()),
                json: false,
            })
        }
        Some(other) => Err(format!("unknown settings argument '{other}' ({usage})")),
    }
}

/// The one-field patch `settings set` sends: the value as a boolean or a
/// whole number, the two shapes the daemon's fields take.
pub fn settings_patch(field: &str, value: &str) -> Result<String, String> {
    let value = match value {
        "true" => serde_json::Value::Bool(true),
        "false" => serde_json::Value::Bool(false),
        other => {
            let number = other.parse::<i64>().map_err(|_| {
                format!("settings set takes true, false, or a whole number ('{other}')")
            })?;
            number.into()
        }
    };
    Ok(one_field(field, value).to_string())
}

/// The `null` patch that removes one field's override.
pub fn settings_reset_patch(field: &str) -> String {
    one_field(field, serde_json::Value::Null).to_string()
}

fn one_field(field: &str, value: serde_json::Value) -> serde_json::Value {
    let mut patch = serde_json::Map::new();
    patch.insert(field.to_owned(), value);
    serde_json::Value::Object(patch)
}

/// One line per field: name, effective value, and where it comes from.
/// `--json` is the report `Settings` returns, verbatim. The margin reads
/// `auto` while it follows the gaps.
pub fn format_settings(report: &SettingsReport, json: bool) -> String {
    if json {
        return serde_json::to_string(report).unwrap_or_else(|_| "{}".to_string());
    }
    let line = |name: &str, value: String, source: SettingSource| {
        let source = match source {
            SettingSource::Default => "default",
            SettingSource::Config => "config",
            SettingSource::Override => "override",
        };
        format!("{name:<20}{value:<7}{source}")
    };
    let margin = report
        .margin
        .value
        .map(|value| value.to_string())
        .unwrap_or_else(|| "auto".to_string());
    [
        line(
            "timeout_low_ms",
            report.timeout_low_ms.value.to_string(),
            report.timeout_low_ms.source,
        ),
        line(
            "timeout_normal_ms",
            report.timeout_normal_ms.value.to_string(),
            report.timeout_normal_ms.source,
        ),
        line(
            "history_max",
            report.history_max.value.to_string(),
            report.history_max.source,
        ),
        line(
            "history_persist",
            report.history_persist.value.to_string(),
            report.history_persist.source,
        ),
        line(
            "motion",
            report.motion.value.to_string(),
            report.motion.source,
        ),
        line("margin", margin, report.margin.source),
    ]
    .join("\n")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryArgs {
    pub clear: bool,
    pub json: bool,
    pub limit: Option<usize>,
}

pub fn parse_history_args(args: &[&str]) -> Result<HistoryArgs, String> {
    if args.first() == Some(&"clear") {
        if args.len() != 1 {
            return Err("history clear does not take arguments".into());
        }
        return Ok(HistoryArgs {
            clear: true,
            json: false,
            limit: None,
        });
    }
    let mut json = false;
    let mut limit = None;
    let mut index = 0;
    while index < args.len() {
        match args[index] {
            "--json" => {
                if json {
                    return Err("history --json was given twice".into());
                }
                json = true;
            }
            "--limit" => {
                if limit.is_some() {
                    return Err("history --limit was given twice".into());
                }
                let Some(value) = args.get(index + 1) else {
                    return Err("history --limit needs a number".into());
                };
                let parsed = value.parse::<usize>().map_err(|_| {
                    format!("history --limit needs a non-negative number ('{value}')")
                })?;
                limit = Some(parsed);
                index += 1;
            }
            other => {
                return Err(format!(
                    "unknown history argument '{other}' (use history [--json] [--limit N] or history clear)"
                ));
            }
        }
        index += 1;
    }
    Ok(HistoryArgs {
        clear: false,
        json,
        limit,
    })
}

/// Newest first. `--json` is a JSON array, the same shape `History` returns.
/// Text mode is one notification per block. `limit` keeps the front of the list.
pub fn format_history(entries: &[HistoryEntry], json: bool, limit: Option<usize>) -> String {
    let end = limit.unwrap_or(entries.len()).min(entries.len());
    let shown = &entries[..end];
    if json {
        let json = serde_json::to_string(shown).unwrap_or_else(|_| "[]".to_string());
        return escape_controls(&json);
    }
    let mut lines = Vec::new();
    for entry in shown {
        let dismissed = if entry.dismissed { " dismissed" } else { "" };
        lines.push(format!(
            "{id}  {app}  {urgency}{dismissed}  {time}  {summary}",
            id = entry.id,
            app = terminal_safe(&entry.app_name, false),
            urgency = terminal_safe(&entry.urgency, false),
            time = entry.timestamp,
            summary = terminal_safe(&entry.summary, false),
        ));
        if !entry.body.is_empty() {
            // Every body line stays indented under its notification.
            let body = terminal_safe(&entry.body, true).replace('\n', "\n    ");
            lines.push(format!("    {body}"));
        }
    }
    lines.join("\n")
}

/// Bidi marks, embeddings, overrides, and isolates. On a terminal they
/// can reorder the rest of the line.
fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{200e}' | '\u{200f}' | '\u{061c}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'
    )
}

/// serde_json escapes C0 controls but writes DEL, C1, and bidi controls
/// as-is, and 8-bit CSI (U+009B) is live in some terminals. Escaping them
/// keeps the decoded JSON equal and the output free of controls. They can
/// only occur inside strings, so the `\u` escape is always valid there.
fn escape_controls(json: &str) -> String {
    let mut out = String::with_capacity(json.len());
    for c in json.chars() {
        if ('\u{7f}'..='\u{9f}').contains(&c) || is_bidi_control(c) {
            out.push_str(&format!("\\u{:04x}", c as u32));
        } else {
            out.push(c);
        }
    }
    out
}

/// Text a notification sent, made safe to print to a terminal.
///
/// Any peer on the session bus can send a notification, so its text must
/// not reach the terminal as escape sequences: no title changes, cursor
/// moves, hyperlinks, or clipboard writes. ANSI/VT sequences (CSI, OSC,
/// DCS, SOS, PM, APC, in their 7-bit and 8-bit forms) are removed whole,
/// other C0 and C1 controls and DEL are dropped, and bidi marks,
/// overrides, and isolates that could reorder the line are dropped. Tabs stay. Newlines stay when
/// `keep_newlines` is set and become spaces otherwise.
pub fn terminal_safe(text: &str, keep_newlines: bool) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\t' => out.push('\t'),
            '\n' if keep_newlines => out.push('\n'),
            '\n' => out.push(' '),
            '\u{1b}' => match chars.next() {
                Some('[') => skip_csi(&mut chars),
                Some(']' | 'P' | 'X' | '^' | '_') => skip_string(&mut chars),
                // Two-byte escapes (ESC 7, ESC c, ...) and a lone ESC.
                _ => {}
            },
            '\u{9b}' => skip_csi(&mut chars),
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => skip_string(&mut chars),
            c if c.is_control() => {}
            c if is_bidi_control(c) => {}
            c => out.push(c),
        }
    }
    out
}

/// Past a CSI sequence: parameter and intermediate bytes, then one final byte.
fn skip_csi(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    for c in chars.by_ref() {
        if ('\u{40}'..='\u{7e}').contains(&c) {
            return;
        }
        if !('\u{20}'..='\u{3f}').contains(&c) {
            // Not a well-formed sequence. The offending character is
            // dropped with it, which is the safe side.
            return;
        }
    }
}

/// Past an OSC/DCS/SOS/PM/APC string: up to BEL, ST (`ESC \`), or 8-bit ST.
fn skip_string(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) {
    while let Some(c) = chars.next() {
        match c {
            '\u{7}' | '\u{9c}' => return,
            '\u{1b}' => {
                if chars.peek() == Some(&'\\') {
                    chars.next();
                }
                return;
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_line_names_the_package_and_version() {
        let line = version_line();
        assert_eq!(line, format!("den-den-mushi {}", env!("CARGO_PKG_VERSION")));
        assert!(!line.contains('\n'));
    }

    #[test]
    fn dnd_defaults_to_toggle_unless_it_is_only_watching() {
        assert_eq!(
            parse_dnd_args(&[]).unwrap(),
            DndArgs {
                action: DndAction::Toggle,
                json: false,
                watch: false,
            }
        );
        assert_eq!(
            parse_dnd_args(&["--json"]).unwrap(),
            DndArgs {
                action: DndAction::Toggle,
                json: true,
                watch: false,
            }
        );
        assert_eq!(
            parse_dnd_args(&["--watch"]).unwrap(),
            DndArgs {
                action: DndAction::Status,
                json: false,
                watch: true,
            }
        );
        assert_eq!(
            parse_dnd_args(&["--json", "--watch"]).unwrap(),
            DndArgs {
                action: DndAction::Status,
                json: true,
                watch: true,
            }
        );
    }

    #[test]
    fn dnd_flags_can_surround_the_action() {
        assert_eq!(
            parse_dnd_args(&["--json", "on", "--watch"]).unwrap(),
            DndArgs {
                action: DndAction::On,
                json: true,
                watch: true,
            }
        );
        assert_eq!(
            parse_dnd_args(&["status", "--json"]).unwrap().action,
            DndAction::Status
        );
        assert_eq!(
            parse_dnd_args(&["toggle", "--watch"]).unwrap().action,
            DndAction::Toggle
        );
        assert!(parse_dnd_args(&["on", "off"]).is_err());
        assert!(parse_dnd_args(&["sometimes"]).is_err());
    }

    #[test]
    fn next_dnd_status_does_not_change_the_state() {
        assert_eq!(next_dnd(false, DndAction::On), Some(true));
        assert_eq!(next_dnd(true, DndAction::Off), Some(false));
        assert_eq!(next_dnd(false, DndAction::Toggle), Some(true));
        assert_eq!(next_dnd(true, DndAction::Toggle), Some(false));
        assert_eq!(next_dnd(true, DndAction::Status), None);
        assert_eq!(next_dnd(false, DndAction::Status), None);
    }

    #[test]
    fn dnd_json_is_one_object() {
        assert_eq!(format_dnd(true, true), r#"{"dnd":true}"#);
        assert_eq!(format_dnd(false, true), r#"{"dnd":false}"#);
        assert_eq!(format_dnd(true, false), "on");
        assert_eq!(format_dnd(false, false), "off");
    }

    #[test]
    fn dismiss_and_invoke_arguments() {
        assert!(!parse_dismiss_all(&[]).unwrap());
        assert!(parse_dismiss_all(&["--all"]).unwrap());
        assert!(parse_dismiss_all(&["--all", "--all"]).is_err());
        assert!(parse_dismiss_all(&["all"]).is_err());
        assert!(parse_invoke_args(&[]).is_ok());
        assert!(parse_invoke_args(&["--all"]).is_err());
        assert!(parse_panel_args(&[]).is_ok());
        assert!(parse_panel_args(&["--rules"]).is_err());
    }

    #[test]
    fn settings_command_is_show_set_or_reset() {
        let show = SettingsArgs {
            action: SettingsAction::Show,
            json: false,
        };
        assert_eq!(parse_settings_args(&[]).unwrap(), show);
        assert_eq!(
            parse_settings_args(&["--json"]).unwrap(),
            SettingsArgs {
                action: SettingsAction::Show,
                json: true
            }
        );
        assert_eq!(
            parse_settings_args(&["set", "timeout_normal_ms", "9000"])
                .unwrap()
                .action,
            SettingsAction::Set("timeout_normal_ms".into(), "9000".into())
        );
        assert_eq!(
            parse_settings_args(&["reset", "margin"]).unwrap().action,
            SettingsAction::Reset("margin".into())
        );
        // A value the daemon could not take is refused before the bus.
        assert!(parse_settings_args(&["set", "motion", "sometimes"]).is_err());
        assert!(parse_settings_args(&["set", "motion"]).is_err());
        assert!(parse_settings_args(&["set", "motion", "true", "extra"]).is_err());
        assert!(parse_settings_args(&["reset"]).is_err());
        assert!(parse_settings_args(&["reset", "margin", "extra"]).is_err());
        assert!(parse_settings_args(&["--json", "--json"]).is_err());
        assert!(parse_settings_args(&["clear"]).is_err());
    }

    #[test]
    fn settings_patches_carry_one_typed_field() {
        use crate::settings::Patch;

        assert_eq!(
            settings_patch("motion", "false").unwrap(),
            r#"{"motion":false}"#
        );
        assert_eq!(
            settings_patch("timeout_normal_ms", "9000").unwrap(),
            r#"{"timeout_normal_ms":9000}"#
        );
        assert_eq!(settings_reset_patch("margin"), r#"{"margin":null}"#);
        assert!(settings_patch("history_max", "ten").is_err());

        // They read back into the daemon's tri-state patch: a value sets,
        // null resets, and every other field is left alone.
        let patch: Patch =
            serde_json::from_str(&settings_patch("history_persist", "true").unwrap()).unwrap();
        assert_eq!(
            patch,
            Patch {
                history_persist: Some(Some(true)),
                ..Patch::default()
            }
        );
        let patch: Patch = serde_json::from_str(&settings_reset_patch("margin")).unwrap();
        assert_eq!(
            patch,
            Patch {
                margin: Some(None),
                ..Patch::default()
            }
        );
    }

    #[test]
    fn settings_text_names_the_value_and_its_source() {
        use crate::settings::{report, Overlay};
        use crate::theme::FileConfig;

        let config: FileConfig = toml::from_str("timeout_normal_ms = 6000\n").unwrap();
        let overlay = Overlay {
            margin: Some(4),
            motion: Some(false),
            ..Overlay::default()
        };
        let text = format_settings(&report(&config, &overlay), false);
        assert_eq!(
            text,
            "timeout_low_ms      4000   default\n\
             timeout_normal_ms   6000   config\n\
             history_max         100    default\n\
             history_persist     true   default\n\
             motion              false  override\n\
             margin              4      override"
        );

        // The margin reads auto while it follows the gaps; --json is the
        // report itself.
        let auto = format_settings(&report(&config, &Overlay::default()), false);
        assert!(auto.ends_with("margin              auto   default"));
        let json = format_settings(&report(&config, &overlay), true);
        let parsed: SettingsReport = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.margin.value, Some(4));
        assert_eq!(parsed.motion.source, SettingSource::Override);
    }

    #[test]
    fn history_command_is_list_or_clear() {
        assert_eq!(
            parse_history_args(&[]).unwrap(),
            HistoryArgs {
                clear: false,
                json: false,
                limit: None,
            }
        );
        assert_eq!(
            parse_history_args(&["--json", "--limit", "10"]).unwrap(),
            HistoryArgs {
                clear: false,
                json: true,
                limit: Some(10),
            }
        );
        assert_eq!(
            parse_history_args(&["--limit", "0", "--json"])
                .unwrap()
                .limit,
            Some(0)
        );
        assert!(parse_history_args(&["clear"]).unwrap().clear);
        assert!(parse_history_args(&["clear", "--json"]).is_err());
        assert!(parse_history_args(&["--limit"]).is_err());
        assert!(parse_history_args(&["--limit", "-1"]).is_err());
        assert!(parse_history_args(&["--limit", "2", "extra"]).is_err());
        assert!(parse_history_args(&["--json", "--json"]).is_err());
    }

    #[test]
    fn history_text_and_json_honor_the_limit() {
        use crate::history::{HistoryAction, HistoryEntry, HistoryIcon, HistoryIconKind};

        let entries = vec![
            HistoryEntry {
                id: 2,
                app_name: "Spotify".into(),
                icon: HistoryIcon {
                    kind: HistoryIconKind::Glyph,
                    value: String::new(),
                },
                summary: "Now playing".into(),
                body: "Jet Plane".into(),
                urgency: "normal".into(),
                timestamp: 1_700_000_000,
                actions: vec![HistoryAction {
                    key: "default".into(),
                    label: "Open".into(),
                }],
                dismissed: false,
            },
            HistoryEntry {
                id: 1,
                app_name: "Mail".into(),
                icon: HistoryIcon {
                    kind: HistoryIconKind::IconName,
                    value: "mail".into(),
                },
                summary: "New message".into(),
                body: String::new(),
                urgency: "critical".into(),
                timestamp: 1_700_000_100,
                actions: Vec::new(),
                dismissed: true,
            },
        ];
        assert_eq!(
            format_history(&entries, false, None),
            "2  Spotify  normal  1700000000  Now playing\n    Jet Plane\n1  Mail  critical dismissed  1700000100  New message"
        );
        assert_eq!(
            format_history(&entries, false, Some(1)),
            "2  Spotify  normal  1700000000  Now playing\n    Jet Plane"
        );
        assert_eq!(format_history(&entries, false, Some(0)), "");
        let json = format_history(&entries, true, Some(1));
        let parsed: Vec<HistoryEntry> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].id, 2);
        assert_eq!(format_history(&entries, true, Some(0)), "[]");
    }

    fn has_controls(text: &str) -> bool {
        text.chars()
            .any(|c| c.is_control() && c != '\n' && c != '\t')
    }

    #[test]
    fn terminal_escapes_are_stripped_whole() {
        // Title change (OSC 0, BEL and ST ends), colors, cursor moves,
        // an OSC 8 hyperlink, clipboard write, DCS, and 8-bit CSI.
        let hostile = "\u{1b}]0;pwned\u{7}A\u{1b}[31mB\u{1b}[0m\u{1b}[2J\u{1b}[HC\u{1b}]8;;https://evil\u{1b}\\link\u{1b}]8;;\u{1b}\\\u{1b}]52;c;Zm9v\u{7}D\u{1b}Pq#0\u{1b}\\E\u{9b}1mF\u{9d}2;t\u{9c}G";
        assert_eq!(terminal_safe(hostile, false), "ABClinkDEFG");
    }

    #[test]
    fn terminal_text_keeps_tabs_and_chosen_newlines() {
        assert_eq!(terminal_safe("a\tb\r\nc\u{7f}\u{0}d", true), "a\tb\ncd");
        assert_eq!(terminal_safe("a\nb", false), "a b");
        assert_eq!(terminal_safe("ok \u{202e}txt.exe", false), "ok txt.exe");
        assert_eq!(
            terminal_safe("a\u{200e}b\u{200f}c\u{061c}d\u{2067}e\u{2069}", false),
            "abcde"
        );
        assert_eq!(terminal_safe("héllo 🔔", false), "héllo 🔔");
        assert_eq!(terminal_safe("trailing \u{1b}", false), "trailing ");
        assert_eq!(terminal_safe("\u{1b}[12;", false), "");
    }

    #[test]
    fn history_text_never_carries_control_characters() {
        use crate::history::{HistoryEntry, HistoryIcon, HistoryIconKind};

        let entries = vec![HistoryEntry {
            id: 7,
            app_name: "\u{1b}]0;title\u{7}App".into(),
            icon: HistoryIcon {
                kind: HistoryIconKind::Glyph,
                value: String::new(),
            },
            summary: "Sum\u{1b}[2Jmary\nsecond".into(),
            body: "line one\n\u{1b}[31mline two\u{9b}0m".into(),
            urgency: "normal\u{7}".into(),
            timestamp: 1,
            actions: Vec::new(),
            dismissed: false,
        }];
        let text = format_history(&entries, false, None);
        assert!(!has_controls(&text), "{text:?}");
        assert_eq!(
            text,
            "7  App  normal  1  Summary second\n    line one\n    line two"
        );
        let json = format_history(&entries, true, None);
        assert!(!has_controls(&json), "{json:?}");
        let parsed: Vec<HistoryEntry> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, entries);
    }

    #[test]
    fn history_json_escapes_bidi_controls_and_round_trips() {
        use crate::history::{HistoryEntry, HistoryIcon, HistoryIconKind};

        let entries = vec![HistoryEntry {
            id: 8,
            app_name: "App\u{200f}".into(),
            icon: HistoryIcon {
                kind: HistoryIconKind::Glyph,
                value: String::new(),
            },
            summary: "invoice\u{202e}fdp.exe".into(),
            body: "\u{2066}a\u{2069}\u{200e}\u{061c}".into(),
            urgency: "normal".into(),
            timestamp: 1,
            actions: Vec::new(),
            dismissed: false,
        }];
        let json = format_history(&entries, true, None);
        assert!(!json.chars().any(is_bidi_control), "{json:?}");
        assert!(json.contains("\\u202e"));
        assert!(json.contains("\\u061c"));
        let parsed: Vec<HistoryEntry> = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed, entries);
        let text = format_history(&entries, false, None);
        assert!(!text.chars().any(is_bidi_control), "{text:?}");
        assert_eq!(text, "8  App  normal  1  invoicefdp.exe\n    a");
    }
}
