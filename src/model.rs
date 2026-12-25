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

/// Notification bodies may carry the freedesktop markup subset. Only these
/// tags reach Pango; any other tag is dropped and its text kept. `a`
/// becomes underlined text, so a card never opens a link a sender chose.
const BODY_TAGS: &[&str] = &[
    "b", "i", "u", "s", "tt", "sub", "sup", "small", "big", "span", "a",
];

/// `span` keeps color and style only: a size, font, or rise from the
/// sender could blow a card past its clamp.
const SPAN_ATTRS: &[&str] = &[
    "foreground",
    "fgcolor",
    "color",
    "background",
    "bgcolor",
    "weight",
    "style",
    "underline",
    "strikethrough",
];

/// Deeper nesting than this is dropped rather than handed to Pango.
const MAX_TAG_DEPTH: usize = 16;

/// A body as Pango markup that always parses. Allowed tags are rebuilt
/// from scratch, unknown tags and images are dropped, `<br>` is a line
/// break, a stray `<`, `>`, or `&` is escaped, and every tag left open is
/// closed. Escaped entities pass through unchanged.
pub fn body_markup(body: &str) -> String {
    sanitize_body(body, true)
}

/// The same body with every tag dropped: the fallback when Pango refuses
/// a value inside an allowed tag.
pub fn body_markup_plain(body: &str) -> String {
    sanitize_body(body, false)
}

/// Keep the first `max` lines of sanitized body markup, ending the last
/// kept line with an ellipsis when lines were dropped. Returns the markup,
/// still balanced, and how many lines it holds.
pub fn clamp_paragraphs(markup: &str, max: usize) -> (String, usize) {
    let max = max.max(1);
    let count = markup.split('\n').count();
    if count <= max {
        return (markup.to_string(), count);
    }
    let cut = markup
        .match_indices('\n')
        .nth(max - 1)
        .map(|(index, _)| index)
        .unwrap_or(markup.len());
    (body_markup(&format!("{}\u{2026}", &markup[..cut])), max)
}

struct BodyTag<'a> {
    name: String,
    closing: bool,
    self_closing: bool,
    attrs: Vec<(&'a str, &'a str)>,
}

fn sanitize_body(body: &str, keep_tags: bool) -> String {
    let mut out = String::with_capacity(body.len() + 16);
    let mut open: Vec<&'static str> = Vec::new();
    let ends = tag_ends(body.as_bytes());
    let mut rest = body;
    while let Some(c) = rest.chars().next() {
        match c {
            '<' => {
                let at = body.len() - rest.len();
                let end = ends.get(at + 1).copied().flatten().map(|end| end - at);
                if let Some((tag, len)) = parse_body_tag(rest, end) {
                    apply_body_tag(&tag, keep_tags, &mut out, &mut open);
                    rest = &rest[len..];
                    continue;
                }
                out.push_str("&lt;");
            }
            '>' => out.push_str("&gt;"),
            '&' => {
                if let Some(len) = entity_len(rest) {
                    out.push_str(&rest[..len]);
                    rest = &rest[len..];
                    continue;
                }
                out.push_str("&amp;");
            }
            '\r' => {
                if !rest[1..].starts_with('\n') {
                    out.push('\n');
                }
            }
            '\n' | '\t' => out.push(c),
            c if c.is_control() || is_xml_nonchar(c) => {}
            c => out.push(c),
        }
        rest = &rest[c.len_utf8()..];
    }
    while let Some(name) = open.pop() {
        push_close(&mut out, name);
    }
    out
}

fn apply_body_tag(
    tag: &BodyTag<'_>,
    keep_tags: bool,
    out: &mut String,
    open: &mut Vec<&'static str>,
) {
    if tag.name == "br" {
        if !tag.closing {
            out.push('\n');
        }
        return;
    }
    if !keep_tags {
        return;
    }
    let Some(name) = BODY_TAGS.iter().copied().find(|known| *known == tag.name) else {
        return;
    };
    if tag.closing {
        if let Some(depth) = open.iter().rposition(|open_name| *open_name == name) {
            while open.len() > depth {
                if let Some(inner) = open.pop() {
                    push_close(out, inner);
                }
            }
        }
        return;
    }
    if tag.self_closing || open.len() >= MAX_TAG_DEPTH {
        return;
    }
    match name {
        "a" => out.push_str("<u>"),
        "span" => {
            out.push_str("<span");
            for (key, value) in &tag.attrs {
                let key = key.to_ascii_lowercase();
                if SPAN_ATTRS.contains(&key.as_str()) {
                    out.push(' ');
                    out.push_str(&key);
                    out.push_str("=\"");
                    out.push_str(&escape_attr(value));
                    out.push('"');
                }
            }
            out.push('>');
        }
        _ => {
            out.push('<');
            out.push_str(name);
            out.push('>');
        }
    }
    open.push(name);
}

fn push_close(out: &mut String, name: &str) {
    out.push_str("</");
    out.push_str(if name == "a" { "u" } else { name });
    out.push('>');
}

/// A tag at the start of `text` and its byte length. Anything that is not
/// a well-formed tag (`a < b`, `<3`, an unclosed `<b`) is `None` and is
/// shown as text.
///
/// `end` is where the tag's `>` sits, from [`tag_ends`].
fn parse_body_tag(text: &str, end: Option<usize>) -> Option<(BodyTag<'_>, usize)> {
    let end = end?;
    let mut inner = &text[1..end];
    let closing = inner.starts_with('/');
    if closing {
        inner = &inner[1..];
    }
    let self_closing = inner.ends_with('/');
    if self_closing {
        inner = &inner[..inner.len() - 1];
    }
    let name_len = inner
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric())
        .count();
    if name_len == 0 || !inner.as_bytes()[0].is_ascii_alphabetic() {
        return None;
    }
    let name = inner[..name_len].to_ascii_lowercase();
    let attrs = parse_body_attrs(&inner[name_len..])?;
    if closing && !attrs.is_empty() {
        return None;
    }
    Some((
        BodyTag {
            name,
            closing,
            self_closing,
            attrs,
        },
        end + 1,
    ))
}

fn parse_body_attrs(mut text: &str) -> Option<Vec<(&str, &str)>> {
    let mut attrs = Vec::new();
    loop {
        let trimmed = text.trim_start();
        if trimmed.is_empty() {
            return Some(attrs);
        }
        if trimmed.len() == text.len() {
            // An attribute must be separated from the name or the last value.
            return None;
        }
        let key_len = trimmed
            .bytes()
            .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b':'))
            .count();
        if key_len == 0 {
            return None;
        }
        let key = &trimmed[..key_len];
        let after = trimmed[key_len..]
            .trim_start()
            .strip_prefix('=')?
            .trim_start();
        let (value, consumed) = match after.as_bytes().first() {
            Some(&q @ (b'"' | b'\'')) => {
                let close = after[1..].find(q as char)? + 1;
                (&after[1..close], close + 1)
            }
            Some(_) => {
                let len = after
                    .find(|c: char| c.is_whitespace())
                    .unwrap_or(after.len());
                (&after[..len], len)
            }
            None => return None,
        };
        attrs.push((key, value));
        text = &after[consumed..];
    }
}

/// For each byte offset, where a tag scan that starts there outside quotes
/// finds its closing `>`: a quote skips to its partner, and an unquoted `<`
/// or the end of the text means no tag. A tag opened at `i` ends at
/// `ends[i + 1]`. Built right to left in one pass, so a body full of
/// unclosed `<"` costs linear time instead of a rescan per `<`.
fn tag_ends(bytes: &[u8]) -> Vec<Option<usize>> {
    let mut ends = vec![None; bytes.len() + 1];
    let mut next_double: Option<usize> = None;
    let mut next_single: Option<usize> = None;
    for index in (0..bytes.len()).rev() {
        ends[index] = match bytes[index] {
            b'>' => Some(index),
            b'<' => None,
            b'"' => next_double.and_then(|close| ends[close + 1]),
            b'\'' => next_single.and_then(|close| ends[close + 1]),
            _ => ends[index + 1],
        };
        match bytes[index] {
            b'"' => next_double = Some(index),
            b'\'' => next_single = Some(index),
            _ => {}
        }
    }
    ends
}

/// U+FFFE and U+FFFF are not XML characters; GMarkup refuses them, which
/// would blank the card.
fn is_xml_nonchar(c: char) -> bool {
    matches!(c, '\u{FFFE}' | '\u{FFFF}')
}

/// Longest entity looked at: `&`, up to 11 name bytes, `;`. A bare `&`
/// therefore looks ahead a bounded distance, not to the end of the body.
const MAX_ENTITY_LEN: usize = 13;

/// Byte length of a markup entity at the start of `text`, when it is one
/// GMarkup accepts and it names a printable character.
fn entity_len(text: &str) -> Option<usize> {
    let semi = text
        .bytes()
        .take(MAX_ENTITY_LEN)
        .skip(1)
        .position(|byte| byte == b';')?
        + 1;
    let name = &text[1..semi];
    let ok = match name {
        "amp" | "lt" | "gt" | "quot" | "apos" => true,
        _ => {
            let code =
                if let Some(hex) = name.strip_prefix("#x").or_else(|| name.strip_prefix("#X")) {
                    u32::from_str_radix(hex, 16).ok()
                } else if let Some(dec) = name.strip_prefix('#') {
                    dec.parse::<u32>().ok()
                } else {
                    None
                };
            code.and_then(char::from_u32)
                .is_some_and(|c| (!c.is_control() || c == '\n' || c == '\t') && !is_xml_nonchar(c))
        }
    };
    ok.then_some(semi + 1)
}

fn escape_attr(value: &str) -> String {
    let decoded = value
        .replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&");
    let mut out = String::with_capacity(decoded.len());
    for c in decoded.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out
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

    fn parses(markup: &str) -> bool {
        gtk4::pango::parse_markup(markup, '\0').is_ok()
    }

    #[test]
    fn body_markup_keeps_bold_italic_and_underline() {
        let out = body_markup("<b>bold</b> <i>it</i> <U>under</U>");
        assert_eq!(out, "<b>bold</b> <i>it</i> <u>under</u>");
        assert!(parses(&out));
    }

    #[test]
    fn body_markup_turns_links_into_underlined_text() {
        let out = body_markup("see <a href='https://example.com'>example</a> and <b>bold</b>");
        assert_eq!(out, "see <u>example</u> and <b>bold</b>");
        let out = body_markup("<a href=\"https://x.test/?a=1&amp;b=2\">x</a>");
        assert_eq!(out, "<u>x</u>");
        assert!(parses(&out));
    }

    #[test]
    fn body_markup_closes_broken_and_crossed_tags() {
        assert_eq!(body_markup("<b>bold"), "<b>bold</b>");
        assert_eq!(body_markup("x</i>y"), "xy");
        assert_eq!(body_markup("<b><i>x</b>y</i>"), "<b><i>x</i></b>y");
        assert_eq!(body_markup("<b"), "&lt;b");
        for hostile in ["<b><i>x</b>y</i>", "<u><b>", "</span></a>", "<b/>x"] {
            assert!(parses(&body_markup(hostile)), "{hostile}");
        }
    }

    #[test]
    fn body_markup_drops_unknown_tags_and_images() {
        assert_eq!(
            body_markup("<script>alert(1)</script><blink>x</blink>"),
            "alert(1)x"
        );
        assert_eq!(
            body_markup("hello <img src=\"http://x\"> there"),
            "hello  there"
        );
        let hostile = "<im<img src=\"http://a/decoy.png\">g src=\"http://a/beacon.png\">";
        let out = body_markup(hostile);
        assert!(!out.contains("<im"));
        assert!(parses(&out));
    }

    #[test]
    fn body_markup_escapes_bare_ampersands_and_angles() {
        assert_eq!(
            body_markup("Tom & Jerry &amp; co &lt;3 &#38; &#x26; &bogus; &#0;"),
            "Tom &amp; Jerry &amp; co &lt;3 &#38; &#x26; &amp;bogus; &amp;#0;"
        );
        assert_eq!(body_markup("a < b > c"), "a &lt; b &gt; c");
        assert_eq!(body_markup("x <3"), "x &lt;3");
        assert_eq!(body_markup("if a<b and c>d"), "if a&lt;b and c&gt;d");
        for text in ["&", "&amp;", "<", "a & b < c", "&#xZZ;"] {
            assert!(parses(&body_markup(text)), "{text}");
        }
    }

    #[test]
    fn body_markup_turns_breaks_into_newlines() {
        assert_eq!(
            body_markup("one<br>two<br/>three<br />four\r\nfive"),
            "one\ntwo\nthree\nfour\nfive"
        );
    }

    #[test]
    fn body_markup_keeps_only_color_and_style_on_span() {
        let out = body_markup(
            "<span foreground=\"red\" size=\"99999\" font=\"Sans 200\" weight='bold'>x</span>",
        );
        assert_eq!(out, "<span foreground=\"red\" weight=\"bold\">x</span>");
        let out = body_markup("<span color=\"&quot;><b>\">x</span>");
        assert_eq!(out, "<span color=\"&quot;&gt;&lt;b&gt;\">x</span>");
    }

    #[test]
    fn body_markup_plain_has_no_tags() {
        let out = body_markup_plain("<b>bold</b> & <a href=\"x\">link</a><br>next");
        assert_eq!(out, "bold &amp; link\nnext");
        assert!(parses(&out));
    }

    #[test]
    fn clamp_paragraphs_keeps_the_first_lines_balanced() {
        let body = body_markup("<b>one\ntwo</b>\nthree\nfour");
        assert_eq!(
            clamp_paragraphs(&body, 3),
            ("<b>one\ntwo</b>\nthree\u{2026}".into(), 3)
        );
        assert_eq!(clamp_paragraphs(&body, 1), ("<b>one\u{2026}</b>".into(), 1));
        assert_eq!(clamp_paragraphs("short", 3), ("short".into(), 1));
        assert_eq!(clamp_paragraphs("a\nb", 2), ("a\nb".into(), 2));
        assert!(parses(&clamp_paragraphs(&body, 1).0));
    }

    #[test]
    fn body_markup_escapes_xml_nonchar_entities() {
        for entity in ["&#xFFFE;", "&#x0FFFE;", "&#065534;", "&#xFFFF;", "&#65535;"] {
            let out = body_markup(&format!("a{entity}b"));
            assert_eq!(out, format!("a&amp;{}b", &entity[1..]));
            assert!(parses(&out), "{entity}");
        }
        assert_eq!(body_markup("&#xFFFD;"), "&#xFFFD;");
        assert_eq!(body_markup("a\u{FFFE}b\u{FFFF}c"), "abc");
    }

    #[test]
    fn body_markup_scans_hostile_bodies_in_linear_time() {
        let started = std::time::Instant::now();
        for body in [
            format!("head {} tail", "<\"".repeat(200_000)),
            format!("head {} tail", "&".repeat(400_000)),
            format!("head {} tail", "<a b='".repeat(100_000)),
        ] {
            let out = body_markup(&body);
            assert!(out.starts_with("head "));
            assert!(out.ends_with(" tail"));
            assert!(parses(&out));
        }
        assert_eq!(body_markup("<\"<b>x</b>"), "&lt;\"<b>x</b>");
        assert_eq!(body_markup("<a href=\"x>y\">z</a>"), "<u>z</u>");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn body_markup_caps_nesting() {
        let deep = "<b>".repeat(100) + "x";
        let out = body_markup(&deep);
        assert_eq!(out.matches("<b>").count(), MAX_TAG_DEPTH);
        assert!(parses(&out));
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
