//! Notification records, urgency, do-not-disturb, and body markup.
//!
//! Nothing in this module touches GTK or D-Bus, so the rules can be tested
//! without a session bus or a compositor.

use serde_json::Value;
use std::path::PathBuf;

pub const REASON_EXPIRED: u32 = 1;
/// Freedesktop `NotificationClosed` reason: the user dismissed the notification.
pub const REASON_DISMISSED: u32 = 2;
pub const REASON_CLOSED: u32 = 3;

/// Cards currently on screen, oldest first.
///
/// The newest card is the last one shown. A later `replaces_id` updates that
/// card in place and does not move it, which matches the stack on screen.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VisibleCards {
    ids: Vec<u32>,
}

impl VisibleCards {
    pub fn insert_new(&mut self, id: u32) {
        if id == 0 || self.ids.contains(&id) {
            return;
        }
        self.ids.push(id);
    }

    pub fn remove(&mut self, id: u32) -> bool {
        let before = self.ids.len();
        self.ids.retain(|existing| *existing != id);
        self.ids.len() != before
    }

    pub fn newest(&self) -> Option<u32> {
        self.ids.last().copied()
    }

    /// Ids a dismiss request closes, newest first.
    ///
    /// `all` closes every visible card. Otherwise only the newest one.
    pub fn dismiss(&mut self, all: bool) -> Vec<u32> {
        if all {
            let mut ids = std::mem::take(&mut self.ids);
            ids.reverse();
            ids
        } else {
            self.ids.pop().into_iter().collect()
        }
    }
}

/// Nerd Font (Material) fallbacks used when a notification has no image.
/// Code points match JetBrainsMono Nerd Font 3.3.
pub const GLYPH_BELL: &str = "\u{f009a}";
pub const GLYPH_ALERT: &str = "\u{f0026}";
pub const GLYPH_BATTERY: &str = "\u{f007b}";
pub const GLYPH_MESSAGE: &str = "\u{f036a}";
pub const GLYPH_EMAIL: &str = "\u{f01ee}";
pub const GLYPH_MUSIC: &str = "\u{f075a}";
pub const GLYPH_WEB: &str = "\u{f059f}";
pub const GLYPH_TERMINAL: &str = "\u{f018d}";
/// nf-md-chevron_right / nf-md-chevron_down. Same Material set as the app glyphs.
pub const GLYPH_CHEVRON_RIGHT: &str = "\u{f0142}";
pub const GLYPH_CHEVRON_DOWN: &str = "\u{f0140}";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Urgency {
    Low = 0,
    Normal = 1,
    Critical = 2,
}

impl Urgency {
    pub fn from_byte(value: u8) -> Self {
        match value {
            0 => Self::Low,
            2 => Self::Critical,
            _ => Self::Normal,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IconSource {
    Glyph(String),
    File(PathBuf),
    IconName(String),
    Rgba {
        width: i32,
        height: i32,
        rgba: Vec<u8>,
    },
}

#[derive(Clone, Debug)]
pub struct Note {
    pub id: u32,
    pub app_name: String,
    pub summary: String,
    pub body: String,
    pub icon: IconSource,
    /// Drawn when `icon` is a theme name the icon theme does not have.
    pub glyph_fallback: String,
    pub actions: Vec<(String, String)>,
    pub has_default: bool,
    pub urgency: Urgency,
    pub battery: bool,
    /// `None` stays up until the user or a client dismisses it.
    pub expire_ms: Option<u64>,
    pub exec: Option<Vec<String>>,
    pub created_unix: i64,
    /// `x-dunst-stack-tag` or `x-canonical-private-synchronous`. The same
    /// app and tag replace the open card in place.
    pub stack_tag: Option<String>,
}

/// Critical notifications, and the desktop's own action toasts, stay visible
/// while do-not-disturb is on. Everything else is dropped.
pub fn allows_popup(dnd: bool, app_name: &str, urgency: Urgency) -> bool {
    if !dnd {
        return true;
    }
    if urgency == Urgency::Critical {
        return true;
    }
    matches!(app_name, "r2-d2-action" | "k2so" | "den-den-mushi")
}

pub fn is_battery(category: &str, app: &str, summary: &str, body: &str) -> bool {
    let category = category.to_ascii_lowercase();
    if category.split('.').any(|part| part == "battery") {
        return true;
    }
    let app = app.to_ascii_lowercase();
    if app.contains("battery") || app == "upower" || app == "powerdevil" {
        return true;
    }
    let hay = format!("{summary} {body}").to_ascii_lowercase();
    hay.contains("low battery") || hay.contains("battery low") || hay.contains("battery is low")
}

pub fn expire_ms(
    requested: i32,
    urgency: Urgency,
    resident: bool,
    low_default: u64,
    normal_default: u64,
) -> Option<u64> {
    // Critical cards stay until the user or the sender dismisses them,
    // even when the client asked for a timeout.
    if urgency == Urgency::Critical || resident || requested == 0 {
        return None;
    }
    if requested > 0 {
        return Some(requested as u64);
    }
    match urgency {
        Urgency::Low => Some(low_default),
        Urgency::Normal => Some(normal_default),
        Urgency::Critical => None,
    }
}

/// Relative age shown on a card. Under a minute stays "now"; after that
/// the unit steps through minutes, hours, and days.
pub fn relative_time(created_unix: i64, now_unix: i64) -> String {
    let elapsed = (now_unix - created_unix).max(0);
    if elapsed < 60 {
        "now".to_string()
    } else if elapsed < 60 * 60 {
        format!("{}m", elapsed / 60)
    } else if elapsed < 60 * 60 * 24 {
        format!("{}h", elapsed / 3600)
    } else {
        format!("{}d", elapsed / 86400)
    }
}

/// GTK CSS has no `text-transform`, so the app line is uppercased here.
pub fn display_app(name: &str) -> String {
    let name = name.trim();
    if name.is_empty() {
        "NOTIFY".into()
    } else {
        name.to_uppercase()
    }
}

/// Action buttons kept per notification, not counting `default`.
pub const MAX_ACTIONS: usize = 8;
/// A longer action key is dropped, not cut: a cut key would come back in
/// `ActionInvoked` as a key the client never sent.
pub const MAX_ACTION_KEY_BYTES: usize = 256;
/// Button labels are cut to this many characters.
pub const MAX_ACTION_LABEL_CHARS: usize = 64;
/// Key/label pairs read from the flat list. The rest is ignored.
pub const MAX_ACTION_PAIRS_SCANNED: usize = 64;
/// A glyph is one icon, maybe a short emoji sequence. Longer hints are cut.
pub const MAX_GLYPH_BYTES: usize = 32;

/// The longest prefix of `text` that fits in `max` bytes and ends on a
/// character boundary.
pub fn truncate_bytes(text: &str, max: usize) -> &str {
    if text.len() <= max {
        return text;
    }
    let mut end = max;
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// The first `max` characters of `text`.
pub fn truncate_chars(text: &str, max: usize) -> &str {
    match text.char_indices().nth(max) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

/// The glyph cap shared by the bus, history, and the card.
pub fn cap_glyph(text: &str) -> &str {
    truncate_bytes(text, MAX_GLYPH_BYTES)
}

/// A key/label pair within the caps: the key whole, the label cut.
/// `None` for an empty or oversized key.
pub fn bound_action(key: &str, label: &str) -> Option<(String, String)> {
    if key.is_empty() || key.len() > MAX_ACTION_KEY_BYTES {
        return None;
    }
    Some((
        key.to_string(),
        truncate_chars(label, MAX_ACTION_LABEL_CHARS).to_string(),
    ))
}

/// Freedesktop actions arrive as a flat list of key, label, key, label.
/// The `default` key is the left-click action and is not drawn as a button.
/// At most [`MAX_ACTIONS`] buttons are kept, from the first
/// [`MAX_ACTION_PAIRS_SCANNED`] pairs.
pub fn pair_actions(actions: &[String]) -> (Vec<(String, String)>, bool) {
    let mut pairs = Vec::new();
    let mut has_default = false;
    for pair in actions.chunks_exact(2).take(MAX_ACTION_PAIRS_SCANNED) {
        let (key, label) = (&pair[0], &pair[1]);
        if key == "default" {
            has_default = true;
        } else if label.is_empty() || pairs.len() >= MAX_ACTIONS {
            continue;
        } else if let Some(bounded) = bound_action(key, label) {
            pairs.push(bounded);
        }
    }
    (pairs, has_default)
}

/// Countdown left after `elapsed_ms` of monotonic time. A negative or
/// non-finite step drains nothing, and the result is never negative.
pub fn drain_countdown(remaining_ms: f64, elapsed_ms: f64) -> f64 {
    let step = if elapsed_ms.is_finite() && elapsed_ms > 0.0 {
        elapsed_ms
    } else {
        0.0
    };
    (remaining_ms - step).max(0.0)
}

pub fn glyph_for(
    app: &str,
    summary: &str,
    battery: bool,
    urgency: Urgency,
    hint: Option<&str>,
) -> String {
    if let Some(hint) = hint.map(str::trim).filter(|hint| !hint.is_empty()) {
        return cap_glyph(hint).to_string();
    }
    if battery {
        return GLYPH_BATTERY.to_string();
    }
    let hay = format!("{app} {summary}").to_ascii_lowercase();
    if hay.contains("mail") || hay.contains("thunderbird") || hay.contains("geary") {
        return GLYPH_EMAIL.to_string();
    }
    if hay.contains("spotify") || hay.contains("music") || hay.contains("rhythmbox") {
        return GLYPH_MUSIC.to_string();
    }
    if hay.contains("firefox")
        || hay.contains("chromium")
        || hay.contains("brave")
        || hay.contains("chrome")
        || hay.contains("browser")
    {
        return GLYPH_WEB.to_string();
    }
    if hay.contains("message")
        || hay.contains("chat")
        || hay.contains("slack")
        || hay.contains("discord")
        || hay.contains("signal")
    {
        return GLYPH_MESSAGE.to_string();
    }
    if hay.contains("terminal")
        || hay.contains("alacritty")
        || hay.contains("kitty")
        || hay.contains("foot")
        || hay.contains("shell")
    {
        return GLYPH_TERMINAL.to_string();
    }
    if urgency == Urgency::Critical {
        return GLYPH_ALERT.to_string();
    }
    GLYPH_BELL.to_string()
}

/// `r2-d2-exec-argv` is a JSON array of strings. A leading-dash program is
/// rejected so the hint cannot be read as an option. This does not sandbox
/// the command: any session peer can set the hint.
pub fn parse_exec_argv(value: &str) -> Option<Vec<String>> {
    let parsed: Value = serde_json::from_str(value).ok()?;
    let array = parsed.as_array()?;
    if array.is_empty() {
        return None;
    }
    let mut out = Vec::with_capacity(array.len());
    for item in array {
        out.push(item.as_str()?.to_string());
    }
    if out[0].is_empty() || out[0].starts_with('-') {
        return None;
    }
    Some(out)
}

/// Drop `<img>` tags without splicing the surrounding bytes into a new one.
///
/// A `<` opens a tag that runs to the next `>`. Only a tag whose own name is
/// `img` is removed. Deleting a shorter inner match would turn
/// `<im<img src="decoy">g src="beacon">` into a live image tag.
pub fn strip_image_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(open) = rest.find('<') {
        out.push_str(&rest[..open]);
        let after = &rest[open..];
        let close = after
            .find('>')
            .map(|index| index + 1)
            .unwrap_or(after.len());
        let tag = &after[..close];
        if !is_image_tag(tag) {
            out.push_str(tag);
        }
        rest = &after[close..];
    }
    out.push_str(rest);
    out
}

fn is_image_tag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    if bytes.first() != Some(&b'<') {
        return false;
    }
    let mut index = 1;
    while index < bytes.len() && !bytes[index].is_ascii_alphanumeric() {
        index += 1;
    }
    let start = index;
    while index < bytes.len() && bytes[index].is_ascii_alphanumeric() {
        index += 1;
    }
    bytes[start..index].eq_ignore_ascii_case(b"img")
}

pub fn prepare_body(body: &str) -> String {
    let stripped = strip_image_tags(body);
    stripped
        .replace("<br/>", "\n")
        .replace("<br />", "\n")
        .replace("<br>", "\n")
}

/// Largest `image-data` side accepted, in pixels.
pub const MAX_IMAGE_DATA_SIDE: i32 = 512;
/// Largest `image-data` pixel buffer accepted, padding included. Checked
/// before anything is decoded or copied.
pub const MAX_IMAGE_DATA_BYTES: usize = 2 * 1024 * 1024;
/// Longest side of an icon handed to the card, from `image-data` or a file.
pub const ICON_MAX_PX: i32 = 128;

/// `width` x `height` scaled to fit `max` on its longest side, aspect
/// kept. Sizes that already fit are returned as they are. Both sides must
/// be positive.
pub fn fit_within(width: i32, height: i32, max: i32) -> (i32, i32) {
    let longest = width.max(height);
    if longest <= max {
        return (width, height);
    }
    let scale = |side: i32| ((i64::from(side) * i64::from(max)) / i64::from(longest)).max(1) as i32;
    (scale(width), scale(height))
}

/// image-data is `(width, height, rowstride, has_alpha, bits, channels, bytes)`.
///
/// Only 8-bit RGB (3 channels, no alpha) and RGBA (4 channels, alpha) up to
/// [`MAX_IMAGE_DATA_SIDE`] are accepted, from at most
/// [`MAX_IMAGE_DATA_BYTES`]. The result is sampled straight from `data`
/// (nearest neighbour) into an RGBA icon no larger than [`ICON_MAX_PX`], so
/// no full-size copy is ever made. The last row may end at its last pixel,
/// as GdkPixbuf sends it.
pub fn decode_image_data(
    width: i32,
    height: i32,
    rowstride: i32,
    has_alpha: bool,
    bits: i32,
    channels: i32,
    data: &[u8],
) -> Option<IconSource> {
    if width <= 0
        || height <= 0
        || width > MAX_IMAGE_DATA_SIDE
        || height > MAX_IMAGE_DATA_SIDE
        || bits != 8
        || data.len() > MAX_IMAGE_DATA_BYTES
    {
        return None;
    }
    let channels = match (has_alpha, channels) {
        (true, 4) => 4,
        (false, 3) => 3,
        _ => return None,
    };
    let (w, h) = (width as usize, height as usize);
    let row_bytes = w * channels;
    let stride = usize::try_from(rowstride).ok()?;
    if stride < row_bytes {
        return None;
    }
    let need = stride.checked_mul(h - 1)?.checked_add(row_bytes)?;
    if data.len() < need {
        return None;
    }
    let (out_width, out_height) = fit_within(width, height, ICON_MAX_PX);
    let (out_w, out_h) = (out_width as usize, out_height as usize);
    let mut rgba = Vec::with_capacity(out_w * out_h * 4);
    for y in 0..out_h {
        let row = (y * h / out_h) * stride;
        for x in 0..out_w {
            let start = row + (x * w / out_w) * channels;
            let pixel = &data[start..start + channels];
            let alpha = if channels == 4 { pixel[3] } else { 255 };
            rgba.extend_from_slice(&[pixel[0], pixel[1], pixel[2], alpha]);
        }
    }
    Some(IconSource::Rgba {
        width: out_width,
        height: out_height,
        rgba,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn truncation_keeps_utf8_boundaries() {
        assert_eq!(truncate_bytes("abc", 8), "abc");
        // "é" is two bytes; cutting inside it backs off to the boundary.
        assert_eq!(truncate_bytes("aé", 2), "a");
        assert_eq!(truncate_bytes("aé", 3), "aé");
        assert_eq!(truncate_bytes("🔔🔔", 5), "🔔");
        assert_eq!(truncate_chars("héllo", 2), "hé");
        assert_eq!(truncate_chars("hé", 5), "hé");
    }

    #[test]
    fn actions_are_capped_in_count_key_and_label() {
        let mut flat = vec!["default".to_string(), "Open".to_string()];
        for index in 0..(MAX_ACTIONS + 5) {
            flat.push(format!("k{index}"));
            flat.push(format!("Label {index}"));
        }
        let (pairs, has_default) = pair_actions(&flat);
        assert!(has_default);
        assert_eq!(pairs.len(), MAX_ACTIONS);
        assert_eq!(pairs[0], ("k0".to_string(), "Label 0".to_string()));

        let long_key = "k".repeat(MAX_ACTION_KEY_BYTES + 1);
        let long_label = "é".repeat(MAX_ACTION_LABEL_CHARS + 10);
        let (pairs, _) =
            pair_actions(&[long_key, "Dropped".into(), "ok".into(), long_label.clone()]);
        assert_eq!(pairs.len(), 1);
        assert_eq!(pairs[0].0, "ok");
        assert_eq!(pairs[0].1.chars().count(), MAX_ACTION_LABEL_CHARS);
        assert!(long_label.starts_with(&pairs[0].1));
    }

    #[test]
    fn a_default_past_the_scan_window_is_ignored() {
        let mut flat = Vec::new();
        for index in 0..MAX_ACTION_PAIRS_SCANNED {
            flat.push(format!("k{index}"));
            flat.push(String::new());
        }
        flat.push("default".into());
        flat.push("Open".into());
        let (pairs, has_default) = pair_actions(&flat);
        assert!(pairs.is_empty());
        assert!(!has_default);
    }

    #[test]
    fn glyph_hints_are_capped() {
        let hint = "\u{f009a}".repeat(20);
        let glyph = glyph_for("app", "", false, Urgency::Normal, Some(&hint));
        assert!(glyph.len() <= MAX_GLYPH_BYTES);
        assert!(hint.starts_with(&glyph));
        assert!(!glyph.is_empty());
    }

    #[test]
    fn countdown_drains_by_elapsed_time_only() {
        assert_eq!(drain_countdown(1_000.0, 250.0), 750.0);
        assert_eq!(drain_countdown(100.0, 250.0), 0.0);
        assert_eq!(drain_countdown(100.0, -50.0), 100.0);
        assert_eq!(drain_countdown(100.0, f64::NAN), 100.0);
        assert_eq!(drain_countdown(100.0, 0.0), 100.0);
    }

    #[test]
    fn user_dismiss_reason_is_two() {
        assert_eq!(REASON_DISMISSED, 2);
    }

    #[test]
    fn dismiss_takes_the_newest_card_or_every_card() {
        let mut cards = VisibleCards::default();
        assert!(cards.dismiss(false).is_empty());
        assert!(cards.dismiss(true).is_empty());

        cards.insert_new(4);
        cards.insert_new(7);
        cards.insert_new(9);
        // A replace of an older id stays where it is.
        cards.insert_new(4);
        assert_eq!(cards.newest(), Some(9));

        assert_eq!(cards.dismiss(false), vec![9]);
        assert_eq!(cards.newest(), Some(7));
        assert_eq!(cards.dismiss(true), vec![7, 4]);
        assert!(cards.newest().is_none());
        assert!(!cards.remove(4));
    }

    #[test]
    fn removed_card_is_not_the_newest() {
        let mut cards = VisibleCards::default();
        cards.insert_new(1);
        cards.insert_new(2);
        cards.insert_new(3);
        assert!(cards.remove(3));
        assert_eq!(cards.newest(), Some(2));
        assert_eq!(cards.dismiss(false), vec![2]);
    }

    #[test]
    fn dnd_keeps_critical_and_desktop_actions() {
        assert!(!allows_popup(true, "Spotify", Urgency::Normal));
        assert!(!allows_popup(true, "notify-send", Urgency::Low));
        assert!(allows_popup(true, "notify-send", Urgency::Critical));
        assert!(allows_popup(true, "r2-d2-action", Urgency::Low));
        assert!(allows_popup(true, "k2so", Urgency::Normal));
        assert!(allows_popup(false, "Spotify", Urgency::Low));
    }

    #[test]
    fn battery_category_and_wording() {
        assert!(is_battery("device.battery", "", "", ""));
        assert!(is_battery("device", "UPower", "", ""));
        assert!(is_battery("", "GNOME", "Low battery", "12% remaining"));
        assert!(!is_battery(
            "im",
            "Messages",
            "bring a battery",
            "for the lantern"
        ));
    }

    #[test]
    fn timeouts_follow_the_client_and_urgency() {
        assert_eq!(expire_ms(1500, Urgency::Critical, false, 4000, 5000), None);
        assert_eq!(expire_ms(-1, Urgency::Critical, false, 4000, 5000), None);
        assert_eq!(expire_ms(0, Urgency::Normal, false, 4000, 5000), None);
        assert_eq!(expire_ms(-1, Urgency::Normal, true, 4000, 5000), None);
        assert_eq!(expire_ms(-1, Urgency::Low, false, 4000, 5000), Some(4000));
        assert_eq!(
            expire_ms(2500, Urgency::Normal, false, 4000, 5000),
            Some(2500)
        );
    }

    #[test]
    fn app_line_is_uppercased_in_code() {
        assert_eq!(display_app("Spotify"), "SPOTIFY");
        assert_eq!(display_app("  "), "NOTIFY");
    }

    #[test]
    fn relative_time_steps_through_units() {
        let start = 1_700_000_000;
        assert_eq!(relative_time(start, start), "now");
        assert_eq!(relative_time(start, start + 59), "now");
        assert_eq!(relative_time(start, start + 60), "1m");
        assert_eq!(relative_time(start, start + 120), "2m");
        assert_eq!(relative_time(start, start + 3600), "1h");
        assert_eq!(relative_time(start, start + 86_400), "1d");
        assert_eq!(relative_time(start + 10, start), "now");
    }

    #[test]
    fn actions_split_and_hide_the_default_key() {
        let (pairs, has_default) = pair_actions(&[
            "default".into(),
            "Open".into(),
            "pay".into(),
            "Pay".into(),
            "decline".into(),
            "Decline".into(),
        ]);
        assert!(has_default);
        assert_eq!(
            pairs,
            vec![
                ("pay".into(), "Pay".into()),
                ("decline".into(), "Decline".into())
            ]
        );
    }

    #[test]
    fn image_tag_strip_does_not_manufacture_a_tag() {
        let hostile = "<im<img src=\"http://a/decoy.png\">g src=\"http://a/beacon.png\">";
        // The inner match stays inside the outer tag, so nothing new is spliced together.
        assert_eq!(strip_image_tags(hostile), hostile);
        assert_eq!(
            strip_image_tags("hello <img src=\"http://x\"> there"),
            "hello  there"
        );
        assert_eq!(strip_image_tags("<b>bold</b>"), "<b>bold</b>");
    }

    #[test]
    fn exec_argv_rejects_a_leading_dash() {
        assert_eq!(
            parse_exec_argv(r#"["notify-send","hi"]"#).as_deref(),
            Some(["notify-send".to_string(), "hi".to_string()].as_slice())
        );
        assert!(parse_exec_argv(r#"["-rf","/"]"#).is_none());
        assert!(parse_exec_argv("not json").is_none());
    }

    #[test]
    fn image_data_expands_rgb_rows() {
        let data = [1, 2, 3, 4, 5, 6, 9, 9];
        let IconSource::Rgba {
            width,
            height,
            rgba,
        } = decode_image_data(2, 1, 8, false, 8, 3, &data).unwrap()
        else {
            panic!("expected rgba");
        };
        assert_eq!((width, height), (2, 1));
        assert_eq!(rgba, vec![1, 2, 3, 255, 4, 5, 6, 255]);
    }

    /// RGBA or RGB test image: red is the column, green the row, blue 7,
    /// alpha 200. `pad` bytes end every row but the last.
    fn pattern(width: usize, height: usize, channels: usize, pad: usize) -> Vec<u8> {
        let stride = width * channels + pad;
        let mut data = vec![0; stride * (height - 1) + width * channels];
        for y in 0..height {
            for x in 0..width {
                let at = y * stride + x * channels;
                data[at] = x as u8;
                data[at + 1] = y as u8;
                data[at + 2] = 7;
                if channels == 4 {
                    data[at + 3] = 200;
                }
            }
        }
        data
    }

    fn rgba(icon: Option<IconSource>) -> (i32, i32, Vec<u8>) {
        match icon {
            Some(IconSource::Rgba {
                width,
                height,
                rgba,
            }) => (width, height, rgba),
            other => panic!("expected rgba, got {other:?}"),
        }
    }

    #[test]
    fn image_data_channels_must_match_alpha() {
        let data = vec![0; 2 * 2 * 5];
        assert!(decode_image_data(2, 2, 10, true, 8, 5, &data).is_none());
        assert!(decode_image_data(2, 2, 8, false, 8, 4, &data).is_none());
        assert!(decode_image_data(2, 2, 6, true, 8, 3, &data).is_none());
        assert!(decode_image_data(2, 2, 8, true, 16, 4, &data).is_none());
        assert!(decode_image_data(2, 2, 8, true, 8, 4, &data).is_some());
        assert!(decode_image_data(2, 2, 6, false, 8, 3, &data).is_some());
    }

    #[test]
    fn image_data_over_the_size_caps_is_refused_before_decoding() {
        let data = vec![0; 16];
        assert!(
            decode_image_data(MAX_IMAGE_DATA_SIDE + 1, 1, 4 * 513, true, 8, 4, &data).is_none()
        );
        assert!(decode_image_data(1, 2048, 4, true, 8, 4, &data).is_none());
        assert!(decode_image_data(0, 1, 4, true, 8, 4, &data).is_none());
        assert!(decode_image_data(1, -1, 4, true, 8, 4, &data).is_none());
        let huge = vec![0; MAX_IMAGE_DATA_BYTES + 1];
        assert!(decode_image_data(1, 1, 4, true, 8, 4, &huge).is_none());
    }

    #[test]
    fn image_data_needs_a_valid_stride_and_enough_bytes() {
        let data = pattern(4, 4, 4, 0);
        assert!(decode_image_data(4, 4, 15, true, 8, 4, &data).is_none());
        assert!(decode_image_data(4, 4, -16, true, 8, 4, &data).is_none());
        assert!(decode_image_data(4, 4, 16, true, 8, 4, &data[..data.len() - 1]).is_none());
        assert!(decode_image_data(4, 4, 20, true, 8, 4, &data).is_none());
        // A short last row, as GdkPixbuf sends it, is enough.
        let padded = pattern(4, 4, 4, 4);
        assert_eq!(padded.len(), 20 * 3 + 16);
        let (width, height, pixels) = rgba(decode_image_data(4, 4, 20, true, 8, 4, &padded));
        assert_eq!((width, height), (4, 4));
        assert_eq!(&pixels[4 * 5..4 * 6], &[1, 1, 7, 200]);
    }

    #[test]
    fn image_data_is_downscaled_to_the_icon_size_keeping_aspect() {
        let data = pattern(256, 128, 4, 0);
        let (width, height, pixels) = rgba(decode_image_data(256, 128, 1024, true, 8, 4, &data));
        assert_eq!((width, height), (128, 64));
        assert_eq!(pixels.len(), 128 * 64 * 4);
        // Output (x, y) samples input (2x, 2y).
        let at = (10 * 128 + 33) * 4;
        assert_eq!(&pixels[at..at + 4], &[66, 20, 7, 200]);

        let data = pattern(512, 512, 3, 2);
        let (width, height, pixels) = rgba(decode_image_data(512, 512, 1538, false, 8, 3, &data));
        assert_eq!((width, height), (128, 128));
        assert_eq!(pixels.len(), 128 * 128 * 4);
        let at = (127 * 128 + 127) * 4;
        assert_eq!(
            &pixels[at..at + 4],
            &[(508 % 256) as u8, (508 % 256) as u8, 7, 255]
        );

        assert_eq!(fit_within(64, 32, 128), (64, 32));
        assert_eq!(fit_within(512, 1, 128), (128, 1));
        assert_eq!(fit_within(100, 512, 128), (25, 128));
    }
}
