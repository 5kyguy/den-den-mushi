//! The panel's settings page.
//!
//! The pure half follows `panel.rs`: patch building, report parsing, and
//! the spin-commit decision are plain functions with tests, and the
//! widgets call them. The GUI half follows the rules editor: every value
//! shown is read from `Settings` and every change is written through
//! `SetSettings` on `com.skyguy.DenDenMushi`, so the page is one client
//! among many — `SettingsChanged` refreshes it when the CLI or another
//! dashboard moves a setting.
//!
//! Writes are write-through, with no Save button, like `SetRule`.
//! Switch rows commit on toggle. Spin rows commit on Enter or focus-out,
//! so typing does not write on every keystroke. An overridden row gets a
//! dot and a per-row reset that sends a `null` patch, which removes the
//! override and lets `config.toml` win again.

use crate::model::GLYPH_CHEVRON_LEFT;
use crate::panel_ui::PanelCall;
use crate::settings::{FieldReport, SettingSource, SettingsReport};
use gtk::prelude::*;
use gtk::{Align, Orientation};
use gtk4 as gtk;
use serde::Serialize;
use std::cell::Cell;
use std::rc::Rc;
use tokio::sync::mpsc::UnboundedSender;

/// The changeable fields, as the patch JSON names them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SettingKey {
    TimeoutLow,
    TimeoutNormal,
    HistoryMax,
    HistoryPersist,
    Motion,
    Margin,
}

impl SettingKey {
    /// The JSON field name, which is also the `config.toml` name.
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::TimeoutLow => "timeout_low_ms",
            Self::TimeoutNormal => "timeout_normal_ms",
            Self::HistoryMax => "history_max",
            Self::HistoryPersist => "history_persist",
            Self::Motion => "motion",
            Self::Margin => "margin",
        }
    }
}

/// A one-field `SetSettings` patch: `{"motion": false}`.
pub(crate) fn patch(key: SettingKey, value: impl Serialize) -> String {
    let mut object = serde_json::Map::new();
    let value = serde_json::to_value(value).expect("a settings value encodes");
    object.insert(key.as_str().into(), value);
    serde_json::to_string(&object).expect("a settings patch encodes")
}

/// A one-field reset: `{"motion": null}`. The override is removed and
/// `config.toml` wins again.
pub(crate) fn reset(key: SettingKey) -> String {
    let mut object = serde_json::Map::new();
    object.insert(key.as_str().into(), serde_json::Value::Null);
    serde_json::to_string(&object).expect("a settings patch encodes")
}

/// Parse the `Settings` report JSON. `None` when the daemon is gone or
/// sent something unparsable; the page then keeps what it had.
pub(crate) fn parse_report(json: &str) -> Option<SettingsReport> {
    serde_json::from_str(json).ok()
}

/// What a spin commit decided.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SpinCommit {
    /// Send this value.
    Set(i64),
    /// Send a `null` and follow `config.toml` again.
    Reset,
    /// Send nothing: the text is what is already running, or it is not a
    /// value at all and the widget is redrawn from the report.
    Keep,
}

/// Decide a spin commit from the typed text. `blank_resets` is the margin
/// row, where an empty value means "follow the gaps" again; on every
/// other row a blank is unparsable and keeps the running value. A parsed
/// value is clamped into the row range first, the same clamp the daemon
/// applies, so a typed edge value commits to what will actually run.
pub(crate) fn spin_commit(
    text: &str,
    known: Option<i64>,
    blank_resets: bool,
    low: i64,
    high: i64,
) -> SpinCommit {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return if blank_resets && known.is_some() {
            SpinCommit::Reset
        } else {
            SpinCommit::Keep
        };
    }
    match trimmed.parse::<i64>() {
        Ok(value) => {
            let value = value.clamp(low, high);
            if known == Some(value) {
                SpinCommit::Keep
            } else {
                SpinCommit::Set(value)
            }
        }
        Err(_) => SpinCommit::Keep,
    }
}

/// Put a spin back to the value it is running. `set_value` keeps the
/// spin's own value in step with the text, so the arrows step from what
/// is shown; only the margin row's blank state needs the text set
/// directly.
fn set_known(spin: &gtk::SpinButton, known: Option<i64>) {
    match known {
        Some(value) => spin.set_value(value as f64),
        None => spin.set_text(""),
    }
}

/// One row's unit hint. `Auto` is the margin row: "auto" while blank,
/// "px" once a value is set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HintKind {
    Off,
    Unit(&'static str),
    Auto,
}

/// One spin row: label, value, override dot, and per-row reset. The key,
/// range, and blank rule are baked into the row's commit handlers.
struct SpinRow {
    root: gtk::Box,
    spin: gtk::SpinButton,
    marker: gtk::Label,
    reset: gtk::Button,
    hint: gtk::Label,
    hint_kind: HintKind,
    /// The value the last report set. Commit decisions compare against
    /// it, and the echoes of a programmatic set are dropped by it.
    known: Rc<Cell<Option<i64>>>,
}

/// One switch row: label, switch, override dot, and per-row reset. The
/// key is baked into the switch's handler.
struct SwitchRow {
    root: gtk::Box,
    switch: gtk::Switch,
    marker: gtk::Label,
    reset: gtk::Button,
    known: Rc<Cell<bool>>,
}

pub(crate) struct SettingsPage {
    root: gtk::Box,
    back: gtk::Button,
    dnd: gtk::Switch,
    dnd_known: Rc<Cell<bool>>,
    timeout_low: SpinRow,
    timeout_normal: SpinRow,
    history_max: SpinRow,
    margin: SpinRow,
    history_persist: SwitchRow,
    motion: SwitchRow,
}

impl SettingsPage {
    pub(crate) fn new(calls: &UnboundedSender<PanelCall>) -> Self {
        let root = gtk::Box::new(Orientation::Vertical, 0);
        root.add_css_class("settings");

        // The back button returns to the notifications page; the panel
        // wires it to its stack.
        let back = gtk::Button::new();
        back.add_css_class("settings-back");
        let back_chevron = gtk::Label::new(Some(GLYPH_CHEVRON_LEFT));
        back_chevron.add_css_class("glyph");
        back_chevron.set_valign(Align::Center);
        let back_text = gtk::Label::new(Some("NOTIFICATIONS"));
        back_text.add_css_class("app");
        back_text.set_valign(Align::Center);
        let back_heading = gtk::Box::new(Orientation::Horizontal, 6);
        back_heading.append(&back_chevron);
        back_heading.append(&back_text);
        back.set_child(Some(&back_heading));

        let rows = gtk::Box::new(Orientation::Vertical, 0);
        rows.add_css_class("settings-list");

        let (dnd, dnd_known, dnd_row) = dnd_row(calls);

        let timeout_low = spin_row(
            calls,
            SpinSpec {
                title: "Timeout low",
                key: SettingKey::TimeoutLow,
                low: 1,
                high: 600_000,
                step: 500.0,
                blank_resets: false,
                hint: HintKind::Unit("ms"),
            },
        );
        let timeout_normal = spin_row(
            calls,
            SpinSpec {
                title: "Timeout normal",
                key: SettingKey::TimeoutNormal,
                low: 1,
                high: 600_000,
                step: 500.0,
                blank_resets: false,
                hint: HintKind::Unit("ms"),
            },
        );
        let history_max = spin_row(
            calls,
            SpinSpec {
                title: "History cap",
                key: SettingKey::HistoryMax,
                low: 0,
                high: 10_000,
                step: 10.0,
                blank_resets: false,
                hint: HintKind::Off,
            },
        );
        let margin = spin_row(
            calls,
            SpinSpec {
                title: "Screen margin",
                key: SettingKey::Margin,
                low: 0,
                high: 200,
                step: 1.0,
                blank_resets: true,
                hint: HintKind::Auto,
            },
        );
        let history_persist = switch_row(calls, "Keep history", SettingKey::HistoryPersist);
        let motion = switch_row(calls, "Animations", SettingKey::Motion);

        rows.append(&dnd_row);
        rows.append(&timeout_low.root);
        rows.append(&timeout_normal.root);
        rows.append(&history_max.root);
        rows.append(&history_persist.root);
        rows.append(&motion.root);
        rows.append(&margin.root);
        root.append(&back);
        root.append(&rows);

        Self {
            root,
            back,
            dnd,
            dnd_known,
            timeout_low,
            timeout_normal,
            history_max,
            margin,
            history_persist,
            motion,
        }
    }

    pub(crate) fn root(&self) -> &gtk::Box {
        &self.root
    }

    /// The back button, which the panel wires to its page stack.
    pub(crate) fn back(&self) -> &gtk::Button {
        &self.back
    }

    /// Follow the report and the do-not-disturb state. Programmatic sets
    /// are dropped by the rows' `known` cells, so this never writes.
    pub(crate) fn update(&self, report: &SettingsReport, dnd: bool) {
        self.dnd_known.set(dnd);
        self.dnd.set_active(dnd);
        self.apply_spin(
            &self.timeout_low,
            Some(report.timeout_low_ms.value as i64),
            report.timeout_low_ms.source,
        );
        self.apply_spin(
            &self.timeout_normal,
            Some(report.timeout_normal_ms.value as i64),
            report.timeout_normal_ms.source,
        );
        self.apply_spin(
            &self.history_max,
            Some(report.history_max.value as i64),
            report.history_max.source,
        );
        self.apply_spin(
            &self.margin,
            report.margin.value.map(i64::from),
            report.margin.source,
        );
        self.apply_switch(&self.history_persist, &report.history_persist);
        self.apply_switch(&self.motion, &report.motion);
    }

    fn apply_spin(&self, row: &SpinRow, value: Option<i64>, source: SettingSource) {
        row.known.set(value);
        set_known(&row.spin, value);
        let overridden = source == SettingSource::Override;
        row.marker.set_visible(overridden);
        row.reset.set_visible(overridden);
        match row.hint_kind {
            HintKind::Off => row.hint.set_visible(false),
            HintKind::Unit(unit) => {
                row.hint.set_text(unit);
                row.hint.set_visible(true);
            }
            HintKind::Auto => {
                row.hint
                    .set_text(if value.is_some() { "px" } else { "auto" });
                row.hint.set_visible(true);
            }
        }
    }

    fn apply_switch(&self, row: &SwitchRow, field: &FieldReport<bool>) {
        row.known.set(field.value);
        row.switch.set_active(field.value);
        let overridden = field.source == SettingSource::Override;
        row.marker.set_visible(overridden);
        row.reset.set_visible(overridden);
    }
}

/// The do-not-disturb row. Not an overlay field, so it has no dot and no
/// reset: it writes through `SetDoNotDisturb`, the same call the header
/// switch makes, and is refreshed from the same state.
fn dnd_row(calls: &UnboundedSender<PanelCall>) -> (gtk::Switch, Rc<Cell<bool>>, gtk::Box) {
    let label = gtk::Label::new(Some("Do not disturb"));
    label.add_css_class("setting-label");
    label.set_halign(Align::Start);
    label.set_hexpand(true);
    label.set_xalign(0.0);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);

    let switch = gtk::Switch::new();
    switch.set_valign(Align::Center);
    switch.set_halign(Align::End);

    let known = Rc::new(Cell::new(false));
    let toggle_calls = calls.clone();
    let toggle_known = Rc::clone(&known);
    switch.connect_active_notify(move |switch| {
        if switch.is_active() == toggle_known.get() {
            return;
        }
        let _ = toggle_calls.send(PanelCall::SetDoNotDisturb(switch.is_active()));
    });

    let root = gtk::Box::new(Orientation::Horizontal, 6);
    root.add_css_class("setting-line");
    root.append(&label);
    root.append(&switch);
    (switch, known, root)
}

/// One spin row's fixed shape: its field, its range, and how it hints.
/// The range mirrors the daemon's clamp for the field, so a typed edge
/// value commits to what will actually run.
struct SpinSpec {
    title: &'static str,
    key: SettingKey,
    low: i64,
    high: i64,
    step: f64,
    /// The margin row's blank text, which follows the gaps again.
    blank_resets: bool,
    hint: HintKind,
}

fn spin_row(calls: &UnboundedSender<PanelCall>, spec: SpinSpec) -> SpinRow {
    let SpinSpec {
        title,
        key,
        low,
        high,
        step,
        blank_resets,
        hint: hint_kind,
    } = spec;
    let label = gtk::Label::new(Some(title));
    label.add_css_class("setting-label");
    label.set_halign(Align::Start);
    label.set_hexpand(true);
    label.set_xalign(0.0);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);

    let marker = gtk::Label::new(Some("•"));
    marker.add_css_class("setting-dot");
    marker.set_valign(Align::Center);
    marker.set_visible(false);

    let spin = gtk::SpinButton::with_range(low as f64, high as f64, step);
    spin.add_css_class("setting-value");
    spin.set_valign(Align::Center);
    spin.set_halign(Align::End);
    spin.set_width_chars(6);
    spin.set_increments(step, step * 10.0);
    spin.set_numeric(!blank_resets);

    let hint = gtk::Label::new(None);
    hint.add_css_class("setting-hint");
    hint.set_valign(Align::Center);
    hint.set_visible(false);

    let reset_button = gtk::Button::with_label("reset");
    reset_button.add_css_class("setting-reset");
    reset_button.set_valign(Align::Center);
    reset_button.set_visible(false);

    let known = Rc::new(Cell::new(None));
    let reset_key = key;
    let reset_calls = calls.clone();
    reset_button.connect_clicked(move |_| {
        let _ = reset_calls.send(PanelCall::SetSettings(reset(reset_key)));
    });

    // Enter and focus-out commit; every other change stays pending in the
    // text. A commit that keeps the running value redraws it.
    let enter_known = Rc::clone(&known);
    let enter_calls = calls.clone();
    spin.connect_activate(move |spin| {
        commit_spin(
            spin,
            &enter_known,
            &enter_calls,
            key,
            blank_resets,
            low,
            high,
        );
    });
    let focus_known = Rc::clone(&known);
    let focus_calls = calls.clone();
    let focus_spin = spin.clone();
    let focus = gtk::EventControllerFocus::new();
    focus.connect_leave(move |_| {
        commit_spin(
            &focus_spin,
            &focus_known,
            &focus_calls,
            key,
            blank_resets,
            low,
            high,
        );
    });
    spin.add_controller(focus);

    let root = gtk::Box::new(Orientation::Horizontal, 6);
    root.add_css_class("setting-line");
    root.append(&label);
    root.append(&marker);
    root.append(&spin);
    root.append(&hint);
    root.append(&reset_button);

    SpinRow {
        root,
        spin,
        marker,
        reset: reset_button,
        hint,
        hint_kind,
        known,
    }
}

/// Commit a spin: parse the text against what is running and send the
/// patch, or redraw the running value when nothing should be sent.
fn commit_spin(
    spin: &gtk::SpinButton,
    known: &Rc<Cell<Option<i64>>>,
    calls: &UnboundedSender<PanelCall>,
    key: SettingKey,
    blank_resets: bool,
    low: i64,
    high: i64,
) {
    let running = known.get();
    match spin_commit(&spin.text(), running, blank_resets, low, high) {
        SpinCommit::Set(value) => {
            let _ = calls.send(PanelCall::SetSettings(patch(key, value)));
        }
        SpinCommit::Reset => {
            let _ = calls.send(PanelCall::SetSettings(reset(key)));
        }
        SpinCommit::Keep => set_known(spin, running),
    }
}

fn switch_row(calls: &UnboundedSender<PanelCall>, title: &str, key: SettingKey) -> SwitchRow {
    let label = gtk::Label::new(Some(title));
    label.add_css_class("setting-label");
    label.set_halign(Align::Start);
    label.set_hexpand(true);
    label.set_xalign(0.0);
    label.set_ellipsize(gtk::pango::EllipsizeMode::End);

    let marker = gtk::Label::new(Some("•"));
    marker.add_css_class("setting-dot");
    marker.set_valign(Align::Center);
    marker.set_visible(false);

    let switch = gtk::Switch::new();
    switch.set_valign(Align::Center);
    switch.set_halign(Align::End);

    let reset_button = gtk::Button::with_label("reset");
    reset_button.add_css_class("setting-reset");
    reset_button.set_valign(Align::Center);
    reset_button.set_visible(false);

    let known = Rc::new(Cell::new(false));
    let toggle_calls = calls.clone();
    let toggle_known = Rc::clone(&known);
    switch.connect_active_notify(move |switch| {
        if switch.is_active() == toggle_known.get() {
            return;
        }
        let _ = toggle_calls.send(PanelCall::SetSettings(patch(key, switch.is_active())));
    });

    let reset_key = key;
    let reset_calls = calls.clone();
    reset_button.connect_clicked(move |_| {
        let _ = reset_calls.send(PanelCall::SetSettings(reset(reset_key)));
    });

    let root = gtk::Box::new(Orientation::Horizontal, 6);
    root.add_css_class("setting-line");
    root.append(&label);
    root.append(&marker);
    root.append(&switch);
    root.append(&reset_button);

    SwitchRow {
        root,
        switch,
        marker,
        reset: reset_button,
        known,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{report, Overlay};
    use crate::theme::FileConfig;

    #[test]
    fn patches_carry_one_field() {
        assert_eq!(patch(SettingKey::Motion, false), r#"{"motion":false}"#);
        assert_eq!(
            patch(SettingKey::TimeoutNormal, 9_000i64),
            r#"{"timeout_normal_ms":9000}"#
        );
        assert_eq!(patch(SettingKey::Margin, 12i32), r#"{"margin":12}"#);
        assert_eq!(
            patch(SettingKey::HistoryPersist, true),
            r#"{"history_persist":true}"#
        );
        assert_eq!(patch(SettingKey::HistoryMax, 0i64), r#"{"history_max":0}"#);
    }

    #[test]
    fn resets_null_one_field() {
        assert_eq!(reset(SettingKey::Margin), r#"{"margin":null}"#);
        assert_eq!(reset(SettingKey::Motion), r#"{"motion":null}"#);
        assert_eq!(reset(SettingKey::TimeoutLow), r#"{"timeout_low_ms":null}"#);
        // A patch and a reset parse back into the tri-state Patch.
        let set: crate::settings::Patch =
            serde_json::from_str(&patch(SettingKey::Motion, false)).unwrap();
        assert_eq!(set.motion, Some(Some(false)));
        let cleared: crate::settings::Patch =
            serde_json::from_str(&reset(SettingKey::Motion)).unwrap();
        assert_eq!(cleared.motion, Some(None));
    }

    #[test]
    fn the_report_round_trips_for_the_page() {
        let config: FileConfig = toml::from_str("timeout_normal_ms = 6000\n").unwrap();
        let overlay = Overlay {
            margin: Some(4),
            ..Overlay::default()
        };
        let text = serde_json::to_string(&report(&config, &overlay)).unwrap();
        let parsed = parse_report(&text).expect("report parses");
        assert_eq!(parsed.timeout_normal_ms.value, 6_000);
        assert_eq!(parsed.timeout_normal_ms.source, SettingSource::Config);
        assert_eq!(parsed.margin.value, Some(4));
        assert_eq!(parsed.margin.source, SettingSource::Override);
        assert!(parsed.motion.value);
        assert_eq!(parsed.motion.source, SettingSource::Default);
        assert_eq!(parsed.history_max.value, crate::theme::DEFAULT_HISTORY_MAX);
        assert!(parse_report("{bad json").is_none());
        assert!(parse_report("{}").is_none());
    }

    #[test]
    fn spin_commits_set_reset_and_keep() {
        use SpinCommit::{Keep, Reset, Set};
        let span = (1i64, 600_000i64);
        // A new value, and one typed back exactly as it runs.
        assert_eq!(
            spin_commit("9000", Some(5_000), false, span.0, span.1),
            Set(9_000)
        );
        assert_eq!(
            spin_commit("5000", Some(5_000), false, span.0, span.1),
            Keep
        );
        // Typed values are clamped into the row range, the same clamp the
        // daemon applies.
        assert_eq!(
            spin_commit("99999999", Some(5_000), false, span.0, span.1),
            Set(600_000)
        );
        assert_eq!(spin_commit("0", Some(5_000), false, span.0, span.1), Set(1));
        assert_eq!(spin_commit("-3", None, true, 0, 200), Set(0));
        // Blank keeps on a plain row, resets the margin row's override,
        // and keeps an already-blank margin row.
        assert_eq!(spin_commit("", Some(5_000), false, span.0, span.1), Keep);
        assert_eq!(spin_commit("   ", None, false, 0, 200), Keep);
        assert_eq!(spin_commit("", Some(8), true, 0, 200), Reset);
        assert_eq!(spin_commit("", None, true, 0, 200), Keep);
        // Unparsable text keeps the running value.
        assert_eq!(spin_commit("eight", Some(8), true, 0, 200), Keep);
        assert_eq!(spin_commit("8px", Some(8), true, 0, 200), Keep);
    }
}
