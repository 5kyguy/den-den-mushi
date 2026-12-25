//! org.freedesktop.Notifications on the session bus, and the daemon's own
//! control interface under a separate name, `com.skyguy.DenDenMushi`.
//!
//! The two names are held by two connections, so a caller that only knows
//! `org.freedesktop.Notifications` cannot reach the control object.
//!
//! The GTK thread never runs inside a D-Bus method. Notifications cross
//! to the UI on a channel, and clicks come back the same way.

use crate::history::{HistoryLog, HistoryWriter};
use crate::model::{
    decode_image_data, expire_ms, glyph_for, is_battery, pair_actions, parse_exec_argv, IconSource,
    Note, Urgency, VisibleCards, REASON_CLOSED, REASON_DISMISSED,
};
use crate::rules::{self, AppRule, RuleSet, RuleTimeout};
use crate::theme::{self, Settings};
use futures_util::StreamExt;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use zbus::fdo::RequestNameFlags;
use zbus::object_server::SignalContext;
use zbus::zvariant::{OwnedValue, Value};
use zbus::{interface, Connection, ConnectionBuilder, MatchRule, MessageStream, MessageType};

/// The freedesktop notification server name and object.
pub const NOTIFICATIONS_NAME: &str = "org.freedesktop.Notifications";
pub const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
/// The control interface: its own bus name and object.
pub const CONTROL_NAME: &str = "com.skyguy.DenDenMushi";
pub const CONTROL_PATH: &str = "/com/skyguy/DenDenMushi";

// `Note` is the event payload. Boxing it would only exist to satisfy the lint.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum UiEvent {
    Upsert(Note),
    Dismiss {
        id: u32,
    },
    ReloadTheme,
    /// `den-den-mushi panel` asked the overlay to show or hide.
    TogglePanel,
    /// Settings changed at runtime. The overlay re-reads the shared
    /// settings for insets and motion.
    SettingsChanged,
    /// Latest history, rules, and do-not-disturb, from the control API.
    PanelState {
        history_json: String,
        rules_json: String,
        dnd: bool,
    },
}

#[derive(Debug)]
pub enum UiCommand {
    Closed {
        id: u32,
        reason: u32,
    },
    Action {
        id: u32,
        key: String,
    },
    /// The do-not-disturb file changed outside `SetDoNotDisturb`.
    SetDoNotDisturb(bool),
    /// The settings overlay file changed outside the control API.
    ApplyOverlay(crate::settings::Overlay),
}

#[derive(Debug, PartialEq, Eq)]
enum OutSignal {
    Closed { id: u32, reason: u32 },
    Action { id: u32, key: String },
    HistoryChanged,
    RulesChanged,
    SettingsChanged,
}

struct Inner {
    next_id: u32,
    active: HashMap<u32, Note>,
    order: VisibleCards,
}

/// State shared by the freedesktop server and the control interface.
///
/// Dismiss, invoke, and do-not-disturb all go through here, whether the
/// caller is the CLI, a card click, or a later control dashboard.
struct Shared {
    inner: Mutex<Inner>,
    history: Arc<Mutex<HistoryLog>>,
    /// Saves `history` off the bus threads. Every change goes through it.
    history_writer: HistoryWriter,
    rules: Mutex<RuleSet>,
    /// `rules.toml`. Empty in tests that do not persist rules.
    /// `config.toml` is never written.
    rules_path: PathBuf,
    dnd: Arc<AtomicBool>,
    /// The startup `config.toml`. Runtime overlay changes are merged onto
    /// it, so the effective settings are always overlay > config >
    /// default. The file itself is not re-read.
    config: crate::theme::FileConfig,
    /// Live settings. The timeouts are read when a notification arrives,
    /// motion and margin by the overlay per frame, from this one copy.
    settings: Arc<RwLock<Settings>>,
    ui_tx: std::sync::mpsc::Sender<UiEvent>,
    signal_tx: tokio::sync::mpsc::UnboundedSender<OutSignal>,
    /// Runs an `r2-d2-exec-argv` program that passed the allowlist.
    launcher: crate::exec::Launcher,
}

pub struct NotificationService {
    shared: Arc<Shared>,
}

struct Controller {
    shared: Arc<Shared>,
}

impl NotificationService {
    // Freedesktop `Notify` has this many arguments; the signature is fixed.
    #[allow(clippy::too_many_arguments)]
    fn deliver(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: Vec<String>,
        hints: Hints,
        expire_timeout: i32,
    ) -> u32 {
        let Hints {
            values: hints,
            image,
        } = hints;
        let app_name = clamp(app_name, 256);
        let summary = clamp(summary, 4_000);
        let body = clamp(body, 8_000);
        let urgency = hint_urgency(&hints);
        let resident = hint_bool(&hints, "resident");
        let transient = hint_flag(&hints, "transient");
        let category = hint_string(&hints, "category").unwrap_or_default();
        let battery = is_battery(&category, &app_name, &summary, &body);
        let glyph_hint = hint_string(&hints, "r2-d2-glyph");
        let (action_pairs, mut has_default) = pair_actions(&actions);
        // With no allowlist the hint is ignored outright: it neither runs
        // nor makes the card clickable.
        let exec = if self.shared.config.exec_allowlist.is_empty() {
            None
        } else {
            hint_string(&hints, "r2-d2-exec-argv")
                .and_then(|value| parse_exec_argv(&value))
                .filter(|argv| crate::exec::check(argv, &self.shared.config.exec_allowlist).is_ok())
        };
        let stack_tag = stack_tag_from(&hints);
        if exec.is_some() {
            has_default = true;
        }
        let stored_app = if app_name.is_empty() {
            "notify".to_string()
        } else {
            app_name.clone()
        };
        let (low_timeout, normal_timeout) = {
            let settings = self.shared.settings.read().expect("settings");
            (settings.timeout_low_ms, settings.timeout_normal_ms)
        };
        let expire = expire_ms(
            expire_timeout,
            urgency,
            resident,
            low_timeout,
            normal_timeout,
        );
        let rule = self.shared.rule_for(&stored_app);
        let delivery = rules::apply_rule(
            self.shared.dnd.load(Ordering::SeqCst),
            &stored_app,
            urgency,
            expire,
            rule.as_ref(),
        );
        let suppressed = !delivery.show_popup;
        let muted = rule.is_some_and(|rule| rule.muted);
        let mut guard = self.shared.inner.lock().expect("notification map");
        // History is locked only to choose an id. A saved id is not free, so a
        // new notification cannot overwrite that entry. A live replaces_id is
        // the same notification and keeps its id. A stack tag
        // (`x-dunst-stack-tag` or `x-canonical-private-synchronous`) does
        // the same when that app already has the tag on screen.
        let id = {
            let history = self.shared.history.lock().expect("history");
            if suppressed {
                guard.allocate(replaces_id, &history)
            } else if replaces_id != 0 && guard.active.contains_key(&replaces_id) {
                replaces_id
            } else if let Some(existing) = stack_tag
                .as_deref()
                .and_then(|tag| guard.stack_owner(&stored_app, tag))
            {
                existing
            } else {
                guard.allocate(0, &history)
            }
        };
        let note = Note {
            id,
            app_name: stored_app.clone(),
            summary,
            body,
            icon: icon_from_hints(app_icon, image, &hints),
            glyph_fallback: glyph_for(&app_name, "", battery, urgency, glyph_hint.as_deref()),
            actions: action_pairs,
            has_default,
            urgency,
            battery,
            expire_ms: delivery.expire_ms,
            exec,
            stack_tag: stack_tag.clone(),
            created_unix: std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_secs() as i64)
                .unwrap_or(0),
        };
        if suppressed {
            drop(guard);
            let why = if muted { "muted" } else { "do not disturb" };
            eprintln!("den-den-mushi: suppressed id={id} app={stored_app} ({why})");
            // Received, then closed immediately. Keep it in history as dismissed.
            // `transient` is an explicit request not to keep the notification.
            if !transient {
                self.shared.remember(&note, &actions, true);
            }
            let _ = self.shared.signal_tx.send(OutSignal::Closed {
                id,
                reason: REASON_DISMISSED,
            });
            return id;
        }

        eprintln!(
            "den-den-mushi: notify id={id} app={} urgency={:?}",
            note.app_name, note.urgency
        );
        guard.upsert(note.clone());
        drop(guard);
        if !transient {
            self.shared.remember(&note, &actions, false);
        }
        let _ = self.shared.ui_tx.send(UiEvent::Upsert(for_display(note)));
        id
    }

    /// `Notify` with hints as a plain map, for tests. `image-data` in the
    /// map is not read: that path is covered through [`Hints`] itself.
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        expire_timeout: i32,
    ) -> u32 {
        let hints = Hints {
            values: hints,
            image: None,
        };
        self.deliver(
            app_name,
            replaces_id,
            app_icon,
            summary,
            body,
            actions,
            hints,
            expire_timeout,
        )
    }
}

#[interface(name = "org.freedesktop.Notifications")]
impl NotificationService {
    // Freedesktop `Notify` has this many arguments; the signature is fixed.
    #[allow(clippy::too_many_arguments)]
    #[zbus(name = "Notify")]
    fn notify_bus(
        &self,
        app_name: &str,
        replaces_id: u32,
        app_icon: &str,
        summary: &str,
        body: &str,
        actions: Vec<String>,
        hints: Hints,
        expire_timeout: i32,
    ) -> u32 {
        self.deliver(
            app_name,
            replaces_id,
            app_icon,
            summary,
            body,
            actions,
            hints,
            expire_timeout,
        )
    }

    fn close_notification(&self, id: u32) {
        eprintln!("den-den-mushi: close id={id}");
        self.shared.close(id, REASON_CLOSED);
    }

    fn get_capabilities(&self) -> Vec<String> {
        vec![
            "actions".into(),
            "body".into(),
            "body-markup".into(),
            "icon-static".into(),
        ]
    }

    fn get_server_information(&self) -> (String, String, String, String) {
        (
            "den-den-mushi".into(),
            "skyguy".into(),
            env!("CARGO_PKG_VERSION").into(),
            "1.2".into(),
        )
    }

    #[zbus(signal)]
    async fn notification_closed(
        ctxt: &SignalContext<'_>,
        id: u32,
        reason: u32,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn action_invoked(
        ctxt: &SignalContext<'_>,
        id: u32,
        action_key: &str,
    ) -> zbus::Result<()>;
}

/// Control API for the CLI and a future dashboard.
///
/// One object on the session bus: interface `com.skyguy.DenDenMushi` at
/// `/com/skyguy/DenDenMushi`, under its own bus name
/// `com.skyguy.DenDenMushi`. It is not reachable through
/// `org.freedesktop.Notifications`. `DoNotDisturb` is a property.
///
/// The interface is unauthenticated, so nothing here runs a notification's
/// `r2-d2-exec-argv` program: `Invoke` and `InvokeHistory` only signal.
/// `SetDoNotDisturb` writes it and emits `PropertiesChanged` when it changes.
/// History methods are the same object: a dashboard calls `History`,
/// `ClearHistory`, `RemoveHistory`, and `InvokeHistory`, and listens for
/// `HistoryChanged`.
#[interface(name = "com.skyguy.DenDenMushi")]
impl Controller {
    /// Close the newest visible card, or every card when `all` is true.
    ///
    /// Each card emits `NotificationClosed` with reason 2 (dismissed by the user).
    fn dismiss(&self, all: bool) {
        self.shared.dismiss(all);
    }

    /// Run the newest card's default action when it has one, then close it.
    ///
    /// Never runs `r2-d2-exec-argv`: that needs a click on the card. A card
    /// that offered `default` emits `ActionInvoked` with that key,
    /// then `NotificationClosed` with reason 2. A card that did not is only
    /// dismissed, with that same close reason and no action signal.
    fn invoke(&self) {
        self.shared.invoke_newest();
    }

    /// Set do not disturb. Emits `PropertiesChanged` for `DoNotDisturb` when
    /// the value changes.
    #[zbus(name = "SetDoNotDisturb")]
    async fn set_do_not_disturb(&self, on: bool, #[zbus(signal_context)] ctxt: SignalContext<'_>) {
        publish_dnd(self, on, &ctxt).await;
    }

    /// Read-only view of do not disturb. Changes are signaled on
    /// `org.freedesktop.DBus.Properties.PropertiesChanged`.
    #[zbus(property)]
    fn do_not_disturb(&self) -> bool {
        self.shared.dnd.load(Ordering::SeqCst)
    }

    fn get_do_not_disturb(&self) -> bool {
        self.do_not_disturb()
    }

    fn reload_theme(&self) {
        let _ = self.shared.ui_tx.send(UiEvent::ReloadTheme);
    }

    fn visible(&self) -> Vec<u32> {
        let mut ids: Vec<u32> = self
            .shared
            .inner
            .lock()
            .expect("notification map")
            .active
            .keys()
            .copied()
            .collect();
        ids.sort_unstable();
        ids
    }

    /// Saved notifications, newest first, as a JSON array.
    ///
    /// Image pixel data is not included. A dashboard calls this, then
    /// `ClearHistory`, `RemoveHistory`, or `InvokeHistory`.
    fn history(&self) -> String {
        self.shared.history.lock().expect("history").to_json()
    }

    fn clear_history(&self) {
        self.shared.clear_history();
    }

    fn remove_history(&self, id: u32) {
        self.shared.remove_history(id);
    }

    /// Default action for a notification that is still on screen.
    ///
    /// The sender is still waiting on that id, so this emits `ActionInvoked`
    /// with key `default` when the card offered one, then closes it. A card
    /// with no default action is only dismissed. An id that is only in
    /// history is left alone: the app was already told the notification closed.
    /// Never runs `r2-d2-exec-argv`: that needs a click on the card.
    fn invoke_history(&self, id: u32) {
        self.shared.invoke_history(id);
    }

    /// Show or hide the notification panel.
    fn toggle_panel(&self) {
        eprintln!("den-den-mushi: toggle panel");
        let _ = self.shared.ui_tx.send(UiEvent::TogglePanel);
    }

    /// The changeable settings, effective values with their sources, as
    /// JSON: `{"timeout_low_ms": {"value": 4000, "source": "default"}, ...}`.
    ///
    /// The source is `default`, `config`, or `override`. `namespace` is
    /// not reported: it cannot change at runtime.
    fn settings(&self) -> zbus::fdo::Result<String> {
        let overlay = theme::settings_path()
            .map(|path| crate::settings::load_overlay(&path))
            .unwrap_or_default();
        let report = crate::settings::report(&self.shared.config, &overlay);
        serde_json::to_string(&report).map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
    }

    /// Patch the runtime settings.
    ///
    /// The argument is a JSON object of the changeable fields: a field
    /// absent from it is unchanged, `null` resets it to the `config.toml`
    /// value, and a value overrides it. Unknown fields — `namespace`
    /// included — and values of the wrong type are rejected. The merged
    /// overlay is written to `settings.json` and applied live.
    /// `SettingsChanged` is emitted when the running settings change.
    fn set_settings(&self, json: &str) -> zbus::fdo::Result<()> {
        let patch: crate::settings::Patch = serde_json::from_str(json).map_err(|error| {
            zbus::fdo::Error::InvalidArgs(format!("bad settings patch: {error}"))
        })?;
        self.shared
            .patch_settings(&patch)
            .map_err(zbus::fdo::Error::Failed)?;
        Ok(())
    }

    /// Saved per-app rules as a JSON array.
    ///
    /// Apps with no rule are not listed. The panel treats those as mute off,
    /// timeout `default`, bypass off.
    fn rules(&self) -> String {
        self.shared.rules_json()
    }

    /// Replace the rule for `app`.
    ///
    /// `timeout` is `default`, `5s`, `10s`, or `sticky`. A rule that is mute
    /// off, timeout `default`, and bypass off is deleted. The new list is
    /// written to `rules.toml`. `config.toml` is left untouched.
    /// `RulesChanged` is emitted when the list changes.
    fn set_rule(
        &self,
        app: &str,
        muted: bool,
        timeout: &str,
        bypass_dnd: bool,
    ) -> zbus::fdo::Result<()> {
        if app.trim().is_empty() {
            return Err(zbus::fdo::Error::InvalidArgs("app name is empty".into()));
        }
        let timeout = RuleTimeout::parse(timeout).ok_or_else(|| {
            zbus::fdo::Error::InvalidArgs("timeout must be default, 5s, 10s, or sticky".into())
        })?;
        self.shared
            .set_rule(AppRule {
                app: app.to_string(),
                muted,
                timeout,
                bypass_dnd,
            })
            .map_err(zbus::fdo::Error::Failed)
    }

    #[zbus(signal)]
    async fn history_changed(ctxt: &SignalContext<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn rules_changed(ctxt: &SignalContext<'_>) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn settings_changed(ctxt: &SignalContext<'_>) -> zbus::Result<()>;
}

#[zbus::proxy(
    interface = "com.skyguy.DenDenMushi",
    default_service = "com.skyguy.DenDenMushi",
    default_path = "/com/skyguy/DenDenMushi"
)]
pub trait Control {
    fn dismiss(&self, all: bool) -> zbus::Result<()>;
    fn invoke(&self) -> zbus::Result<()>;
    fn set_do_not_disturb(&self, on: bool) -> zbus::Result<()>;
    #[zbus(property)]
    fn do_not_disturb(&self) -> zbus::Result<bool>;
    fn get_do_not_disturb(&self) -> zbus::Result<bool>;
    fn reload_theme(&self) -> zbus::Result<()>;
    fn visible(&self) -> zbus::Result<Vec<u32>>;
    fn history(&self) -> zbus::Result<String>;
    fn clear_history(&self) -> zbus::Result<()>;
    fn remove_history(&self, id: u32) -> zbus::Result<()>;
    fn invoke_history(&self, id: u32) -> zbus::Result<()>;
    fn toggle_panel(&self) -> zbus::Result<()>;
    fn settings(&self) -> zbus::Result<String>;
    fn set_settings(&self, json: &str) -> zbus::Result<()>;
    fn rules(&self) -> zbus::Result<String>;
    fn set_rule(&self, app: &str, muted: bool, timeout: &str, bypass_dnd: bool)
        -> zbus::Result<()>;

    #[zbus(signal)]
    fn history_changed(&self) -> zbus::Result<()>;

    #[zbus(signal)]
    fn rules_changed(&self) -> zbus::Result<()>;

    #[zbus(signal)]
    fn settings_changed(&self) -> zbus::Result<()>;
}

impl Inner {
    /// Next id that is neither on screen nor already saved.
    fn allocate(&mut self, preferred: u32, history: &HistoryLog) -> u32 {
        let free = |inner: &Inner, id: u32| {
            id != 0 && !inner.active.contains_key(&id) && !history.contains_id(id)
        };
        if preferred != 0 && free(self, preferred) {
            return preferred;
        }
        loop {
            let id = self.next_id;
            self.next_id = self.next_id.wrapping_add(1).max(1);
            if free(self, id) {
                return id;
            }
        }
    }

    fn upsert(&mut self, note: Note) {
        let id = note.id;
        self.order.insert_new(id);
        self.active.insert(id, note);
    }

    fn remove(&mut self, id: u32) -> Option<Note> {
        self.order.remove(id);
        self.active.remove(&id)
    }

    fn newest(&self) -> Option<u32> {
        self.order.newest()
    }

    fn dismiss(&mut self, all: bool) -> Vec<u32> {
        let ids = self.order.dismiss(all);
        for id in &ids {
            self.active.remove(id);
        }
        ids
    }

    /// Open card with this app and stack tag, if one is showing.
    fn stack_owner(&self, app: &str, tag: &str) -> Option<u32> {
        if tag.is_empty() {
            return None;
        }
        self.active.iter().find_map(|(id, note)| {
            (note.app_name == app && note.stack_tag.as_deref() == Some(tag)).then_some(*id)
        })
    }
}

impl Shared {
    /// `next_id` starts at one past the highest saved id so a restart cannot
    /// hand out an id that history still uses.
    #[allow(clippy::too_many_arguments)]
    fn with_history(
        history: HistoryLog,
        config: crate::theme::FileConfig,
        settings: Arc<RwLock<Settings>>,
        rules: RuleSet,
        rules_path: PathBuf,
        dnd: Arc<AtomicBool>,
        ui_tx: std::sync::mpsc::Sender<UiEvent>,
        signal_tx: tokio::sync::mpsc::UnboundedSender<OutSignal>,
    ) -> Self {
        let next_id = history.next_id_seed();
        let history = Arc::new(Mutex::new(history));
        Self {
            inner: Mutex::new(Inner {
                next_id,
                active: HashMap::new(),
                order: VisibleCards::default(),
            }),
            history_writer: HistoryWriter::spawn(Arc::clone(&history)),
            history,
            rules: Mutex::new(rules),
            rules_path,
            dnd,
            config,
            settings,
            ui_tx,
            signal_tx,
            launcher: Arc::new(crate::exec::spawn),
        }
    }

    /// Follow a new overlay, typically because `settings.json` changed on
    /// disk: rebuild the effective settings from the startup config and
    /// apply them. `config.toml` itself is not re-read. Returns whether
    /// entries were dropped from the saved history list.
    fn apply_overlay(&self, overlay: crate::settings::Overlay) -> bool {
        let next = Settings::from_config(self.config.clone(), &overlay);
        self.apply_settings(next)
    }

    /// A `SetSettings` patch: merge it onto the overlay file, store the
    /// file, and apply the result. The file is the one source of truth
    /// for overrides, so a patch lands there and the running settings
    /// follow it through the same path a hand edit takes. A patch that
    /// moves no override touches nothing. Returns whether the running
    /// settings changed.
    fn patch_settings(&self, patch: &crate::settings::Patch) -> Result<bool, String> {
        let path = theme::settings_path().ok_or_else(|| theme::no_state_dir().to_string())?;
        let mut overlay = crate::settings::load_overlay(&path);
        if !patch.apply(&mut overlay) {
            return Ok(false);
        }
        crate::settings::store_overlay(&path, &overlay)?;
        let next = Settings::from_config(self.config.clone(), &overlay);
        Ok(self.apply_settings_inner(next).0)
    }

    /// Apply new settings at runtime. Returns whether entries were
    /// dropped from the saved history list.
    fn apply_settings(&self, next: Settings) -> bool {
        self.apply_settings_inner(next).1
    }

    /// The apply itself. Returns whether the running settings changed and
    /// whether entries were dropped from the saved history list.
    ///
    /// The shared copy is replaced, the history cap and the persistence
    /// switch move to it right away, and the overlay is told to re-read
    /// its insets and motion. Applying the settings that are already in
    /// place does nothing, so repeated calls are safe. `namespace` is
    /// load-time only: a different one in `next` is ignored, because the
    /// r2-d2 blur rule matches the namespace the daemon started with.
    fn apply_settings_inner(&self, mut next: Settings) -> (bool, bool) {
        let history_max = next.history_max;
        let history_persist = next.history_persist;
        {
            let mut guard = self.settings.write().expect("settings");
            next.namespace = guard.namespace.clone();
            if *guard == next {
                return (false, false);
            }
            *guard = next;
        }
        let trimmed = {
            let mut history = self.history.lock().expect("history");
            let trimmed = history.set_max(history_max);
            let turned_on = history.set_persist(history_persist);
            if turned_on || (trimmed && history_persist) {
                self.history_writer.mark_dirty();
            }
            trimmed
        };
        eprintln!(
            "den-den-mushi: settings history_max={history_max} history_persist={history_persist}"
        );
        let _ = self.signal_tx.send(OutSignal::SettingsChanged);
        if trimmed {
            let _ = self.signal_tx.send(OutSignal::HistoryChanged);
        }
        let _ = self.ui_tx.send(UiEvent::SettingsChanged);
        (true, trimmed)
    }

    /// Returns whether the stored value changed.
    fn apply_dnd(&self, on: bool) -> bool {
        if self.dnd.swap(on, Ordering::SeqCst) == on {
            return false;
        }
        if let Err(error) = theme::write_dnd(on) {
            eprintln!("den-den-mushi: could not store do-not-disturb: {error}");
        }
        eprintln!(
            "den-den-mushi: do not disturb {}",
            if on { "on" } else { "off" }
        );
        true
    }

    fn emit_closed(&self, id: u32, reason: u32) {
        if reason == REASON_DISMISSED {
            self.mark_history_dismissed(id);
        }
        let _ = self.signal_tx.send(OutSignal::Closed { id, reason });
        let _ = self.ui_tx.send(UiEvent::Dismiss { id });
    }

    fn close(&self, id: u32, reason: u32) {
        let removed = self
            .inner
            .lock()
            .expect("notification map")
            .remove(id)
            .is_some();
        if removed {
            self.emit_closed(id, reason);
        }
    }

    fn dismiss(&self, all: bool) {
        let ids = self.inner.lock().expect("notification map").dismiss(all);
        for id in ids {
            eprintln!("den-den-mushi: dismiss id={id}");
            self.emit_closed(id, REASON_DISMISSED);
        }
    }

    /// A click on the card (`default`) or one of its action buttons. Only
    /// `UiCommand::Action` from the GTK thread calls this, and it is the
    /// one path that may run `r2-d2-exec-argv`, after the allowlist check.
    fn activate_card(&self, id: u32, key: &str) {
        let exec = {
            let mut guard = self.inner.lock().expect("notification map");
            let Some(note) = guard.remove(id) else {
                return;
            };
            if key == "default" {
                note.exec
            } else {
                None
            }
        };
        if let Some(argv) = exec {
            self.run_clicked_exec(id, &argv);
        }
        self.emit_action(id, key);
    }

    fn run_clicked_exec(&self, id: u32, argv: &[String]) {
        match crate::exec::check(argv, &self.config.exec_allowlist) {
            Ok(program) => (self.launcher)(&program, &argv[1..]),
            Err(reason) => {
                eprintln!("den-den-mushi: id={id} not running r2-d2-exec-argv: {reason}");
            }
        }
    }

    /// `Invoke` from the control interface. The exec hint is dropped
    /// unread: a bus call is not a click.
    fn invoke_newest(&self) {
        let (id, has_default) = {
            let mut guard = self.inner.lock().expect("notification map");
            let Some(id) = guard.newest() else {
                return;
            };
            let Some(note) = guard.remove(id) else {
                return;
            };
            (id, note.has_default)
        };
        self.finish_default(id, has_default);
    }

    /// `InvokeHistory`. No signal when the notification is already closed.
    /// Like `Invoke`, it never runs the exec hint.
    fn invoke_history(&self, id: u32) {
        let has_default = {
            let mut guard = self.inner.lock().expect("notification map");
            let Some(note) = guard.remove(id) else {
                return;
            };
            note.has_default
        };
        self.finish_default(id, has_default);
    }

    fn finish_default(&self, id: u32, has_default: bool) {
        if has_default {
            self.emit_action(id, "default");
        } else {
            eprintln!("den-den-mushi: dismiss id={id}");
            self.emit_closed(id, REASON_DISMISSED);
        }
    }

    /// Block until every history change so far is on disk.
    fn flush_history(&self) {
        self.history_writer.flush();
    }

    fn remember(&self, note: &Note, actions: &[String], dismissed: bool) {
        let mut history = self.history.lock().expect("history");
        if !history.record(note, actions, dismissed) {
            return;
        }
        self.history_writer.mark_dirty();
        let _ = self.signal_tx.send(OutSignal::HistoryChanged);
    }

    fn mark_history_dismissed(&self, id: u32) {
        let mut history = self.history.lock().expect("history");
        if !history.mark_dismissed(id) {
            return;
        }
        self.history_writer.mark_dirty();
        let _ = self.signal_tx.send(OutSignal::HistoryChanged);
    }

    fn clear_history(&self) {
        let mut history = self.history.lock().expect("history");
        if !history.clear() {
            return;
        }
        self.history_writer.mark_dirty();
        eprintln!("den-den-mushi: history cleared");
        let _ = self.signal_tx.send(OutSignal::HistoryChanged);
    }

    fn remove_history(&self, id: u32) {
        let mut history = self.history.lock().expect("history");
        if !history.remove(id) {
            return;
        }
        self.history_writer.mark_dirty();
        eprintln!("den-den-mushi: history remove id={id}");
        let _ = self.signal_tx.send(OutSignal::HistoryChanged);
    }

    fn rule_for(&self, app: &str) -> Option<AppRule> {
        self.rules.lock().expect("rules").get(app).cloned()
    }

    fn rules_json(&self) -> String {
        self.rules.lock().expect("rules").to_json()
    }

    fn set_rule(&self, rule: AppRule) -> Result<(), String> {
        let app = rule.app.clone();
        let muted = rule.muted;
        let timeout = rule.timeout.as_str();
        let bypass = rule.bypass_dnd;
        let mut guard = self.rules.lock().expect("rules");
        let mut next = guard.clone();
        if !next.set(rule) {
            return Ok(());
        }
        if !self.rules_path.as_os_str().is_empty() {
            rules::store_rules(&self.rules_path, next.rules())?;
        }
        let cleared = next.get(&app).is_none();
        *guard = next;
        drop(guard);
        if cleared {
            eprintln!("den-den-mushi: rule cleared app={app}");
        } else {
            eprintln!(
                "den-den-mushi: rule app={app} muted={muted} timeout={timeout} bypass_dnd={bypass}"
            );
        }
        let _ = self.signal_tx.send(OutSignal::RulesChanged);
        Ok(())
    }

    fn emit_action(&self, id: u32, key: &str) {
        eprintln!("den-den-mushi: invoke id={id} action={key}");
        let _ = self.signal_tx.send(OutSignal::Action {
            id,
            key: key.to_string(),
        });
        self.emit_closed(id, REASON_DISMISSED);
    }
}

async fn publish_dnd(controller: &Controller, on: bool, ctxt: &SignalContext<'_>) {
    if controller.shared.apply_dnd(on) {
        if let Err(error) = controller.do_not_disturb_changed(ctxt).await {
            eprintln!("den-den-mushi: do-not-disturb signal: {error}");
        }
    }
}

/// Resolves once this connection has lost `name` to a replacement. The
/// match rule names that one signal, so the first thing
/// that arrives is it. If the rule cannot be installed the daemon only
/// loses the cleanup, not the name, and this never resolves.
async fn name_lost(connection: Connection, name: &'static str) {
    let rule = MatchRule::builder()
        .msg_type(MessageType::Signal)
        .sender("org.freedesktop.DBus")
        .and_then(|rule| rule.path("/org/freedesktop/DBus"))
        .and_then(|rule| rule.interface("org.freedesktop.DBus"))
        .and_then(|rule| rule.member("NameLost"))
        .and_then(|rule| rule.arg(0, name))
        .map(|rule| rule.build());
    let Ok(rule) = rule else {
        return std::future::pending().await;
    };
    let Ok(mut lost) = MessageStream::for_match_rule(rule, &connection, None).await else {
        return std::future::pending().await;
    };
    let _ = lost.next().await;
}

pub async fn serve(
    config: crate::theme::FileConfig,
    rules: RuleSet,
    rules_path: PathBuf,
    dnd: Arc<AtomicBool>,
    ui_tx: std::sync::mpsc::Sender<UiEvent>,
    mut commands: tokio::sync::mpsc::UnboundedReceiver<UiCommand>,
    replace: bool,
) -> Result<(Arc<RwLock<Settings>>, HistoryFlush), String> {
    let (signal_tx, mut signal_rx) = tokio::sync::mpsc::unbounded_channel();
    // The one live settings copy: overlay > config.toml > default. The
    // same Arc is handed back to the caller for the overlay.
    let overlay = theme::settings_path()
        .map(|path| crate::settings::load_overlay(&path))
        .unwrap_or_default();
    let settings = Arc::new(RwLock::new(Settings::from_config(config.clone(), &overlay)));
    let (history_max, history_persist) = {
        let settings = settings.read().expect("settings");
        (settings.history_max, settings.history_persist)
    };
    let history = HistoryLog::load(
        history_max,
        history_persist,
        theme::history_path().unwrap_or_default(),
    );
    let shared = Arc::new(Shared::with_history(
        history,
        config,
        Arc::clone(&settings),
        rules,
        rules_path,
        dnd,
        ui_tx,
        signal_tx,
    ));
    let service = NotificationService {
        shared: Arc::clone(&shared),
    };
    let controller = Controller {
        shared: Arc::clone(&shared),
    };

    for line in crate::exec::describe(&shared.config.exec_allowlist) {
        eprintln!("den-den-mushi: {line}");
    }

    // Two connections, one per name. Objects belong to a connection, not
    // to a name, so with one connection the control object would still
    // answer under `org.freedesktop.Notifications`.
    let connection = ConnectionBuilder::session()
        .map_err(|error| error.to_string())?
        .serve_at(NOTIFICATIONS_PATH, service)
        .map_err(|error| error.to_string())?
        .build()
        .await
        .map_err(|error| error.to_string())?;
    let control_connection = ConnectionBuilder::session()
        .map_err(|error| error.to_string())?
        .serve_at(CONTROL_PATH, controller)
        .map_err(|error| error.to_string())?
        .build()
        .await
        .map_err(|error| error.to_string())?;

    // Claim the control name first. If it is already owned, fail before
    // taking org.freedesktop.Notifications, so a restart loop cannot grab
    // and drop notifications every second.
    claim(&control_connection, CONTROL_NAME, replace, "").await?;
    claim(
        &connection,
        NOTIFICATIONS_NAME,
        replace,
        " (the r2-d2 shell notification server also claims this name)",
    )
    .await?;

    // Both names were requested with AllowReplacement, so `--replace` hands
    // them to a newer daemon. Nothing else would ever tell this process: it
    // would run on nameless for the rest of the session, and every upgrade
    // would leave a copy behind. Exit cleanly when either name is lost —
    // code 0, so a unit with Restart=on-failure stays down.
    for (watched, name) in [
        (connection.clone(), NOTIFICATIONS_NAME),
        (control_connection.clone(), CONTROL_NAME),
    ] {
        let lost_shared = Arc::clone(&shared);
        tokio::spawn(async move {
            name_lost(watched, name).await;
            eprintln!("den-den-mushi: another daemon took {name}; exiting");
            lost_shared.flush_history();
            std::process::exit(0);
        });
    }

    let context =
        SignalContext::new(&connection, NOTIFICATIONS_PATH).map_err(|error| error.to_string())?;
    let control_context =
        SignalContext::new(&control_connection, CONTROL_PATH).map_err(|error| error.to_string())?;
    let history_context =
        SignalContext::new(&control_connection, CONTROL_PATH).map_err(|error| error.to_string())?;
    tokio::spawn(async move {
        while let Some(signal) = signal_rx.recv().await {
            let result = match signal {
                OutSignal::Closed { id, reason } => {
                    NotificationService::notification_closed(&context, id, reason).await
                }
                OutSignal::Action { id, key } => {
                    NotificationService::action_invoked(&context, id, &key).await
                }
                OutSignal::HistoryChanged => Controller::history_changed(&history_context).await,
                OutSignal::RulesChanged => Controller::rules_changed(&history_context).await,
                OutSignal::SettingsChanged => Controller::settings_changed(&history_context).await,
            };
            if let Err(error) = result {
                eprintln!("den-den-mushi: signal: {error}");
            }
        }
    });

    let publisher = Controller {
        shared: Arc::clone(&shared),
    };
    tokio::spawn(async move {
        while let Some(command) = commands.recv().await {
            match command {
                UiCommand::Closed { id, reason } => publisher.shared.close(id, reason),
                UiCommand::Action { id, key } => publisher.shared.activate_card(id, &key),
                UiCommand::SetDoNotDisturb(on) => {
                    publish_dnd(&publisher, on, &control_context).await;
                }
                UiCommand::ApplyOverlay(overlay) => {
                    publisher.shared.apply_overlay(overlay);
                }
            }
        }
    });

    // Keep both connections alive for the process lifetime.
    std::mem::forget(connection);
    std::mem::forget(control_connection);
    eprintln!("den-den-mushi: listening on {NOTIFICATIONS_NAME} and {CONTROL_NAME}");
    Ok((settings, HistoryFlush { shared }))
}

/// Saves pending history on shutdown. The daemon holds one for its lifetime.
pub struct HistoryFlush {
    shared: Arc<Shared>,
}

impl HistoryFlush {
    pub fn flush(&self) {
        self.shared.flush_history();
    }
}

async fn claim(
    connection: &Connection,
    name: &'static str,
    replace: bool,
    hint: &str,
) -> Result<(), String> {
    let mut flags = RequestNameFlags::AllowReplacement | RequestNameFlags::DoNotQueue;
    if replace {
        flags |= RequestNameFlags::ReplaceExisting;
    }
    match connection.request_name_with_flags(name, flags).await {
        Ok(
            zbus::fdo::RequestNameReply::PrimaryOwner | zbus::fdo::RequestNameReply::AlreadyOwner,
        ) => Ok(()),
        Ok(zbus::fdo::RequestNameReply::Exists | zbus::fdo::RequestNameReply::InQueue) => Err(
            format!(
                "{name} is already owned. Stop the other daemon{hint} or start den-den-mushi with --replace."
            ),
        ),
        Err(error) => Err(error.to_string()),
    }
}

/// Largest icon file read from disk.
const MAX_ICON_FILE_BYTES: u64 = 8 * 1024 * 1024;
/// Largest icon decoded, per side. A bigger header is refused before any
/// pixels are allocated.
const MAX_ICON_DIMENSION: i32 = 4096;
/// Longest side of the decoded copy handed to the card.
const ICON_DECODE_PX: i32 = crate::model::ICON_MAX_PX;

/// Whether `path` can be an icon: a regular file, after symlinks, of
/// bounded size. `stat` does not open the file, so a FIFO or device
/// cannot block the bus here.
fn is_icon_file(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| {
        meta.file_type().is_file() && meta.len() > 0 && meta.len() <= MAX_ICON_FILE_BYTES
    })
}

/// The card's copy of `note`. A file icon is read and decoded here, on the
/// bus side, into a small RGBA image, so GTK never opens a path a client
/// sent. History keeps the path. An icon that does not decode becomes the
/// glyph fallback.
fn for_display(mut note: Note) -> Note {
    if let IconSource::File(path) = &note.icon {
        note.icon = load_icon_file(path).unwrap_or(IconSource::Glyph(String::new()));
    }
    note
}

fn load_icon_file(path: &Path) -> Option<IconSource> {
    decode_icon(&read_icon_bytes(path)?)
}

/// Read a bounded regular file. `O_NONBLOCK` keeps a FIFO swapped in after
/// the `stat` from blocking, and the type and size are checked again on
/// the open descriptor.
fn read_icon_bytes(path: &Path) -> Option<Vec<u8>> {
    use std::io::Read;
    use std::os::unix::fs::OpenOptionsExt;
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let meta = file.metadata().ok()?;
    if !meta.file_type().is_file() || meta.len() == 0 || meta.len() > MAX_ICON_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::with_capacity(meta.len() as usize);
    file.take(MAX_ICON_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    (bytes.len() as u64 <= MAX_ICON_FILE_BYTES).then_some(bytes)
}

/// Size to decode a `width` x `height` image at: the same aspect, longest
/// side at most `max`. `None` when the header is out of bounds.
fn icon_decode_size(width: i32, height: i32, max: i32) -> Option<(i32, i32)> {
    if width <= 0 || height <= 0 || width > MAX_ICON_DIMENSION || height > MAX_ICON_DIMENSION {
        return None;
    }
    Some(crate::model::fit_within(width, height, max))
}

fn decode_icon(bytes: &[u8]) -> Option<IconSource> {
    use gtk4::gdk_pixbuf::PixbufLoader;
    use gtk4::prelude::PixbufLoaderExt;
    let loader = PixbufLoader::new();
    let refused = std::rc::Rc::new(std::cell::Cell::new(false));
    let refused_in_handler = std::rc::Rc::clone(&refused);
    loader.connect_size_prepared(move |loader, width, height| {
        match icon_decode_size(width, height, ICON_DECODE_PX) {
            Some((w, h)) if (w, h) != (width, height) => loader.set_size(w, h),
            Some(_) => {}
            None => {
                // A zero size tells the loader module to stop before it
                // allocates the image.
                refused_in_handler.set(true);
                loader.set_size(0, 0);
            }
        }
    });
    let written = loader.write(bytes);
    let closed = loader.close();
    if refused.get() || written.is_err() || closed.is_err() {
        return None;
    }
    let pixbuf = loader.pixbuf()?;
    let width = pixbuf.width();
    let height = pixbuf.height();
    let stride = pixbuf.rowstride();
    let mut data = pixbuf.read_pixel_bytes().to_vec();
    // The last row of a pixbuf may be shorter than the stride.
    data.resize(
        (stride.max(0) as usize).saturating_mul(height.max(0) as usize),
        0,
    );
    decode_image_data(
        width,
        height,
        stride,
        pixbuf.has_alpha(),
        pixbuf.bits_per_sample(),
        pixbuf.n_channels(),
        &data,
    )
}

fn clamp(value: &str, max: usize) -> String {
    let mut out = value.to_string();
    if out.chars().count() > max {
        out = out.chars().take(max).collect();
    }
    out
}

/// Dunst's stack tag, and the notify-osd synchronous hint that aliases it.
fn stack_tag_from(hints: &HashMap<String, OwnedValue>) -> Option<String> {
    for key in [
        "x-dunst-stack-tag",
        "x-canonical-private-synchronous",
        "private-synchronous",
        "synchronous",
    ] {
        if let Some(tag) = hint_string(hints, key) {
            let tag = tag.trim();
            if !tag.is_empty() {
                return Some(tag.to_string());
            }
        }
    }
    None
}

fn hint_string(hints: &HashMap<String, OwnedValue>, key: &str) -> Option<String> {
    let value = hints.get(key).or_else(|| {
        let alternate = if key.contains('-') {
            key.replace('-', "_")
        } else {
            key.replace('_', "-")
        };
        hints.get(&alternate)
    })?;
    <&str>::try_from(value)
        .ok()
        .map(str::to_string)
        .or_else(|| {
            value
                .try_clone()
                .ok()
                .and_then(|owned| String::try_from(owned).ok())
        })
}

fn hint_bool(hints: &HashMap<String, OwnedValue>, key: &str) -> bool {
    hints
        .get(key)
        .and_then(|value| bool::try_from(value).ok())
        .unwrap_or(false)
}

/// Boolean hint, or the non-zero integer `notify-send -h int:transient:1` sends.
fn hint_flag(hints: &HashMap<String, OwnedValue>, key: &str) -> bool {
    let Some(value) = hints.get(key) else {
        return false;
    };
    if let Ok(flag) = bool::try_from(value) {
        return flag;
    }
    if let Ok(byte) = u8::try_from(value) {
        return byte != 0;
    }
    if let Ok(number) = i32::try_from(value) {
        return number != 0;
    }
    if let Ok(number) = u32::try_from(value) {
        return number != 0;
    }
    false
}

fn hint_urgency(hints: &HashMap<String, OwnedValue>) -> Urgency {
    let Some(value) = hints.get("urgency") else {
        return Urgency::Normal;
    };
    if let Ok(byte) = u8::try_from(value) {
        return Urgency::from_byte(byte);
    }
    if let Ok(number) = i32::try_from(value) {
        return Urgency::from_byte(number.clamp(0, 2) as u8);
    }
    if let Ok(number) = u32::try_from(value) {
        return Urgency::from_byte(number.min(2) as u8);
    }
    Urgency::Normal
}

fn icon_from_hints(
    app_icon: &str,
    image: Option<IconSource>,
    hints: &HashMap<String, OwnedValue>,
) -> IconSource {
    if let Some(image) = image {
        return image;
    }
    if let Some(path) =
        hint_string(hints, "image-path").filter(|path| is_icon_file(Path::new(path)))
    {
        return IconSource::File(path.into());
    }
    if is_icon_file(Path::new(app_icon)) {
        return IconSource::File(app_icon.into());
    }
    if !app_icon.is_empty() {
        return IconSource::IconName(app_icon.to_string());
    }
    IconSource::Glyph(String::new())
}

/// Signature of an `image-data` hint.
const IMAGE_DATA_SIGNATURE: &str = "(iiibiiay)";

/// `Notify` hints, decoded straight off the bus.
///
/// Decoding `a{sv}` into `HashMap<String, OwnedValue>` turns an `ay`
/// inside a variant into one boxed `Value` per byte, and the old
/// `image-data` path then cloned that array again before copying it into a
/// `Vec<u8>`: a 2048x2048 image cost gigabytes and seconds before any size
/// check ran. Here `image-data` pixels are borrowed from the message,
/// checked against the caps, and sampled down to a small icon, and only
/// hints of basic types are kept. Other container hints are skipped.
pub struct Hints {
    values: HashMap<String, OwnedValue>,
    /// Decoded `image-data` (or the older `image_data`) icon, if valid.
    image: Option<IconSource>,
}

impl zbus::zvariant::Type for Hints {
    fn signature() -> zbus::zvariant::Signature<'static> {
        zbus::zvariant::Signature::from_static_str_unchecked("a{sv}")
    }
}

impl<'de> serde::Deserialize<'de> for Hints {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        deserializer.deserialize_map(HintsVisitor)
    }
}

struct HintsVisitor;

impl<'de> serde::de::Visitor<'de> for HintsVisitor {
    type Value = Hints;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("notification hints (a{sv})")
    }

    fn visit_map<A: serde::de::MapAccess<'de>>(self, mut map: A) -> Result<Hints, A::Error> {
        let mut values = HashMap::new();
        let mut image = None;
        let mut legacy_image = None;
        while let Some(key) = map.next_key::<String>()? {
            match map.next_value::<HintValue>()? {
                HintValue::Basic(value) => {
                    values.insert(key, value);
                }
                HintValue::Image(decoded) => match key.as_str() {
                    "image-data" => image = decoded,
                    "image_data" => legacy_image = decoded,
                    _ => {}
                },
                HintValue::Skipped => {}
            }
        }
        Ok(Hints {
            values,
            image: image.or(legacy_image),
        })
    }
}

/// One hint value: a basic type kept as a `Value`, a decoded image, or
/// something this daemon never reads.
enum HintValue {
    Basic(OwnedValue),
    Image(Option<IconSource>),
    Skipped,
}

impl<'de> serde::Deserialize<'de> for HintValue {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        // A variant arrives as a sequence: its signature, then its value.
        deserializer.deserialize_any(HintValueVisitor)
    }
}

struct HintValueVisitor;

/// `image-data` fields, with the pixels borrowed from the message.
type RawImage<'a> = (i32, i32, i32, bool, i32, i32, &'a [u8]);

impl<'de> serde::de::Visitor<'de> for HintValueVisitor {
    type Value = HintValue;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a variant hint value")
    }

    fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> Result<HintValue, A::Error> {
        fn basic<'de, T, A>(seq: &mut A) -> Result<HintValue, A::Error>
        where
            T: serde::Deserialize<'de> + Into<Value<'static>>,
            A: serde::de::SeqAccess<'de>,
        {
            Ok(seq
                .next_element::<T>()?
                .and_then(|value| OwnedValue::try_from(value.into()).ok())
                .map_or(HintValue::Skipped, HintValue::Basic))
        }
        let signature = seq
            .next_element::<zbus::zvariant::Signature<'_>>()?
            .ok_or_else(|| serde::de::Error::custom("hint variant without a signature"))?;
        match signature.as_str() {
            "b" => basic::<bool, A>(&mut seq),
            "y" => basic::<u8, A>(&mut seq),
            "n" => basic::<i16, A>(&mut seq),
            "q" => basic::<u16, A>(&mut seq),
            "i" => basic::<i32, A>(&mut seq),
            "u" => basic::<u32, A>(&mut seq),
            "x" => basic::<i64, A>(&mut seq),
            "t" => basic::<u64, A>(&mut seq),
            "d" => basic::<f64, A>(&mut seq),
            "s" => basic::<String, A>(&mut seq),
            IMAGE_DATA_SIGNATURE => {
                let image = seq.next_element::<RawImage<'de>>()?.and_then(
                    |(width, height, rowstride, has_alpha, bits, channels, data)| {
                        decode_image_data(width, height, rowstride, has_alpha, bits, channels, data)
                    },
                );
                Ok(HintValue::Image(image))
            }
            _ => {
                seq.next_element::<serde::de::IgnoredAny>()?;
                Ok(HintValue::Skipped)
            }
        }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
mod tests {
    use super::*;
    use crate::model::Urgency;
    use std::ffi::OsString;
    use std::path::PathBuf;
    use std::sync::Mutex as StdMutex;

    static STATE_LOCK: StdMutex<()> = StdMutex::new(());

    struct StateDir {
        previous: Option<OsString>,
        dir: PathBuf,
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    impl StateDir {
        fn lock() -> Self {
            let _guard = STATE_LOCK.lock().expect("state dir lock");
            let dir = std::env::temp_dir().join(format!(
                "den-den-mushi-dnd-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|duration| duration.as_nanos())
                    .unwrap_or(0)
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("state dir");
            let previous = std::env::var_os("XDG_STATE_HOME");
            std::env::set_var("XDG_STATE_HOME", &dir);
            Self {
                previous,
                dir,
                _guard,
            }
        }
    }

    impl Drop for StateDir {
        fn drop(&mut self) {
            match self.previous.take() {
                Some(value) => std::env::set_var("XDG_STATE_HOME", value),
                None => std::env::remove_var("XDG_STATE_HOME"),
            }
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn test_settings() -> Settings {
        Settings {
            margin: None,
            namespace: "r2-d2-notifications".into(),
            timeout_low_ms: 4_000,
            timeout_normal_ms: 5_000,
            history_max: 100,
            history_persist: false,
            motion: true,
        }
    }

    /// The `config.toml` that builds `test_settings`: defaults with history
    /// persistence off, so runtime applies do not write files.
    fn test_config() -> crate::theme::FileConfig {
        toml::from_str("history_persist = false\n").unwrap()
    }

    fn test_settings_arc() -> Arc<RwLock<Settings>> {
        Arc::new(RwLock::new(test_settings()))
    }

    fn test_shared() -> (
        Arc<Shared>,
        std::sync::mpsc::Receiver<UiEvent>,
        tokio::sync::mpsc::UnboundedReceiver<OutSignal>,
    ) {
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let (signal_tx, signal_rx) = tokio::sync::mpsc::unbounded_channel();
        let shared = Arc::new(Shared::with_history(
            HistoryLog::memory(100),
            test_config(),
            test_settings_arc(),
            RuleSet::new(Vec::new()),
            PathBuf::new(),
            Arc::new(AtomicBool::new(false)),
            ui_tx,
            signal_tx,
        ));
        (shared, ui_rx, signal_rx)
    }

    fn blank(id: u32) -> Note {
        Note {
            id,
            app_name: "notify-send".into(),
            summary: format!("note {id}"),
            body: String::new(),
            icon: IconSource::Glyph(String::new()),
            glyph_fallback: String::new(),
            actions: Vec::new(),
            has_default: true,
            urgency: Urgency::Normal,
            battery: false,
            expire_ms: None,
            exec: None,
            created_unix: 0,
            stack_tag: None,
        }
    }

    fn show(shared: &Shared, id: u32) {
        shared
            .inner
            .lock()
            .expect("notification map")
            .upsert(blank(id));
    }

    #[test]
    fn dismiss_closes_newest_with_reason_dismissed() {
        let (shared, ui_rx, mut signals) = test_shared();
        show(&shared, 4);
        show(&shared, 7);
        show(&shared, 4);
        shared.dismiss(false);
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 7,
                reason: REASON_DISMISSED,
            }
        );
        assert!(signals.try_recv().is_err());
        match ui_rx.try_recv().unwrap() {
            UiEvent::Dismiss { id: 7 } => {}
            other => panic!("unexpected ui event {other:?}"),
        }
        assert!(ui_rx.try_recv().is_err());
        shared.dismiss(false);
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 4,
                reason: REASON_DISMISSED,
            }
        );
        shared.dismiss(false);
        assert!(signals.try_recv().is_err());
    }

    #[test]
    fn dismiss_all_closes_newest_first() {
        let (shared, ui_rx, mut signals) = test_shared();
        show(&shared, 1);
        show(&shared, 2);
        show(&shared, 3);
        shared.dismiss(true);
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 3,
                reason: REASON_DISMISSED,
            }
        );
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 2,
                reason: REASON_DISMISSED,
            }
        );
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 1,
                reason: REASON_DISMISSED,
            }
        );
        assert!(signals.try_recv().is_err());
        let ids: Vec<u32> = std::iter::from_fn(|| ui_rx.try_recv().ok())
            .map(|event| match event {
                UiEvent::Dismiss { id } => id,
                other => panic!("unexpected ui event {other:?}"),
            })
            .collect();
        assert_eq!(ids, vec![3, 2, 1]);
    }

    #[test]
    fn invoke_runs_default_on_the_newest_card_and_closes_it() {
        let (shared, ui_rx, mut signals) = test_shared();
        show(&shared, 1);
        show(&shared, 2);
        shared.invoke_newest();
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Action {
                id: 2,
                key: "default".into(),
            }
        );
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 2,
                reason: REASON_DISMISSED,
            }
        );
        match ui_rx.try_recv().unwrap() {
            UiEvent::Dismiss { id: 2 } => {}
            other => panic!("unexpected ui event {other:?}"),
        }
        shared.invoke_newest();
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Action {
                id: 1,
                key: "default".into(),
            }
        );
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 1,
                reason: REASON_DISMISSED,
            }
        );
        shared.invoke_newest();
        assert!(signals.try_recv().is_err());
    }

    #[test]
    fn invoke_without_a_default_action_only_dismisses() {
        let (shared, ui_rx, mut signals) = test_shared();
        let mut note = blank(5);
        note.has_default = false;
        // An exec hint without a default action must not be launched.
        note.exec = Some(vec!["should-not-run".into()]);
        shared.inner.lock().expect("notification map").upsert(note);
        shared.invoke_newest();
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 5,
                reason: REASON_DISMISSED,
            }
        );
        assert!(signals.try_recv().is_err());
        match ui_rx.try_recv().unwrap() {
            UiEvent::Dismiss { id: 5 } => {}
            other => panic!("unexpected ui event {other:?}"),
        }
    }

    type Launches = Arc<StdMutex<Vec<(PathBuf, Vec<String>)>>>;

    /// A daemon whose `config.toml` allows `allow`, with a launcher that
    /// records instead of spawning.
    fn exec_shared(
        allow: &[PathBuf],
    ) -> (
        Arc<Shared>,
        Launches,
        tokio::sync::mpsc::UnboundedReceiver<OutSignal>,
    ) {
        let (ui_tx, _ui_rx) = std::sync::mpsc::channel();
        let (signal_tx, signal_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut config = test_config();
        config.exec_allowlist = allow
            .iter()
            .map(|path| path.display().to_string())
            .collect();
        let mut shared = Shared::with_history(
            HistoryLog::memory(100),
            config,
            test_settings_arc(),
            RuleSet::new(Vec::new()),
            PathBuf::new(),
            Arc::new(AtomicBool::new(false)),
            ui_tx,
            signal_tx,
        );
        let launches: Launches = Arc::default();
        let record = Arc::clone(&launches);
        shared.launcher = Arc::new(move |program: &Path, args: &[String]| {
            record
                .lock()
                .unwrap()
                .push((program.to_path_buf(), args.to_vec()));
        });
        (Arc::new(shared), launches, signal_rx)
    }

    fn with_exec(id: u32, program: &Path) -> Note {
        let mut note = blank(id);
        note.exec = Some(vec![program.display().to_string(), "--open".into()]);
        note
    }

    fn drain(signals: &mut tokio::sync::mpsc::UnboundedReceiver<OutSignal>) -> Vec<OutSignal> {
        let mut out = Vec::new();
        while let Ok(signal) = signals.try_recv() {
            out.push(signal);
        }
        out
    }

    #[test]
    fn invoke_never_runs_the_exec_hint_even_when_it_is_allowed() {
        let scratch = crate::exec::tests::Scratch::new("invoke");
        let program = scratch.program("tool", 0o755);
        let (shared, launches, mut signals) = exec_shared(std::slice::from_ref(&program));
        shared
            .inner
            .lock()
            .expect("notification map")
            .upsert(with_exec(1, &program));
        shared.invoke_newest();
        assert!(launches.lock().unwrap().is_empty());
        // The sender still hears about the default action.
        assert!(drain(&mut signals).contains(&OutSignal::Action {
            id: 1,
            key: "default".into(),
        }));
    }

    #[test]
    fn invoke_history_never_runs_the_exec_hint_even_when_it_is_allowed() {
        let scratch = crate::exec::tests::Scratch::new("history");
        let program = scratch.program("tool", 0o755);
        let (shared, launches, mut signals) = exec_shared(std::slice::from_ref(&program));
        let note = with_exec(2, &program);
        shared.remember(&note, &[], false);
        shared.inner.lock().expect("notification map").upsert(note);
        shared.invoke_history(2);
        assert!(launches.lock().unwrap().is_empty());
        assert!(drain(&mut signals).contains(&OutSignal::Action {
            id: 2,
            key: "default".into(),
        }));
    }

    #[test]
    fn a_card_click_runs_an_allowed_program_by_its_literal_path() {
        let scratch = crate::exec::tests::Scratch::new("click");
        let program = scratch.program("tool", 0o755);
        let (shared, launches, mut signals) = exec_shared(std::slice::from_ref(&program));
        shared
            .inner
            .lock()
            .expect("notification map")
            .upsert(with_exec(3, &program));
        shared.activate_card(3, "default");
        assert_eq!(
            *launches.lock().unwrap(),
            vec![(program.clone(), vec!["--open".to_string()])]
        );
        assert!(drain(&mut signals).contains(&OutSignal::Action {
            id: 3,
            key: "default".into(),
        }));
    }

    #[test]
    fn a_card_click_does_not_run_a_program_outside_the_allowlist() {
        let scratch = crate::exec::tests::Scratch::new("deny");
        let listed = scratch.program("listed", 0o755);
        let other = scratch.program("other", 0o755);
        let (shared, launches, mut signals) = exec_shared(&[listed]);
        shared
            .inner
            .lock()
            .expect("notification map")
            .upsert(with_exec(4, &other));
        shared.activate_card(4, "default");
        assert!(launches.lock().unwrap().is_empty());
        // The click still counts as the default action.
        assert!(drain(&mut signals).contains(&OutSignal::Action {
            id: 4,
            key: "default".into(),
        }));

        // An empty allowlist runs nothing, even a real absolute program.
        let (shared, launches, _signals) = exec_shared(&[]);
        shared
            .inner
            .lock()
            .expect("notification map")
            .upsert(with_exec(5, &other));
        shared.activate_card(5, "default");
        assert!(launches.lock().unwrap().is_empty());
    }

    #[test]
    fn an_action_button_never_runs_the_exec_hint() {
        let scratch = crate::exec::tests::Scratch::new("button");
        let program = scratch.program("tool", 0o755);
        let (shared, launches, _signals) = exec_shared(std::slice::from_ref(&program));
        shared
            .inner
            .lock()
            .expect("notification map")
            .upsert(with_exec(6, &program));
        shared.activate_card(6, "reply");
        assert!(launches.lock().unwrap().is_empty());
    }

    #[test]
    fn the_exec_hint_is_ignored_when_the_allowlist_is_empty() {
        let hints = || {
            let mut hints = HashMap::new();
            hints.insert(
                "r2-d2-exec-argv".to_string(),
                OwnedValue::try_from(Value::from(r#"["/bin/true"]"#)).unwrap(),
            );
            hints
        };
        let (shared, ui_rx, _signals) = test_shared();
        let service = NotificationService {
            shared: Arc::clone(&shared),
        };
        service.notify("r2-d2", 0, "", "shot", "", vec![], hints(), -1);
        match ui_rx.try_recv().unwrap() {
            UiEvent::Upsert(note) => {
                assert!(note.exec.is_none());
                // The hint alone does not make the card clickable.
                assert!(!note.has_default);
            }
            other => panic!("unexpected ui event {other:?}"),
        }

        let (shared, _launches, _signals) = exec_shared(&[PathBuf::from("/bin/true")]);
        let service = NotificationService {
            shared: Arc::clone(&shared),
        };
        let id = service.notify("r2-d2", 0, "", "shot", "", vec![], hints(), -1);
        let kept = shared.inner.lock().expect("notification map");
        let note = kept.active.get(&id).expect("shown");
        assert_eq!(note.exec.as_deref(), Some(&["/bin/true".to_string()][..]));
        assert!(note.has_default);
        drop(kept);

        // A parseable hint the allowlist will refuse does not make the
        // card clickable, and is not kept for a later click.
        let refused = || {
            let mut hints = HashMap::new();
            hints.insert(
                "r2-d2-exec-argv".to_string(),
                OwnedValue::try_from(Value::from(r#"["/bin/false"]"#)).unwrap(),
            );
            hints
        };
        let (shared, _launches, _signals) = exec_shared(&[PathBuf::from("/bin/true")]);
        let service = NotificationService {
            shared: Arc::clone(&shared),
        };
        let id = service.notify("r2-d2", 0, "", "shot", "", vec![], refused(), -1);
        let kept = shared.inner.lock().expect("notification map");
        let note = kept.active.get(&id).expect("shown");
        assert!(note.exec.is_none());
        assert!(!note.has_default);
    }

    #[test]
    fn click_action_and_timeout_share_the_close_path() {
        let (shared, _, mut signals) = test_shared();
        show(&shared, 8);
        shared.activate_card(8, "pay");
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Action {
                id: 8,
                key: "pay".into(),
            }
        );
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 8,
                reason: REASON_DISMISSED,
            }
        );
        show(&shared, 9);
        shared.close(9, crate::model::REASON_EXPIRED);
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 9,
                reason: crate::model::REASON_EXPIRED,
            }
        );
        shared.close(9, REASON_DISMISSED);
        assert!(signals.try_recv().is_err());
    }

    #[test]
    fn history_follows_dismiss_and_invoke_only_while_the_card_is_up() {
        let (shared, _, mut signals) = test_shared();
        let mut first = blank(1);
        first.summary = "older".into();
        let mut second = blank(2);
        second.summary = "newer".into();
        second.has_default = true;
        shared.remember(&first, &[], false);
        shared.inner.lock().expect("notification map").upsert(first);
        shared.remember(&second, &["default".into(), "Open".into()], false);
        shared
            .inner
            .lock()
            .expect("notification map")
            .upsert(second);
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);

        shared.dismiss(false);
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 2,
                reason: REASON_DISMISSED,
            }
        );
        let entries = shared.history.lock().expect("history").entries().to_vec();
        assert_eq!(entries[0].id, 2);
        assert!(entries[0].dismissed);
        assert_eq!(entries[1].id, 1);
        assert!(!entries[1].dismissed);

        shared.invoke_history(1);
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Action {
                id: 1,
                key: "default".into(),
            }
        );
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 1,
                reason: REASON_DISMISSED,
            }
        );
        assert!(signals.try_recv().is_err());
        assert!(shared.history.lock().expect("history").entries()[1].dismissed);

        // Already closed: the app was told, so there is no ActionInvoked.
        shared.invoke_history(2);
        assert!(signals.try_recv().is_err());

        let mut third = blank(3);
        third.has_default = false;
        shared.remember(&third, &[], false);
        shared.inner.lock().expect("notification map").upsert(third);
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        shared.invoke_history(3);
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 3,
                reason: REASON_DISMISSED,
            }
        );
        assert!(signals.try_recv().is_err());

        shared.clear_history();
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        assert!(shared.history.lock().expect("history").entries().is_empty());
        shared.clear_history();
        shared.remove_history(1);
        assert!(signals.try_recv().is_err());
    }

    #[test]
    fn expiry_does_not_mark_history_dismissed() {
        let (shared, _, mut signals) = test_shared();
        let note = blank(9);
        shared.remember(&note, &[], false);
        shared.inner.lock().expect("notification map").upsert(note);
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        shared.close(9, crate::model::REASON_EXPIRED);
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: 9,
                reason: crate::model::REASON_EXPIRED,
            }
        );
        assert!(signals.try_recv().is_err());
        let history = shared.history.lock().expect("history");
        assert_eq!(history.entries().len(), 1);
        assert!(!history.entries()[0].dismissed);
    }

    #[test]
    fn restart_keeps_saved_entries_and_issues_a_new_id() {
        let scratch = RestartDir::new();
        let path = scratch.path();
        let mut saved = HistoryLog::load(100, true, path.clone());
        let mut first = blank(1);
        first.summary = "kept one".into();
        let mut fourth = blank(4);
        fourth.summary = "kept four".into();
        assert!(saved.record(&first, &[], false));
        assert!(saved.record(&fourth, &[], true));
        saved.store();
        drop(saved);

        let history = HistoryLog::load(100, true, path.clone());
        assert_eq!(history.next_id_seed(), 5);
        let (shared, ui_rx, _signals) = shared_with(history);
        let service = NotificationService {
            shared: Arc::clone(&shared),
        };
        let id = service.notify(
            "Spotify",
            0,
            "",
            "after restart",
            "new body",
            vec![],
            HashMap::new(),
            -1,
        );
        assert_eq!(id, 5);
        match ui_rx.try_recv().unwrap() {
            UiEvent::Upsert(note) => assert_eq!(note.id, 5),
            other => panic!("unexpected ui event {other:?}"),
        }
        assert_history(
            &shared,
            &[(5, "after restart"), (4, "kept four"), (1, "kept one")],
        );

        // replaces_id of a saved notification is not that entry: it is closed.
        let fresh = service.notify(
            "Mail",
            1,
            "",
            "not the old one",
            "",
            vec![],
            HashMap::new(),
            -1,
        );
        assert_eq!(fresh, 6);
        assert_history(
            &shared,
            &[
                (6, "not the old one"),
                (5, "after restart"),
                (4, "kept four"),
                (1, "kept one"),
            ],
        );

        // A card that is still up keeps its id and its history row.
        let replaced = service.notify(
            "Spotify",
            5,
            "",
            "replaced",
            "updated",
            vec![],
            HashMap::new(),
            -1,
        );
        assert_eq!(replaced, 5);
        assert_history(
            &shared,
            &[
                (5, "replaced"),
                (6, "not the old one"),
                (4, "kept four"),
                (1, "kept one"),
            ],
        );

        shared.flush_history();
        let loaded = HistoryLog::load(100, true, path);
        assert_history_log(
            &loaded,
            &[
                (5, "replaced"),
                (6, "not the old one"),
                (4, "kept four"),
                (1, "kept one"),
            ],
        );
    }

    #[test]
    fn transient_notifications_are_shown_and_not_stored() {
        let (shared, ui_rx, mut signals) = test_shared();
        let service = NotificationService {
            shared: Arc::clone(&shared),
        };
        let mut shown = Vec::new();
        for hint in [
            OwnedValue::from(true),
            OwnedValue::from(1_i32),
            OwnedValue::from(1_u8),
        ] {
            let mut hints = HashMap::new();
            hints.insert("transient".into(), hint);
            let id = service.notify("OSD", 0, "", "volume", "50%", vec![], hints, -1);
            shown.push(id);
            assert!(shared.history.lock().expect("history").entries().is_empty());
            assert!(signals.try_recv().is_err());
        }
        match ui_rx.try_recv().unwrap() {
            UiEvent::Upsert(note) => {
                assert_eq!(note.id, shown[0]);
                assert_eq!(note.summary, "volume");
            }
            other => panic!("unexpected ui event {other:?}"),
        }
        assert!(matches!(ui_rx.try_recv().unwrap(), UiEvent::Upsert(_)));
        assert!(matches!(ui_rx.try_recv().unwrap(), UiEvent::Upsert(_)));

        // Zero is not "true", so this one is saved.
        let mut zero = HashMap::new();
        zero.insert("transient".into(), OwnedValue::from(0_i32));
        let stored = service.notify("OSD", 0, "", "kept zero", "", vec![], zero, -1);
        assert!(!shown.contains(&stored));
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);

        let kept = service.notify("Mail", 0, "", "hello", "", vec![], HashMap::new(), -1);
        assert!(!shown.contains(&kept));
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        let entries = shared.history.lock().expect("history").entries().to_vec();
        assert_eq!(entries.len(), 2);
        assert_eq!(entries[0].id, kept);
        assert_eq!(entries[0].summary, "hello");
        assert_eq!(entries[1].summary, "kept zero");
    }

    #[test]
    fn stack_tag_replaces_the_open_card_from_the_same_app() {
        let (shared, ui_rx, mut signals) = test_shared();
        let service = NotificationService {
            shared: Arc::clone(&shared),
        };
        let tag = |key: &str, value: &str| {
            let mut hints = HashMap::new();
            hints.insert(
                key.into(),
                OwnedValue::try_from(Value::from(value)).expect("string hint"),
            );
            hints
        };
        let first = service.notify(
            "OSD",
            0,
            "",
            "Muted",
            "",
            vec![],
            tag("x-dunst-stack-tag", "volume"),
            -1,
        );
        let second = service.notify(
            "OSD",
            0,
            "",
            "Loud",
            "80%",
            vec![],
            tag("x-canonical-private-synchronous", "volume"),
            -1,
        );
        assert_eq!(second, first);
        let note = shared
            .inner
            .lock()
            .expect("notification map")
            .active
            .get(&first)
            .expect("open card")
            .clone();
        assert_eq!(note.summary, "Loud");
        assert_eq!(note.stack_tag.as_deref(), Some("volume"));
        assert_eq!(
            shared.inner.lock().expect("notification map").active.len(),
            1
        );

        match ui_rx.try_recv().unwrap() {
            UiEvent::Upsert(note) => assert_eq!(note.summary, "Muted"),
            other => panic!("unexpected ui event {other:?}"),
        }
        match ui_rx.try_recv().unwrap() {
            UiEvent::Upsert(note) => {
                assert_eq!(note.id, first);
                assert_eq!(note.summary, "Loud");
            }
            other => panic!("unexpected ui event {other:?}"),
        }

        // Same tag, other app: a new card.
        let other = service.notify(
            "Player",
            0,
            "",
            "Nope",
            "",
            vec![],
            tag("synchronous", "volume"),
            -1,
        );
        assert_ne!(other, first);

        // Empty tag does not stack.
        let blank_tag = service.notify(
            "OSD",
            0,
            "",
            "Separate",
            "",
            vec![],
            tag("x-dunst-stack-tag", "  "),
            -1,
        );
        assert_ne!(blank_tag, first);
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        let entries = shared.history.lock().expect("history").entries().to_vec();
        assert_eq!(entries.iter().filter(|entry| entry.id == first).count(), 1);
        assert_eq!(
            entries
                .iter()
                .find(|entry| entry.id == first)
                .unwrap()
                .summary,
            "Loud"
        );
    }

    #[test]
    fn rules_change_whether_a_notification_pops_up_and_how_long_it_lasts() {
        let (shared, ui_rx, mut signals) = test_shared();
        let service = NotificationService {
            shared: Arc::clone(&shared),
        };

        shared
            .set_rule(AppRule {
                app: "Spotify".into(),
                muted: true,
                timeout: RuleTimeout::FiveSeconds,
                bypass_dnd: true,
            })
            .unwrap();
        assert_eq!(signals.try_recv().unwrap(), OutSignal::RulesChanged);

        let hidden = service.notify(
            "Spotify",
            0,
            "",
            "Now playing",
            "Jet Plane",
            vec![],
            HashMap::new(),
            1_500,
        );
        assert!(ui_rx.try_recv().is_err(), "a muted app does not pop up");
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: hidden,
                reason: REASON_DISMISSED,
            }
        );
        let saved = shared.history.lock().expect("history").entries().to_vec();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, hidden);
        assert_eq!(saved[0].summary, "Now playing");
        assert!(saved[0].dismissed);

        let mut transient = HashMap::new();
        transient.insert("transient".into(), OwnedValue::from(1_i32));
        let skipped = service.notify("Spotify", 0, "", "volume", "50%", vec![], transient, -1);
        assert_ne!(skipped, hidden);
        assert!(ui_rx.try_recv().is_err());
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: skipped,
                reason: REASON_DISMISSED,
            }
        );
        assert_eq!(shared.history.lock().expect("history").entries().len(), 1);

        shared.dnd.store(true, Ordering::SeqCst);
        shared
            .set_rule(AppRule {
                app: "Mail".into(),
                muted: false,
                timeout: RuleTimeout::TenSeconds,
                bypass_dnd: true,
            })
            .unwrap();
        assert_eq!(signals.try_recv().unwrap(), OutSignal::RulesChanged);
        let mail = service.notify(
            "Mail",
            0,
            "",
            "New message",
            "From sky",
            vec![],
            HashMap::new(),
            1_500,
        );
        match ui_rx.try_recv().unwrap() {
            UiEvent::Upsert(note) => {
                assert_eq!(note.id, mail);
                assert_eq!(note.app_name, "Mail");
                assert_eq!(note.expire_ms, Some(rules::TIMEOUT_10S_MS));
            }
            other => panic!("bypass should show the card, got {other:?}"),
        }
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        let mail_entry = shared
            .history
            .lock()
            .expect("history")
            .entries()
            .iter()
            .find(|entry| entry.id == mail)
            .unwrap()
            .clone();
        assert!(!mail_entry.dismissed);

        shared.dnd.store(false, Ordering::SeqCst);
        shared
            .set_rule(AppRule {
                app: "Timer".into(),
                muted: false,
                timeout: RuleTimeout::FiveSeconds,
                bypass_dnd: false,
            })
            .unwrap();
        assert_eq!(signals.try_recv().unwrap(), OutSignal::RulesChanged);
        let timer = service.notify(
            "Timer",
            0,
            "",
            "Short",
            "was 1500",
            vec![],
            HashMap::new(),
            1_500,
        );
        match ui_rx.try_recv().unwrap() {
            UiEvent::Upsert(note) => {
                assert_eq!(note.id, timer);
                assert_eq!(note.expire_ms, Some(rules::TIMEOUT_5S_MS));
            }
            other => panic!("unexpected ui event {other:?}"),
        }
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);

        shared
            .set_rule(AppRule {
                app: "System".into(),
                muted: false,
                timeout: RuleTimeout::Sticky,
                bypass_dnd: false,
            })
            .unwrap();
        assert_eq!(signals.try_recv().unwrap(), OutSignal::RulesChanged);
        let system = service.notify(
            "System",
            0,
            "",
            "Disk",
            "Back up",
            vec![],
            HashMap::new(),
            1_500,
        );
        match ui_rx.try_recv().unwrap() {
            UiEvent::Upsert(note) => {
                assert_eq!(note.id, system);
                assert_eq!(note.expire_ms, None);
            }
            other => panic!("unexpected ui event {other:?}"),
        }
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);

        // A fully default rule is not stored and does not signal.
        shared
            .set_rule(AppRule {
                app: "Venmo".into(),
                muted: false,
                timeout: RuleTimeout::Default,
                bypass_dnd: false,
            })
            .unwrap();
        assert!(signals.try_recv().is_err());
        let venmo = service.notify("Venmo", 0, "", "Paid", "ok", vec![], HashMap::new(), 2_500);
        match ui_rx.try_recv().unwrap() {
            UiEvent::Upsert(note) => {
                assert_eq!(note.id, venmo);
                assert_eq!(note.expire_ms, Some(2_500));
            }
            other => panic!("unexpected ui event {other:?}"),
        }
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);

        shared.dnd.store(true, Ordering::SeqCst);
        let dropped = service.notify("Venmo", 0, "", "hidden", "dnd", vec![], HashMap::new(), -1);
        assert!(ui_rx.try_recv().is_err());
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        assert_eq!(
            signals.try_recv().unwrap(),
            OutSignal::Closed {
                id: dropped,
                reason: REASON_DISMISSED,
            }
        );
        assert!(signals.try_recv().is_err());
    }

    fn shared_with(
        history: HistoryLog,
    ) -> (
        Arc<Shared>,
        std::sync::mpsc::Receiver<UiEvent>,
        tokio::sync::mpsc::UnboundedReceiver<OutSignal>,
    ) {
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let (signal_tx, signal_rx) = tokio::sync::mpsc::unbounded_channel();
        let shared = Arc::new(Shared::with_history(
            history,
            test_config(),
            test_settings_arc(),
            RuleSet::new(Vec::new()),
            PathBuf::new(),
            Arc::new(AtomicBool::new(false)),
            ui_tx,
            signal_tx,
        ));
        (shared, ui_rx, signal_rx)
    }

    fn assert_history(shared: &Shared, expect: &[(u32, &str)]) {
        let history = shared.history.lock().expect("history");
        assert_history_log(&history, expect);
    }

    fn assert_history_log(history: &HistoryLog, expect: &[(u32, &str)]) {
        let entries = history.entries();
        assert_eq!(entries.len(), expect.len());
        let mut seen = std::collections::HashSet::new();
        for (entry, (id, summary)) in entries.iter().zip(expect) {
            assert_eq!(entry.id, *id);
            assert_eq!(entry.summary, *summary);
            assert!(seen.insert(entry.id), "duplicate history id {}", entry.id);
        }
    }

    struct RestartDir {
        dir: PathBuf,
    }

    impl RestartDir {
        fn new() -> Self {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|duration| duration.as_nanos())
                .unwrap_or(0);
            let dir = std::env::temp_dir().join(format!(
                "den-den-mushi-restart-{}-{nanos}",
                std::process::id()
            ));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("restart dir");
            Self { dir }
        }

        fn path(&self) -> PathBuf {
            self.dir.join("history.json")
        }
    }

    impl Drop for RestartDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    #[test]
    fn set_rule_leaves_a_symlinked_config_byte_identical() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "den-den-mushi-set-rule-{}-{nanos}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let real = dir.join("real-config.toml");
        let config_bytes = b"# comment stays\nhistory_max = 40\nnamespace = \"kept\"\n";
        std::fs::write(&real, config_bytes).unwrap();
        let config = dir.join("config.toml");
        symlink(&real, &config).unwrap();
        let rules_path = dir.join("rules.toml");

        let (ui_tx, _ui_rx) = std::sync::mpsc::channel();
        let (signal_tx, mut signals) = tokio::sync::mpsc::unbounded_channel();
        let shared = Arc::new(Shared::with_history(
            HistoryLog::memory(10),
            test_config(),
            test_settings_arc(),
            RuleSet::new(Vec::new()),
            rules_path.clone(),
            Arc::new(AtomicBool::new(false)),
            ui_tx,
            signal_tx,
        ));
        shared
            .set_rule(AppRule {
                app: "Spotify".into(),
                muted: true,
                timeout: RuleTimeout::FiveSeconds,
                bypass_dnd: false,
            })
            .unwrap();
        assert_eq!(signals.try_recv().unwrap(), OutSignal::RulesChanged);

        assert_eq!(std::fs::read(&config).unwrap(), config_bytes);
        assert_eq!(std::fs::read(&real).unwrap(), config_bytes);
        assert!(config.symlink_metadata().unwrap().file_type().is_symlink());
        let saved = std::fs::read_to_string(&rules_path).unwrap();
        assert!(saved.contains("Spotify"));
        assert!(saved.contains("5s"));
        let mode = std::fs::metadata(&rules_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let names: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .collect();
        assert!(names.iter().all(|name| !name.ends_with(".tmp")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn do_not_disturb_is_stored_once_per_change() {
        let _state = StateDir::lock();
        let (shared, _, _) = test_shared();
        assert!(shared.apply_dnd(true));
        assert!(theme::read_dnd());
        assert!(!shared.apply_dnd(true));
        assert!(shared.apply_dnd(false));
        assert!(!theme::read_dnd());
        assert!(!shared.dnd.load(Ordering::SeqCst));
    }

    #[test]
    fn apply_settings_updates_the_live_timeouts() {
        let (shared, ui_rx, _signals) = test_shared();
        let service = NotificationService {
            shared: Arc::clone(&shared),
        };
        // expire_timeout -1 and normal urgency pick the normal default.
        service.notify("Spotify", 0, "", "first", "", vec![], HashMap::new(), -1);
        match ui_rx.try_recv().expect("first event") {
            UiEvent::Upsert(note) => assert_eq!(note.expire_ms, Some(5_000)),
            other => panic!("expected Upsert, got {other:?}"),
        }

        let mut next = test_settings();
        next.timeout_normal_ms = 1_500;
        assert!(!shared.apply_settings(next));
        match ui_rx.try_recv().expect("settings event") {
            UiEvent::SettingsChanged => {}
            other => panic!("expected SettingsChanged, got {other:?}"),
        }

        service.notify("Spotify", 0, "", "second", "", vec![], HashMap::new(), -1);
        match ui_rx.try_recv().expect("second event") {
            UiEvent::Upsert(note) => assert_eq!(note.expire_ms, Some(1_500)),
            other => panic!("expected Upsert, got {other:?}"),
        }
    }

    #[test]
    fn apply_settings_trims_history_and_signals_once() {
        let (shared, ui_rx, mut signals) = test_shared();
        {
            let mut history = shared.history.lock().expect("history");
            for id in [1, 2, 3] {
                assert!(history.record(&blank(id), &[], false));
            }
        }
        let mut next = test_settings();
        next.history_max = 1;
        assert!(shared.apply_settings(next));
        assert_history(&shared, &[(3, "note 3")]);
        match signals.try_recv().expect("settings signal") {
            OutSignal::SettingsChanged => {}
            other => panic!("expected SettingsChanged, got {other:?}"),
        }
        match signals.try_recv().expect("history signal") {
            OutSignal::HistoryChanged => {}
            other => panic!("expected HistoryChanged, got {other:?}"),
        }
        match ui_rx.try_recv().expect("settings event") {
            UiEvent::SettingsChanged => {}
            other => panic!("expected SettingsChanged, got {other:?}"),
        }

        // Growing the cap emits settings-changed (the cap is a setting)
        // but no history signal, and drops no saved entry.
        let mut big = test_settings();
        big.history_max = 50;
        assert!(!shared.apply_settings(big));
        assert_eq!(signals.try_recv().unwrap(), OutSignal::SettingsChanged);
        assert!(signals.try_recv().is_err());
        assert_history(&shared, &[(3, "note 3")]);
    }

    #[test]
    fn apply_settings_keeps_the_startup_namespace() {
        let (shared, _, _) = test_shared();
        let mut next = test_settings();
        next.namespace = "other-namespace".into();
        shared.apply_settings(next);
        assert_eq!(
            shared.settings.read().expect("settings").namespace,
            "r2-d2-notifications"
        );
    }

    #[test]
    fn apply_overlay_rebuilds_from_the_startup_config() {
        let (shared, ui_rx, mut signals) = test_shared();
        {
            let mut history = shared.history.lock().expect("history");
            for id in [1, 2] {
                assert!(history.record(&blank(id), &[], false));
            }
        }
        let overlay = crate::settings::Overlay {
            history_max: Some(1),
            motion: Some(false),
            ..crate::settings::Overlay::default()
        };
        assert!(shared.apply_overlay(overlay.clone()));
        assert_history(&shared, &[(2, "note 2")]);
        {
            let settings = shared.settings.read().expect("settings");
            assert_eq!(settings.history_max, 1);
            assert!(!settings.motion);
            // Fields the overlay leaves alone come from the config.
            assert!(!settings.history_persist);
            assert_eq!(settings.timeout_normal_ms, 5_000);
        }
        assert!(matches!(
            signals.try_recv().expect("settings signal"),
            OutSignal::SettingsChanged
        ));
        assert!(matches!(
            signals.try_recv().expect("history signal"),
            OutSignal::HistoryChanged
        ));
        match ui_rx.try_recv().expect("settings event") {
            UiEvent::SettingsChanged => {}
            other => panic!("expected SettingsChanged, got {other:?}"),
        }

        // The same overlay again changes nothing and emits nothing.
        assert!(!shared.apply_overlay(overlay));
        assert!(signals.try_recv().is_err());
        assert!(ui_rx.try_recv().is_err());
    }

    #[test]
    fn patch_settings_writes_the_file_and_applies_it() {
        let _state = StateDir::lock();
        let path = theme::settings_path().expect("state dir");
        assert!(!path.exists());
        let (shared, ui_rx, mut signals) = test_shared();
        {
            let mut history = shared.history.lock().expect("history");
            for id in [1, 2, 3] {
                assert!(history.record(&blank(id), &[], false));
            }
        }

        // An absent field is unchanged; a value overrides.
        let patch: crate::settings::Patch =
            serde_json::from_str(r#"{"history_max": 2, "motion": false}"#).unwrap();
        assert!(shared.patch_settings(&patch).expect("patch"));
        let stored = crate::settings::load_overlay(&path);
        assert_eq!(stored.history_max, Some(2));
        assert_eq!(stored.motion, Some(false));
        {
            let settings = shared.settings.read().expect("settings");
            assert_eq!(settings.history_max, 2);
            assert!(!settings.motion);
        }
        assert_history(&shared, &[(3, "note 3"), (2, "note 2")]);
        assert_eq!(signals.try_recv().unwrap(), OutSignal::SettingsChanged);
        assert_eq!(signals.try_recv().unwrap(), OutSignal::HistoryChanged);
        match ui_rx.try_recv().expect("settings event") {
            UiEvent::SettingsChanged => {}
            other => panic!("expected SettingsChanged, got {other:?}"),
        }

        // A `null` resets the field; the file then holds the rest only.
        let reset: crate::settings::Patch = serde_json::from_str(r#"{"motion": null}"#).unwrap();
        assert!(shared.patch_settings(&reset).expect("reset"));
        let stored = crate::settings::load_overlay(&path);
        assert_eq!(stored.history_max, Some(2));
        assert_eq!(stored.motion, None);
        assert!(shared.settings.read().expect("settings").motion);

        // Resetting the last override deletes the file.
        let last: crate::settings::Patch =
            serde_json::from_str(r#"{"history_max": null}"#).unwrap();
        assert!(shared.patch_settings(&last).expect("last"));
        assert!(!path.exists());
        assert_eq!(
            shared.settings.read().expect("settings").history_max,
            crate::theme::DEFAULT_HISTORY_MAX
        );
    }

    #[test]
    fn a_patch_with_the_running_value_still_records_the_override() {
        let _state = StateDir::lock();
        let path = theme::settings_path().expect("state dir");
        let (shared, ui_rx, mut signals) = test_shared();
        // Setting the value that is already running records the override
        // in the file — a later `config.toml` change will not move it —
        // but nothing that runs changes, so no signal.
        let patch: crate::settings::Patch =
            serde_json::from_str(r#"{"timeout_normal_ms": 5000}"#).unwrap();
        assert!(!shared.patch_settings(&patch).expect("patch"));
        assert!(path.exists());
        assert_eq!(
            crate::settings::load_overlay(&path).timeout_normal_ms,
            Some(5_000)
        );
        assert!(signals.try_recv().is_err());
        assert!(ui_rx.try_recv().is_err());

        // The same patch again moves nothing at all: no second write, and
        // the file keeps the override it already holds.
        let before = std::fs::read_to_string(&path).unwrap();
        assert!(!shared.patch_settings(&patch).expect("again"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }

    #[test]
    fn apply_settings_persistence_switch_moves_the_file() {
        let _state = StateDir::lock();
        let dir = std::env::temp_dir().join(format!(
            "den-den-mushi-settings-file-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("settings file dir");
        let path = dir.join("history.json");
        let (shared, _ui_rx, _signals) = shared_with(HistoryLog::load(10, false, path.clone()));
        {
            let mut history = shared.history.lock().expect("history");
            for id in [1, 2] {
                assert!(history.record(&blank(id), &[], false));
            }
        }
        assert!(!path.exists());

        let mut on = test_settings();
        on.history_persist = true;
        assert!(!shared.apply_settings(on));
        shared.flush_history();
        let text = std::fs::read_to_string(&path).expect("stored on switch");
        assert!(text.contains("note 1"));
        assert!(text.contains("note 2"));

        let mut off = test_settings();
        off.history_persist = false;
        shared.apply_settings(off);
        {
            let mut guard = shared.history.lock().expect("history");
            guard.record(&blank(3), &[], false);
            guard.store();
        }
        assert_eq!(std::fs::read_to_string(&path).unwrap(), text);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The CLI and a future dashboard both talk to this object. Drive it on a
    /// private session bus, without GTK, and check the signals they observe.
    #[test]
    fn control_api_signals_on_a_private_bus() {
        let _state = StateDir::lock();
        let bus = PrivateBus::start();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio");
        runtime.block_on(exercise_control_api());
        drop(bus);
    }

    /// `--replace` takes the name from the running daemon, which asked for
    /// AllowReplacement. The replaced copy has to notice, so it can exit;
    /// before the watch it ran on nameless until logout.
    #[test]
    fn a_replaced_daemon_notices_it_lost_the_name() {
        let _state = StateDir::lock();
        let bus = PrivateBus::start();
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .expect("tokio");
        runtime.block_on(async {
            let owner = zbus::Connection::session().await.expect("session bus");
            let own = RequestNameFlags::AllowReplacement | RequestNameFlags::DoNotQueue;
            owner
                .request_name_with_flags("org.freedesktop.Notifications", own)
                .await
                .expect("own the name");
            let lost = name_lost(owner.clone(), NOTIFICATIONS_NAME);
            tokio::pin!(lost);

            // Poll the watch so its match rule is on the bus before anything
            // can replace the name under it.
            tokio::select! {
                _ = &mut lost => panic!("the watch fired on its own"),
                _ = tokio::time::sleep(std::time::Duration::from_millis(100)) => {}
            }

            // An unrelated signal on the same bus is not a NameLost, and
            // owning the name quietly is not losing it.
            zbus::Connection::session()
                .await
                .expect("session bus")
                .emit_signal(
                    None::<&str>,
                    "/com/skyguy/DenDenMushi",
                    "com.skyguy.DenDenMushi",
                    "Unrelated",
                    &(),
                )
                .await
                .expect("unrelated signal");
            tokio::select! {
                _ = &mut lost => panic!("an unrelated signal read as losing the name"),
                _ = tokio::time::sleep(std::time::Duration::from_millis(200)) => {}
            }

            // What `den-den-mushi --replace` does: take the name over.
            let replacement = zbus::Connection::session().await.expect("session bus");
            replacement
                .request_name_with_flags(
                    "org.freedesktop.Notifications",
                    own | RequestNameFlags::ReplaceExisting,
                )
                .await
                .expect("take the name");
            tokio::time::timeout(std::time::Duration::from_secs(5), &mut lost)
                .await
                .expect("the replaced copy never noticed");
        });
        drop(bus);
    }

    struct PrivateBus {
        child: std::process::Child,
        socket: PathBuf,
        previous: Option<OsString>,
    }

    impl PrivateBus {
        fn start() -> Self {
            let socket =
                std::env::temp_dir().join(format!("den-den-mushi-bus-{}", std::process::id()));
            let _ = std::fs::remove_file(&socket);
            let address = format!("unix:path={}", socket.display());
            let mut child = std::process::Command::new("dbus-daemon")
                .args([
                    "--session",
                    "--nofork",
                    "--address",
                    &address,
                    "--print-pid",
                ])
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::null())
                .spawn()
                .expect("dbus-daemon");
            let stdout = child.stdout.take().expect("dbus pid pipe");
            let mut pid_line = String::new();
            std::io::BufRead::read_line(&mut std::io::BufReader::new(stdout), &mut pid_line)
                .expect("dbus pid");
            assert!(
                !pid_line.trim().is_empty(),
                "dbus-daemon did not print a pid"
            );
            let previous = std::env::var_os("DBUS_SESSION_BUS_ADDRESS");
            std::env::set_var("DBUS_SESSION_BUS_ADDRESS", &address);
            Self {
                child,
                socket,
                previous,
            }
        }
    }

    impl Drop for PrivateBus {
        fn drop(&mut self) {
            let _ = self.child.kill();
            let _ = self.child.wait();
            let _ = std::fs::remove_file(&self.socket);
            match self.previous.take() {
                Some(value) => std::env::set_var("DBUS_SESSION_BUS_ADDRESS", value),
                None => std::env::remove_var("DBUS_SESSION_BUS_ADDRESS"),
            }
        }
    }

    #[zbus::proxy(
        interface = "org.freedesktop.Notifications",
        default_service = "org.freedesktop.Notifications",
        default_path = "/org/freedesktop/Notifications"
    )]
    trait NoteBus {
        fn notify(
            &self,
            app_name: &str,
            replaces_id: u32,
            app_icon: &str,
            summary: &str,
            body: &str,
            actions: Vec<String>,
            hints: HashMap<String, OwnedValue>,
            expire_timeout: i32,
        ) -> zbus::Result<u32>;

        #[zbus(signal)]
        fn notification_closed(&self, id: u32, reason: u32) -> zbus::Result<()>;

        #[zbus(signal)]
        fn action_invoked(&self, id: u32, action_key: &str) -> zbus::Result<()>;
    }

    async fn exercise_control_api() {
        let (ui_tx, ui_rx) = std::sync::mpsc::channel();
        let (_cmd_tx, cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let config_dir = theme::state_dir().expect("state dir").join("cfg");
        std::fs::create_dir_all(&config_dir).expect("config dir");
        let real_config = config_dir.join("real-config.toml");
        let config_bytes = b"# keep this comment\nhistory_max = 40\nnamespace = \"kept\"\n";
        std::fs::write(&real_config, config_bytes).expect("config");
        let config_path = config_dir.join("config.toml");
        std::os::unix::fs::symlink(&real_config, &config_path).expect("symlink");
        let rules_path = config_dir.join("rules.toml");
        serve(
            test_config(),
            RuleSet::new(Vec::new()),
            rules_path,
            Arc::new(AtomicBool::new(false)),
            ui_tx,
            cmd_rx,
            false,
        )
        .await
        .expect("serve");

        let connection = zbus::Connection::session().await.expect("session bus");

        // Two names, two owners: the control object answers only under
        // com.skyguy.DenDenMushi, never under org.freedesktop.Notifications.
        let dbus = zbus::fdo::DBusProxy::new(&connection)
            .await
            .expect("dbus proxy");
        let notes_owner = dbus
            .get_name_owner(zbus::names::BusName::try_from(NOTIFICATIONS_NAME).unwrap())
            .await
            .expect("notifications owner");
        let control_owner = dbus
            .get_name_owner(zbus::names::BusName::try_from(CONTROL_NAME).unwrap())
            .await
            .expect("control owner");
        assert_ne!(notes_owner, control_owner);
        let stray = ControlProxy::builder(&connection)
            .destination(NOTIFICATIONS_NAME)
            .expect("destination")
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()
            .await
            .expect("stray proxy");
        assert!(
            stray.visible().await.is_err(),
            "the control interface must not answer under org.freedesktop.Notifications"
        );
        assert!(
            stray.invoke().await.is_err(),
            "Invoke must not answer under org.freedesktop.Notifications"
        );

        let control = ControlProxy::builder(&connection)
            .cache_properties(zbus::proxy::CacheProperties::Yes)
            .build()
            .await
            .expect("control proxy");
        assert!(!control.do_not_disturb().await.expect("read dnd"));
        let mut dnd_changes = control.receive_do_not_disturb_changed().await;

        control.set_do_not_disturb(true).await.expect("set dnd");
        assert!(next_dnd_value(&mut dnd_changes, true).await);
        assert!(theme::read_dnd());
        control.set_do_not_disturb(false).await.expect("clear dnd");
        assert!(!next_dnd_value(&mut dnd_changes, false).await);
        assert!(!theme::read_dnd());
        // Setting the same value again does not emit another change.
        control
            .set_do_not_disturb(false)
            .await
            .expect("set dnd again");

        let notes = NoteBusProxy::new(&connection).await.expect("note proxy");
        let first = notes
            .notify(
                "Spotify",
                0,
                "",
                "Now playing",
                "Jet Plane",
                vec![],
                HashMap::new(),
                -1,
            )
            .await
            .expect("notify");
        let second = notes
            .notify(
                "Mail",
                0,
                "",
                "New message",
                "From sky",
                vec!["default".into(), "Open".into()],
                HashMap::new(),
                5_000,
            )
            .await
            .expect("notify");
        assert!(second > first);

        let mut closed = notes
            .receive_notification_closed()
            .await
            .expect("closed stream");
        let mut invoked = notes.receive_action_invoked().await.expect("action stream");

        control.invoke().await.expect("invoke");
        let action = next_stream(&mut invoked).await;
        let action_args = action.args().expect("action args");
        assert_eq!(action_args.id, second);
        assert_eq!(action_args.action_key, "default");
        let close = next_stream(&mut closed).await;
        let close_args = close.args().expect("close args");
        assert_eq!(close_args.id, second);
        assert_eq!(close_args.reason, REASON_DISMISSED);
        assert_eq!(take_dismissals(&ui_rx), vec![second]);

        control.dismiss(false).await.expect("dismiss newest");
        let close = next_stream(&mut closed).await;
        let close_args = close.args().expect("close args");
        assert_eq!(close_args.id, first);
        assert_eq!(close_args.reason, REASON_DISMISSED);

        let third = notes
            .notify("System", 0, "", "One", "", vec![], HashMap::new(), -1)
            .await
            .expect("notify");
        let fourth = notes
            .notify("System", 0, "", "Two", "", vec![], HashMap::new(), -1)
            .await
            .expect("notify");
        control.dismiss(true).await.expect("dismiss all");
        let newest = next_stream(&mut closed).await;
        let older = next_stream(&mut closed).await;
        assert_eq!(newest.args().expect("close").id, fourth);
        assert_eq!(newest.args().expect("close").reason, REASON_DISMISSED);
        assert_eq!(older.args().expect("close").id, third);
        assert_eq!(older.args().expect("close").reason, REASON_DISMISSED);

        control.dismiss(false).await.expect("dismiss empty");
        control.invoke().await.expect("invoke empty");
        exercise_history(&control, &notes).await;
        exercise_rules_and_panel(&control, &ui_rx).await;
        exercise_settings(&control, &ui_rx).await;
    }

    async fn exercise_history(control: &ControlProxy<'_>, notes: &NoteBusProxy<'_>) {
        use futures_util::StreamExt;

        // Let HistoryChanged from the earlier notifications leave the bus
        // before this stream is subscribed.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let mut changed = control
            .receive_history_changed()
            .await
            .expect("history stream");

        let before = history_entries(control).await;
        assert!(before.len() >= 4, "earlier notifications were recorded");
        assert!(before.iter().all(|entry| entry.dismissed));
        assert!(before.windows(2).all(|pair| pair[0].id > pair[1].id));

        control.clear_history().await.expect("clear history");
        next_stream(&mut changed).await;
        assert!(history_entries(control).await.is_empty());
        control.clear_history().await.expect("clear empty");

        let live = notes
            .notify(
                "Spotify",
                0,
                "spotify",
                "Now playing",
                "Jet Plane",
                vec!["default".into(), "Open".into(), "pay".into(), "Pay".into()],
                HashMap::new(),
                -1,
            )
            .await
            .expect("notify live");
        next_stream(&mut changed).await;
        let listed = history_entries(control).await;
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].id, live);
        assert_eq!(listed[0].app_name, "Spotify");
        assert_eq!(listed[0].summary, "Now playing");
        assert_eq!(listed[0].body, "Jet Plane");
        assert_eq!(listed[0].urgency, "normal");
        assert!(!listed[0].dismissed);
        assert_eq!(
            listed[0].icon.kind,
            crate::history::HistoryIconKind::IconName
        );
        assert_eq!(listed[0].icon.value, "spotify");
        assert_eq!(listed[0].actions.len(), 2);
        assert_eq!(listed[0].actions[0].key, "default");

        let mut invoked = notes.receive_action_invoked().await.expect("action stream");
        let mut closed = notes
            .receive_notification_closed()
            .await
            .expect("closed stream");
        control.invoke_history(live).await.expect("invoke history");
        let action = next_stream(&mut invoked).await;
        let action_args = action.args().expect("action args");
        assert_eq!(action_args.id, live);
        assert_eq!(action_args.action_key, "default");
        let close = next_stream(&mut closed).await;
        assert_eq!(close.args().expect("close").reason, REASON_DISMISSED);
        next_stream(&mut changed).await;
        assert!(history_entries(control).await[0].dismissed);

        let gone = notes
            .notify(
                "Mail",
                0,
                "",
                "Old",
                "already closed",
                vec![],
                HashMap::new(),
                -1,
            )
            .await
            .expect("notify gone");
        next_stream(&mut changed).await;
        control.dismiss(false).await.expect("dismiss gone");
        next_stream(&mut changed).await;
        let mut late = notes
            .receive_action_invoked()
            .await
            .expect("late action stream");
        control
            .invoke_history(gone)
            .await
            .expect("invoke closed history");
        let none = tokio::time::timeout(std::time::Duration::from_millis(200), late.next()).await;
        assert!(
            none.is_err(),
            "InvokeHistory must not emit ActionInvoked after the notification closed"
        );

        let older = notes
            .notify("System", 0, "", "Keep", "", vec![], HashMap::new(), -1)
            .await
            .expect("notify keep");
        next_stream(&mut changed).await;
        let newer = notes
            .notify("System", 0, "", "Drop", "", vec![], HashMap::new(), -1)
            .await
            .expect("notify drop");
        next_stream(&mut changed).await;
        control.remove_history(newer).await.expect("remove history");
        next_stream(&mut changed).await;
        let left = history_entries(control).await;
        assert!(left.iter().any(|entry| entry.id == older));
        assert!(left.iter().all(|entry| entry.id != newer));
        control.remove_history(newer).await.expect("remove missing");

        control
            .set_do_not_disturb(true)
            .await
            .expect("dnd for history");
        let hidden = notes
            .notify(
                "Spotify",
                0,
                "",
                "hidden",
                "suppressed",
                vec![],
                HashMap::new(),
                -1,
            )
            .await
            .expect("notify suppressed");
        next_stream(&mut changed).await;
        let hidden_entry = history_entries(control)
            .await
            .into_iter()
            .find(|entry| entry.id == hidden)
            .expect("suppressed notification is history");
        assert!(hidden_entry.dismissed);
        assert_eq!(hidden_entry.summary, "hidden");
        control.set_do_not_disturb(false).await.expect("dnd off");
    }

    async fn exercise_settings(
        control: &ControlProxy<'_>,
        ui_rx: &std::sync::mpsc::Receiver<UiEvent>,
    ) {
        use std::os::unix::fs::PermissionsExt;

        while ui_rx.try_recv().is_ok() {}
        let path = theme::settings_path().expect("state dir");
        assert!(!path.exists());

        // The report before any change: values with their sources.
        let report = settings_report(control).await;
        assert_eq!(
            report["timeout_normal_ms"],
            serde_json::json!({
                "value": 5_000, "source": "default"
            })
        );
        assert_eq!(
            report["history_persist"],
            serde_json::json!({
                "value": false, "source": "config"
            })
        );
        assert_eq!(
            report["margin"],
            serde_json::json!({
                "value": null, "source": "default"
            })
        );
        // `namespace` is not runtime-changeable, so it is not reported.
        assert!(report.get("namespace").is_none());

        // A bad patch is rejected and writes nothing.
        for bad in [
            r#"{"namespace": "other"}"#,
            r#"{"motion": "yes"}"#,
            "{not json",
        ] {
            assert!(control.set_settings(bad).await.is_err(), "rejected: {bad}");
        }
        assert!(!path.exists());

        let mut changed = control
            .receive_settings_changed()
            .await
            .expect("settings stream");
        control
            .set_settings(r#"{"timeout_normal_ms": 9000, "motion": false}"#)
            .await
            .expect("set settings");
        next_stream(&mut changed).await;
        let report = settings_report(control).await;
        assert_eq!(
            report["timeout_normal_ms"],
            serde_json::json!({
                "value": 9_000, "source": "override"
            })
        );
        assert_eq!(
            report["motion"],
            serde_json::json!({
                "value": false, "source": "override"
            })
        );
        assert_eq!(
            report["timeout_low_ms"],
            serde_json::json!({
                "value": 4_000, "source": "default"
            })
        );
        let text = std::fs::read_to_string(&path).expect("overlay written");
        assert!(text.contains("\"timeout_normal_ms\": 9000"));
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // A patch that moves nothing emits nothing.
        control
            .set_settings(r#"{"timeout_normal_ms": 9000}"#)
            .await
            .expect("same settings");

        // A `null` resets one field; the others keep their overrides.
        control
            .set_settings(r#"{"motion": null}"#)
            .await
            .expect("reset motion");
        next_stream(&mut changed).await;
        let report = settings_report(control).await;
        assert_eq!(
            report["motion"],
            serde_json::json!({
                "value": true, "source": "default"
            })
        );
        assert_eq!(report["timeout_normal_ms"]["source"], "override");

        // Resetting the last override deletes the file.
        control
            .set_settings(r#"{"timeout_normal_ms": null}"#)
            .await
            .expect("reset last");
        next_stream(&mut changed).await;
        assert!(!path.exists());
        assert_eq!(
            settings_report(control).await["timeout_normal_ms"],
            serde_json::json!({"value": 5_000, "source": "default"})
        );

        // The three applies above each told the overlay to re-read its
        // insets and motion.
        for _ in 0..3 {
            match ui_rx.try_recv().expect("settings event") {
                UiEvent::SettingsChanged => {}
                other => panic!("expected SettingsChanged, got {other:?}"),
            }
        }
    }

    async fn settings_report(control: &ControlProxy<'_>) -> serde_json::Value {
        let json = control.settings().await.expect("settings report");
        serde_json::from_str(&json).expect("settings json")
    }

    async fn exercise_rules_and_panel(
        control: &ControlProxy<'_>,
        ui_rx: &std::sync::mpsc::Receiver<UiEvent>,
    ) {
        use std::os::unix::fs::PermissionsExt;

        while ui_rx.try_recv().is_ok() {}
        let config_dir = theme::state_dir().expect("state dir").join("cfg");
        let config_path = config_dir.join("config.toml");
        let real_config = config_dir.join("real-config.toml");
        let rules_path = config_dir.join("rules.toml");
        let before = std::fs::read(&config_path).unwrap();
        assert!(config_path
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
        assert_eq!(control.rules().await.expect("rules"), "[]");

        let rejected = control.set_rule("Spotify", true, "nope", false).await;
        assert!(rejected.is_err(), "a bad timeout is rejected");
        assert_eq!(control.rules().await.expect("rules"), "[]");
        assert_eq!(std::fs::read(&config_path).unwrap(), before);
        assert!(!rules_path.exists());

        let mut changed = control.receive_rules_changed().await.expect("rules stream");
        control
            .set_rule("Spotify", true, "5s", false)
            .await
            .expect("set rule");
        next_stream(&mut changed).await;
        let rules = rules::rules_from_json(&control.rules().await.expect("rules")).unwrap();
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].app, "Spotify");
        assert!(rules[0].muted);
        assert_eq!(rules[0].timeout, RuleTimeout::FiveSeconds);
        assert!(!rules[0].bypass_dnd);

        assert_eq!(std::fs::read(&config_path).unwrap(), before);
        assert_eq!(std::fs::read(&real_config).unwrap(), before);
        assert!(config_path
            .symlink_metadata()
            .unwrap()
            .file_type()
            .is_symlink());
        let rules_text = std::fs::read_to_string(&rules_path).unwrap();
        assert!(rules_text.contains("Spotify"));
        assert!(rules_text.contains("5s"));
        let mode = std::fs::metadata(&rules_path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        control
            .set_rule("Spotify", false, "default", false)
            .await
            .expect("clear rule");
        next_stream(&mut changed).await;
        assert_eq!(control.rules().await.expect("rules"), "[]");
        assert_eq!(std::fs::read(&config_path).unwrap(), before);
        assert!(rules_path.exists());

        control.toggle_panel().await.expect("toggle panel");
        match ui_rx.try_recv().expect("toggle event") {
            UiEvent::TogglePanel => {}
            other => panic!("expected TogglePanel, got {other:?}"),
        }
    }

    async fn history_entries(control: &ControlProxy<'_>) -> Vec<crate::history::HistoryEntry> {
        let json = control.history().await.expect("history");
        crate::history::parse_entries(&json).expect("history json")
    }

    fn take_dismissals(events: &std::sync::mpsc::Receiver<UiEvent>) -> Vec<u32> {
        let mut ids = Vec::new();
        while let Ok(event) = events.try_recv() {
            if let UiEvent::Dismiss { id } = event {
                ids.push(id);
            }
        }
        ids
    }

    async fn next_dnd_value(
        changes: &mut zbus::proxy::PropertyStream<'_, bool>,
        want: bool,
    ) -> bool {
        use futures_util::StreamExt;

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        loop {
            let change = tokio::time::timeout_at(deadline, changes.next())
                .await
                .expect("timed out waiting for DoNotDisturb")
                .expect("dnd stream ended");
            let on = change.get().await.expect("dnd value");
            if on == want {
                return on;
            }
        }
    }

    async fn next_stream<S>(stream: &mut S) -> S::Item
    where
        S: futures_util::Stream + Unpin,
    {
        use futures_util::StreamExt;

        tokio::time::timeout(std::time::Duration::from_secs(2), stream.next())
            .await
            .expect("timed out waiting for a signal")
            .expect("signal stream ended")
    }

    fn scratch_dir(tag: &str) -> std::path::PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_nanos())
            .unwrap_or(0);
        let dir = std::env::temp_dir().join(format!(
            "den-den-mushi-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&dir).expect("scratch dir");
        dir
    }

    fn write_png(path: &Path, width: i32, height: i32) {
        use gtk4::gdk_pixbuf::{Colorspace, Pixbuf};
        let pixbuf = Pixbuf::new(Colorspace::Rgb, true, 8, width, height).expect("pixbuf");
        pixbuf.fill(0x3366_99ff);
        pixbuf.savev(path, "png", &[]).expect("png");
    }

    #[test]
    fn icon_files_must_be_bounded_regular_files() {
        let dir = scratch_dir("icon-kinds");
        let small = dir.join("small.png");
        write_png(&small, 16, 16);
        assert!(is_icon_file(&small));
        assert!(!is_icon_file(&dir));
        assert!(!is_icon_file(&dir.join("missing.png")));
        assert!(!is_icon_file(Path::new("/dev/null")));

        let empty = dir.join("empty.png");
        std::fs::write(&empty, b"").unwrap();
        assert!(!is_icon_file(&empty));

        let huge = dir.join("huge.png");
        std::fs::File::create(&huge)
            .unwrap()
            .set_len(MAX_ICON_FILE_BYTES + 1)
            .unwrap();
        assert!(!is_icon_file(&huge));
        assert!(read_icon_bytes(&huge).is_none());

        let fifo = dir.join("fifo.png");
        let c_path = std::ffi::CString::new(fifo.as_os_str().as_encoded_bytes()).unwrap();
        assert_eq!(unsafe { libc::mkfifo(c_path.as_ptr(), 0o600) }, 0);
        assert!(!is_icon_file(&fifo));
        // Opened non-blocking and refused on the descriptor: no writer needed.
        assert!(read_icon_bytes(&fifo).is_none());

        let mut hints = HashMap::new();
        hints.insert(
            "image-path".to_string(),
            OwnedValue::try_from(Value::from(fifo.to_str().unwrap())).unwrap(),
        );
        assert_eq!(
            icon_from_hints("", None, &hints),
            IconSource::Glyph(String::new())
        );
        assert_eq!(
            icon_from_hints(small.to_str().unwrap(), None, &HashMap::new()),
            IconSource::File(small.clone())
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn icon_decode_size_keeps_aspect_and_refuses_huge_headers() {
        assert_eq!(icon_decode_size(64, 32, 128), Some((64, 32)));
        assert_eq!(icon_decode_size(512, 256, 128), Some((128, 64)));
        assert_eq!(icon_decode_size(4096, 1, 128), Some((128, 1)));
        assert_eq!(icon_decode_size(0, 10, 128), None);
        assert_eq!(icon_decode_size(MAX_ICON_DIMENSION + 1, 10, 128), None);
        assert_eq!(icon_decode_size(10, i32::MAX, 128), None);
    }

    #[test]
    fn file_icons_reach_the_card_decoded_and_small() {
        let dir = scratch_dir("icon-decode");
        let wide = dir.join("wide.png");
        write_png(&wide, 400, 200);
        match load_icon_file(&wide) {
            Some(IconSource::Rgba {
                width,
                height,
                rgba,
            }) => {
                assert_eq!((width, height), (128, 64));
                assert_eq!(rgba.len(), 128 * 64 * 4);
            }
            other => panic!("expected a decoded icon, got {other:?}"),
        }

        let giant = dir.join("giant.png");
        write_png(&giant, MAX_ICON_DIMENSION + 1, 2);
        assert!(load_icon_file(&giant).is_none());

        let garbage = dir.join("garbage.png");
        std::fs::write(&garbage, b"not an image at all").unwrap();
        assert!(load_icon_file(&garbage).is_none());

        let mut note = blank(1);
        note.icon = IconSource::File(wide.clone());
        assert!(matches!(
            for_display(note.clone()).icon,
            IconSource::Rgba { .. }
        ));
        note.icon = IconSource::File(garbage);
        assert_eq!(for_display(note).icon, IconSource::Glyph(String::new()));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn wire_hints(entries: Vec<(&str, Value<'_>)>) -> Hints {
        use zbus::zvariant::serialized::Context;
        let map: HashMap<&str, Value<'_>> = entries.into_iter().collect();
        let ctxt = Context::new_dbus(zbus::zvariant::LE, 0);
        let data = zbus::zvariant::to_bytes(ctxt, &map).expect("encode hints");
        let (hints, _): (Hints, usize) = data.deserialize().expect("decode hints");
        hints
    }

    fn image_value(width: i32, height: i32, has_alpha: bool, channels: i32) -> Value<'static> {
        let stride = width * channels;
        let mut bytes = vec![0u8; (stride * height) as usize];
        for (index, byte) in bytes.iter_mut().enumerate() {
            *byte = (index % 251) as u8;
        }
        Value::from(
            zbus::zvariant::StructureBuilder::new()
                .add_field(width)
                .add_field(height)
                .add_field(stride)
                .add_field(has_alpha)
                .add_field(8i32)
                .add_field(channels)
                .add_field(bytes)
                .build(),
        )
    }

    #[test]
    fn wire_hints_keep_basic_values_and_skip_containers() {
        let hints = wire_hints(vec![
            ("urgency", Value::from(2u8)),
            ("category", Value::from("email.arrived")),
            ("transient", Value::from(true)),
            ("value", Value::from(42i32)),
            ("list", Value::from(vec!["a", "b"])),
        ]);
        assert_eq!(hint_urgency(&hints.values), Urgency::Critical);
        assert_eq!(
            hint_string(&hints.values, "category").as_deref(),
            Some("email.arrived")
        );
        assert!(hint_flag(&hints.values, "transient"));
        assert!(hints.values.contains_key("value"));
        assert!(!hints.values.contains_key("list"));
        assert!(hints.image.is_none());
    }

    #[test]
    fn wire_image_data_is_decoded_small_and_never_kept_raw() {
        let hints = wire_hints(vec![("image-data", image_value(256, 128, true, 4))]);
        assert!(!hints.values.contains_key("image-data"));
        match hints.image {
            Some(IconSource::Rgba {
                width,
                height,
                rgba,
            }) => {
                assert_eq!((width, height), (128, 64));
                assert_eq!(rgba.len(), 128 * 64 * 4);
            }
            other => panic!("expected a small icon, got {other:?}"),
        }
        let legacy = wire_hints(vec![("image_data", image_value(16, 16, false, 3))]);
        assert!(matches!(
            icon_from_hints("spotify", legacy.image, &legacy.values),
            IconSource::Rgba {
                width: 16,
                height: 16,
                ..
            }
        ));
    }

    #[test]
    fn wire_image_data_over_the_caps_is_dropped() {
        let hints = wire_hints(vec![
            ("image-data", image_value(1024, 1024, true, 4)),
            ("category", Value::from("im")),
        ]);
        assert!(hints.image.is_none());
        assert!(hints.values.contains_key("category"));
        let hints = wire_hints(vec![("image-data", image_value(8, 8, true, 5))]);
        assert!(hints.image.is_none());
    }
}
