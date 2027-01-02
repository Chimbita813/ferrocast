//! The main window: preview on top, then scenes, sources, audio mixer and controls.

use std::time::{Duration, Instant};

use chimcast_core::snap::{self, Guide};
use chimcast_core::{
    AudioSourceKind, DeviceKind, Id, Project, Rect, SoundProfile, VideoSourceKind,
    AUDIO_BITRATES_KBPS, STREAM_PRESETS,
};
use chimcast_media::output::OutputState;
use chimcast_win::{devices, Engine};
use egui::{Color32, CornerRadius, Pos2, Rect as ERect, Sense, Stroke, StrokeKind, Ui, Vec2};

use crate::painter::PREVIEW;
use crate::theme;

#[derive(Clone, Copy, PartialEq)]
enum Drag {
    Move,
    Resize,
}

#[derive(Clone, Copy, PartialEq)]
enum AddDialog {
    Image,
    Browser,
    /// Index into `WIDGETS`.
    Widget(usize),
}

/// Streamlabs widgets: (name, settings page, piece of its widget URL).
const WIDGETS: &[(&str, &str, &str)] = &[
    (
        "Alert Box",
        "https://streamlabs.com/dashboard#/alertbox",
        "alert-box",
    ),
    (
        "Chat Box",
        "https://streamlabs.com/dashboard#/chatbox",
        "chat-box",
    ),
    (
        "Event List",
        "https://streamlabs.com/dashboard#/eventlist",
        "event-list",
    ),
];

/// The Streamlabs settings page for a widget URL, if it is one.
fn widget_page(url: &str) -> Option<&'static str> {
    if !url.contains("streamlabs.com") {
        return None;
    }
    Some(
        WIDGETS
            .iter()
            .find(|(_, _, part)| url.contains(part))
            .map(|(_, page, _)| *page)
            .unwrap_or("https://streamlabs.com/dashboard"),
    )
}

#[derive(Default)]
enum Login {
    #[default]
    Idle,
    /// Asking Twitch for a code.
    Starting,
    /// Waiting for the user to approve `code` on twitch.tv.
    Waiting {
        code: String,
        url: String,
    },
    Done(chimcast_win::twitch_auth::Tokens),
    Failed(String),
}

#[derive(Default)]
pub struct UiState {
    add_dialog: Option<AddDialog>,
    show_connect: bool,
    hide_chat: bool,
    chat: Option<chimcast_media::chat::TwitchChat>,
    chat_channel: String,
    chat_seen: u64,
    chat_input: String,
    chat_error: Option<String>,
    /// Twitch login in progress, driven by a background thread.
    login: std::sync::Arc<std::sync::Mutex<Login>>,
    show_tests: bool,
    show_token: bool,
    /// Result of the last test alert, filled in by its background thread.
    alert_result: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    stream_error: Option<String>,
    selected: Option<Id>,
    drag: Option<Drag>,
    show_settings: bool,
    show_key: bool,
    image_path: String,
    browser_url: String,
    browser_size: [u32; 2],
    /// Edit buffer for the selected browser source: (item, url, size).
    browser_edit: Option<(Id, String, [u32; 2])>,
    message: Option<(String, Instant)>,
    recording_started: Option<Instant>,
    streaming_started: Option<Instant>,
    /// Updater status, filled in by the app each frame.
    pub update: Option<String>,
    /// "build 19", shown next to the logo.
    pub build: String,
    /// GitHub repository the scene template art comes from.
    pub repo: String,
    logo: Option<egui::TextureHandle>,
    /// Meter ballistics per audio source (and `MASTER` for the output).
    meters: std::collections::HashMap<u64, MeterState>,
    /// Item rect when the drag started, and how far the pointer has moved.
    drag_origin: Option<(Rect, Vec2)>,
    /// Smart guides shown while dragging.
    guides: Vec<Guide>,
    /// Go Live countdown in progress.
    countdown: Option<Instant>,
    /// "You're live" celebration in progress.
    celebrate: Option<Instant>,
    was_running: bool,
    show_templates: bool,
    /// The template artwork download has been started.
    templates_fetching: bool,
    /// Why the last template download failed.
    template_error: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    /// Scene card pictures, decoded once per file.
    thumbs: std::collections::HashMap<std::path::PathBuf, Option<egui::TextureHandle>>,
    /// Snapping is on unless this is set.
    no_snap: bool,
    /// Audio source picked from the mixer's "+" menu, added after the frame.
    add_audio: Option<(String, AudioSourceKind)>,
    show_monitor: bool,
    /// Playback devices and the Windows default, refreshed every few seconds
    /// while the monitor window is open.
    outputs: Option<(
        Instant,
        Vec<devices::OutputDevice>,
        Option<devices::OutputDevice>,
    )>,
}

/// Meter key for the master output.
const MASTER: u64 = u64::MAX;

/// Level meter ballistics: instant rise, smooth fall, peak hold for 1.5 s.
#[derive(Clone, Copy)]
struct MeterState {
    level: f32,
    peak: f32,
    peak_at: Instant,
}

impl MeterState {
    fn update(&mut self, target: f32) {
        // ~25 dB/s fall at 30 fps, like a PPM.
        const FALL: f32 = 0.014;
        self.level = if target > self.level {
            target
        } else {
            (self.level - FALL).max(target)
        };
        if self.level >= self.peak || self.peak_at.elapsed() > Duration::from_millis(1500) {
            self.peak = self.level;
            self.peak_at = Instant::now();
        }
    }
}

impl Default for MeterState {
    fn default() -> Self {
        Self {
            level: 0.0,
            peak: 0.0,
            peak_at: Instant::now(),
        }
    }
}

impl UiState {
    pub fn new(build: String, repo: String) -> Self {
        Self {
            build,
            repo,
            ..Self::default()
        }
    }

    fn say(&mut self, msg: impl Into<String>) {
        let msg = msg.into();
        log::info!("{msg}");
        self.message = Some((msg, Instant::now()));
    }
}

/// Draws the whole UI. Returns true if the project changed.
pub fn draw(ui: &mut Ui, st: &mut UiState, project: &mut Project, engine: &mut Engine) -> bool {
    let before = project.clone();

    let alert = st.alert_result.lock().unwrap().take();
    if let Some(msg) = alert {
        st.say(msg);
    }
    egui::Panel::top("header")
        .frame(
            egui::Frame::new()
                .fill(theme::BG)
                .stroke(Stroke::new(1.0, theme::BORDER))
                .inner_margin(egui::Margin::symmetric(14, 9)),
        )
        .show(ui, |ui| header(ui, st, project, engine));
    egui::Panel::bottom("status")
        .frame(
            egui::Frame::new()
                .fill(theme::BG)
                .inner_margin(egui::Margin::symmetric(12, 4)),
        )
        .show(ui, |ui| status_bar(ui, st, engine));
    egui::Panel::left("rail")
        .resizable(false)
        .exact_size(RAIL_W)
        .frame(
            egui::Frame::new()
                .fill(theme::RAIL)
                .inner_margin(egui::Margin::symmetric(6, 10)),
        )
        .show(ui, |ui| rail(ui, st));
    if !st.hide_chat {
        egui::Panel::right("chat")
            .resizable(true)
            .default_size(300.0)
            .min_size(200.0)
            .show(ui, |ui| chat_panel(ui, st, project));
    }
    if st.show_tests {
        egui::Panel::top("test-widgets")
            .frame(
                egui::Frame::new()
                    .fill(theme::PANEL)
                    .inner_margin(egui::Margin::symmetric(12, 6)),
            )
            .show(ui, |ui| test_widgets(ui, st, project));
    }
    egui::Panel::bottom("dock")
        .resizable(true)
        .default_size(300.0)
        .min_size(220.0)
        .max_size(520.0)
        .frame(egui::Frame::new().fill(theme::BG).inner_margin(8))
        .show(ui, |ui| {
            // Lay the three cards out in fixed rects that never feed back into
            // the panel's size (content that grew the panel made it creep up
            // every frame until it filled the window).
            let full = ui.available_rect_before_wrap();
            let gap = 8.0;
            let w = full.width() - 2.0 * gap;
            // Scenes and sources a little narrower than the mixer.
            let widths = [w * 0.31, w * 0.29, w * 0.40];
            let mut x = full.min.x;
            for (i, width) in widths.into_iter().enumerate() {
                let rect =
                    ERect::from_min_size(Pos2::new(x, full.min.y), Vec2::new(width, full.height()));
                x += width + gap;
                ui.painter()
                    .add(theme::card_shadow().as_shape(rect, CornerRadius::same(theme::RADIUS)));
                ui.painter().rect(
                    rect,
                    CornerRadius::same(theme::RADIUS),
                    theme::CARD,
                    Stroke::new(1.0, theme::BORDER),
                    StrokeKind::Inside,
                );
                let inner = rect.shrink(10.0);
                let mut child = ui.new_child(
                    egui::UiBuilder::new()
                        .id_salt(("dock-card", i))
                        .max_rect(inner)
                        .layout(egui::Layout::top_down(egui::Align::Min)),
                );
                child.set_clip_rect(inner.expand(2.0).intersect(ui.clip_rect()));
                match i {
                    0 => scenes(&mut child, st, project),
                    1 => sources(&mut child, st, project, engine),
                    _ => mixer(&mut child, st, project, engine),
                }
            }
            ui.allocate_rect(full, Sense::hover());
        });
    egui::CentralPanel::default_margins()
        .frame(
            egui::Frame::new()
                .fill(theme::BG)
                .inner_margin(egui::Margin {
                    left: 8,
                    right: 8,
                    top: 8,
                    bottom: 0,
                }),
        )
        .show(ui, |ui| {
            add_bar(ui, st, project);
            ui.add_space(4.0);
            preview(ui, st, project, engine);
        });

    if st.show_templates {
        templates_window(ui.ctx(), st, project);
    }
    if st.show_token {
        token_dialog(ui.ctx(), st, project);
    }
    if st.show_connect {
        connect_dialog(ui.ctx(), st, project, engine);
    }
    if let Some(dialog) = st.add_dialog {
        add_dialog(ui.ctx(), st, project, dialog);
    }
    if st.show_monitor {
        monitor_window(ui.ctx(), st, project, engine);
    }
    if st.show_settings {
        let mut open = true;
        egui::Window::new("Settings")
            .open(&mut open)
            .resizable(false)
            .show(ui.ctx(), |ui| settings(ui, st, project, engine.is_live()));
        st.show_settings = open;
    }
    *project != before
}

const RAIL_W: f32 = 74.0;

/// Section title: a short gold bar, then small semibold capitals.
fn heading(ui: &mut Ui, text: &str) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 7.0;
        let (bar, _) = ui.allocate_exact_size(Vec2::new(3.0, 12.0), Sense::hover());
        ui.painter()
            .rect_filled(bar, CornerRadius::same(2), theme::ACCENT);
        let title = egui::RichText::new(text.to_uppercase())
            .family(theme::semibold())
            .size(11.5)
            .extra_letter_spacing(1.3)
            .color(theme::TEXT.gamma_multiply(0.8));
        ui.add(egui::Label::new(title).selectable(false));
    });
    ui.add_space(4.0);
}

/// A button filled with a top-to-bottom gradient, painted by hand (egui
/// buttons are flat). Used for the one action that matters most: Go Live.
/// `sheen` sweeps a faint highlight across it every few seconds.
fn gradient_button(
    ui: &mut Ui,
    size: Vec2,
    text: &str,
    stops: &[Color32],
    text_color: Color32,
    sheen: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let hover =
        ui.ctx()
            .animate_bool_with_time(response.id.with("hover"), response.hovered(), 0.15);
    let p = ui.painter();
    let glow = stops[stops.len() / 2];
    // Soft glow behind it, stronger on hover.
    for i in 1..=5u8 {
        p.rect_filled(
            rect.expand(i as f32 * 1.8),
            CornerRadius::same(theme::RADIUS + i * 2),
            glow.gamma_multiply(0.035 + 0.03 * hover),
        );
    }
    let lift = |c: Color32| c.lerp_to_gamma(Color32::WHITE, 0.12 * hover);
    let mut mesh = egui::Mesh::default();
    let n = stops.len().max(2);
    for (i, c) in stops.iter().enumerate() {
        let y = rect.min.y + rect.height() * i as f32 / (n - 1) as f32;
        mesh.colored_vertex(Pos2::new(rect.min.x, y), lift(*c));
        mesh.colored_vertex(Pos2::new(rect.max.x, y), lift(*c));
    }
    for i in 0..(n as u32 - 1) {
        let k = i * 2;
        mesh.add_triangle(k, k + 1, k + 3);
        mesh.add_triangle(k, k + 3, k + 2);
    }
    p.add(egui::Shape::mesh(mesh));
    if sheen {
        // A slanted band of light crossing the button once every 4 s.
        let t = (ui.input(|i| i.time) % 4.0) as f32 / 1.1;
        if t < 1.0 {
            let x = rect.min.x - 40.0 + t * (rect.width() + 80.0);
            let band = vec![
                Pos2::new(x, rect.min.y),
                Pos2::new(x + 22.0, rect.min.y),
                Pos2::new(x + 6.0, rect.max.y),
                Pos2::new(x - 16.0, rect.max.y),
            ];
            p.with_clip_rect(rect).add(egui::Shape::convex_polygon(
                band,
                Color32::from_white_alpha(38),
                Stroke::NONE,
            ));
        }
        ui.ctx().request_repaint();
    }
    // Round the corners by masking them with the background colour.
    p.rect_stroke(
        rect.expand(1.5),
        CornerRadius::same(theme::RADIUS + 2),
        Stroke::new(3.0, theme::BG),
        StrokeKind::Inside,
    );
    // A 1 px highlight along the top edge, like a lit bevel.
    p.line_segment(
        [
            Pos2::new(rect.min.x + 8.0, rect.min.y + 1.0),
            Pos2::new(rect.max.x - 8.0, rect.min.y + 1.0),
        ],
        Stroke::new(1.0, Color32::from_white_alpha(70)),
    );
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        text,
        egui::FontId::new(15.0, theme::semibold()),
        text_color,
    );
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

/// Logo on the left, current scene in the middle, Go Live and REC on the right.
fn header(ui: &mut Ui, st: &mut UiState, project: &Project, engine: &mut Engine) {
    let logo = st
        .logo
        .get_or_insert_with(|| {
            let rgba = include_bytes!("../../../assets/icon-64.rgba");
            ui.ctx().load_texture(
                "logo",
                egui::ColorImage::from_rgba_unmultiplied([64, 64], rgba),
                egui::TextureOptions::LINEAR,
            )
        })
        .id();
    let full = ui.available_rect_before_wrap();
    ui.horizontal(|ui| {
        ui.set_min_height(38.0);
        ui.add(egui::Image::from_texture(egui::load::SizedTexture::new(
            logo,
            [30.0, 30.0],
        )));
        let name = egui::RichText::new("Chimcast")
            .size(20.0)
            .strong()
            .color(theme::TEXT);
        ui.add(egui::Label::new(name).selectable(false));
        theme::chip(ui, st.build.clone(), theme::WEAK, theme::CARD);

        // Current scene, centred in the header.
        let pill = format!("Scene  ·  {}", project.active().name);
        let galley =
            ui.painter()
                .layout_no_wrap(pill, egui::FontId::proportional(13.5), theme::TEXT);
        let pill_rect =
            ERect::from_center_size(full.center(), galley.size() + Vec2::new(28.0, 12.0));
        ui.painter()
            .rect_filled(pill_rect, CornerRadius::same(16), theme::RAISED);
        ui.painter().galley(
            pill_rect.center() - galley.size() / 2.0,
            galley,
            theme::TEXT,
        );

        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            go_live_button(ui, st, project, engine);
            ui.add_space(4.0);
            record_button(ui, st, project, engine);
            ui.add_space(4.0);
            if engine.stats().master.voice_active {
                theme::chip(ui, "ON MIC", theme::BG, theme::MINT)
                    .on_hover_text("Your voice chain hears you talking");
            }
        });
    });
}

fn go_live_button(ui: &mut Ui, st: &mut UiState, project: &Project, engine: &mut Engine) {
    let size = Vec2::new(150.0, 38.0);
    let pulse = {
        let t = ui.input(|i| i.time) as f32;
        0.55 + 0.45 * (t * std::f32::consts::TAU * 0.5).sin().abs()
    };
    match engine.streaming_status() {
        None if st.countdown.is_some() => {
            if gradient_button(
                ui,
                size,
                "Cancel",
                &[theme::HOVER, theme::RAISED],
                theme::TEXT,
                false,
            )
            .clicked()
            {
                st.countdown = None;
            }
        }
        None => {
            let r = gradient_button(
                ui,
                size,
                "GO LIVE",
                &[theme::GOLD_LIGHT, theme::ACCENT, theme::GOLD_DEEP],
                theme::ON_GOLD,
                true,
            );
            let r = match &st.stream_error {
                Some(e) => r.on_hover_text(format!("Last try failed: {e}")),
                None => r.on_hover_text("Start streaming after a 3 second countdown"),
            };
            if r.clicked() {
                if project.settings.stream.key.trim().is_empty() {
                    // No key yet: ask for one instead of failing quietly.
                    st.show_connect = true;
                } else {
                    st.stream_error = None;
                    st.countdown = Some(Instant::now());
                }
            }
        }
        Some(s) => {
            let (label, fill) = match &s.state {
                OutputState::Starting => ("Connecting...".to_string(), theme::RAISED),
                OutputState::Running => (
                    format!("END  {}", elapsed(st.streaming_started)),
                    theme::LIVE.gamma_multiply(pulse),
                ),
                OutputState::Failed(_) | OutputState::Stopped => {
                    ("Stream ended".to_string(), theme::RAISED)
                }
            };
            let mut r = gradient_button(
                ui,
                size,
                &label,
                &[fill.lerp_to_gamma(Color32::WHITE, 0.15), fill],
                Color32::WHITE,
                false,
            );
            r = match &s.state {
                OutputState::Failed(e) => r.on_hover_text(format!("{e}. Click to reset.")),
                OutputState::Running if s.dropped_packets > 0 => r.on_hover_text(format!(
                    "{} packets dropped (network too slow). Click to end the stream.",
                    s.dropped_packets
                )),
                _ => r.on_hover_text("Click to end the stream"),
            };
            if r.clicked() {
                engine.stop_streaming();
                st.streaming_started = None;
            }
        }
    }
}

fn record_button(ui: &mut Ui, st: &mut UiState, project: &Project, engine: &mut Engine) {
    let size = Vec2::new(0.0, 38.0);
    match engine.recording_status() {
        None => {
            let b = egui::Button::new(
                egui::RichText::new("●  REC")
                    .strong()
                    .size(14.0)
                    .color(Color32::from_rgb(0xF8, 0x71, 0x71)),
            )
            .fill(Color32::TRANSPARENT)
            .stroke(Stroke::new(1.5, theme::LIVE))
            .corner_radius(CornerRadius::same(theme::RADIUS))
            .min_size(Vec2::new(86.0, size.y));
            if ui
                .add(b)
                .on_hover_text("Start recording to a file")
                .clicked()
            {
                match engine.start_recording(project) {
                    Ok(path) => {
                        st.recording_started = Some(Instant::now());
                        st.say(format!("Recording to {}", path.display()));
                    }
                    Err(e) => st.say(format!("Can't record: {e}")),
                }
            }
        }
        Some((s, _)) => {
            let label = format!(
                "■  {}  ·  {} MB",
                elapsed(st.recording_started),
                s.bytes / (1024 * 1024)
            );
            let b = egui::Button::new(egui::RichText::new(label).strong().color(Color32::WHITE))
                .fill(theme::LIVE.gamma_multiply(0.6))
                .corner_radius(CornerRadius::same(theme::RADIUS))
                .min_size(Vec2::new(86.0, size.y));
            let mut r = ui.add(b);
            if let OutputState::Failed(e) = &s.state {
                r = r.on_hover_text(e.as_str());
            }
            if r.on_hover_text("Stop recording").clicked() {
                engine.stop_recording();
                st.recording_started = None;
                st.say("Recording saved");
            }
        }
    }
}

#[derive(Clone, Copy)]
enum RailIcon {
    Studio,
    Templates,
    Alerts,
    Chat,
    Settings,
}

/// Paints a small line icon in the Chimcast style.
fn paint_icon(p: &egui::Painter, c: Pos2, icon: RailIcon, color: Color32) {
    let s = Stroke::new(1.8, color);
    match icon {
        RailIcon::Studio => {
            p.rect_stroke(
                ERect::from_center_size(c, Vec2::new(20.0, 14.0)),
                CornerRadius::same(3),
                s,
                StrokeKind::Middle,
            );
            p.rect_filled(
                ERect::from_center_size(c + Vec2::new(4.0, 2.0), Vec2::new(7.0, 5.0)),
                CornerRadius::same(1),
                color,
            );
        }
        RailIcon::Templates => {
            // Four-point sparkle.
            let pts: Vec<Pos2> = (0..8)
                .map(|i| {
                    let a = i as f32 * std::f32::consts::FRAC_PI_4 - std::f32::consts::FRAC_PI_2;
                    let r = if i % 2 == 0 { 10.0 } else { 3.0 };
                    c + Vec2::angled(a) * r
                })
                .collect();
            p.add(egui::Shape::convex_polygon(pts, color, Stroke::NONE));
        }
        RailIcon::Alerts => {
            // Bell: dome, rim, clapper.
            let dome: Vec<Pos2> = (0..=12)
                .map(|i| {
                    let a = std::f32::consts::PI + i as f32 / 12.0 * std::f32::consts::PI;
                    c + Vec2::new(0.0, 1.0) + Vec2::new(a.cos() * 7.0, a.sin() * 8.0)
                })
                .collect();
            p.add(egui::Shape::line(dome, s));
            p.line_segment([c + Vec2::new(-7.0, 1.0), c + Vec2::new(-8.5, 6.0)], s);
            p.line_segment([c + Vec2::new(7.0, 1.0), c + Vec2::new(8.5, 6.0)], s);
            p.line_segment([c + Vec2::new(-9.5, 6.0), c + Vec2::new(9.5, 6.0)], s);
            p.circle_filled(c + Vec2::new(0.0, 9.0), 2.0, color);
        }
        RailIcon::Chat => {
            p.rect_stroke(
                ERect::from_center_size(c - Vec2::new(0.0, 2.0), Vec2::new(20.0, 13.0)),
                CornerRadius::same(4),
                s,
                StrokeKind::Middle,
            );
            p.add(egui::Shape::line(
                vec![
                    c + Vec2::new(-5.0, 4.5),
                    c + Vec2::new(-7.0, 9.0),
                    c + Vec2::new(0.0, 4.5),
                ],
                s,
            ));
        }
        RailIcon::Settings => {
            p.circle_stroke(c, 5.5, s);
            for i in 0..8 {
                let a = Vec2::angled(i as f32 * std::f32::consts::FRAC_PI_4);
                p.line_segment([c + a * 7.0, c + a * 10.0], Stroke::new(2.6, color));
            }
        }
    }
}

/// One button in the left rail: icon over a small label.
fn rail_button(ui: &mut Ui, icon: RailIcon, label: &str, on: bool, tip: &str) -> bool {
    let (rect, response) = ui.allocate_exact_size(Vec2::new(RAIL_W - 12.0, 54.0), Sense::click());
    let p = ui.painter();
    let hovered = response.hovered();
    if on || hovered {
        p.rect_filled(
            rect,
            CornerRadius::same(10),
            if on { theme::RAISED } else { theme::CARD },
        );
    }
    if on {
        p.rect_filled(
            ERect::from_min_size(
                rect.min + Vec2::new(0.0, 10.0),
                Vec2::new(3.0, rect.height() - 20.0),
            ),
            CornerRadius::same(2),
            theme::ACCENT,
        );
    }
    let color = if on || hovered {
        Color32::WHITE
    } else {
        theme::WEAK
    };
    paint_icon(p, rect.center() - Vec2::new(0.0, 8.0), icon, color);
    p.text(
        rect.center() + Vec2::new(0.0, 15.0),
        egui::Align2::CENTER_CENTER,
        label,
        egui::FontId::proportional(10.5),
        color,
    );
    response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text(tip)
        .clicked()
}

/// The left rail, like Streamlabs: the studio, templates, test alerts, chat, settings.
fn rail(ui: &mut Ui, st: &mut UiState) {
    ui.vertical_centered(|ui| {
        ui.spacing_mut().item_spacing.y = 4.0;
        rail_button(
            ui,
            RailIcon::Studio,
            "Studio",
            true,
            "Your scenes and sources",
        );
        if rail_button(
            ui,
            RailIcon::Templates,
            "Templates",
            st.show_templates,
            "Ready-made Starting Soon, BRB, Ending and Just Chatting scenes",
        ) {
            st.show_templates = !st.show_templates;
        }
        if rail_button(
            ui,
            RailIcon::Alerts,
            "Test alerts",
            st.show_tests,
            "Play test follows, subs, bits and more on your Streamlabs alerts",
        ) {
            st.show_tests = !st.show_tests;
        }
        if rail_button(
            ui,
            RailIcon::Chat,
            "Chat",
            !st.hide_chat,
            "Show or hide Twitch chat",
        ) {
            st.hide_chat = !st.hide_chat;
        }
        let left = ui.available_height() - 58.0;
        if left > 0.0 {
            ui.add_space(left);
        }
        if rail_button(
            ui,
            RailIcon::Settings,
            "Settings",
            st.show_settings,
            "Video, encoder, stream key and more",
        ) {
            st.show_settings = !st.show_settings;
        }
    });
}

/// One-click add buttons above the preview, and the Snap toggle.
fn add_bar(ui: &mut Ui, st: &mut UiState, project: &mut Project) {
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        ui.spacing_mut().button_padding = Vec2::new(11.0, 6.0);
        let label = egui::RichText::new("ADD")
            .size(11.0)
            .strong()
            .extra_letter_spacing(1.2)
            .color(theme::WEAK);
        ui.add(egui::Label::new(label).selectable(false));
        let cams = devices::webcams().unwrap_or_default();
        if cams.len() == 1 {
            if ui.button("Webcam").on_hover_text(&cams[0].name).clicked() {
                let c = &cams[0];
                add_source(
                    project,
                    st,
                    c.name.clone(),
                    VideoSourceKind::Webcam {
                        device_id: c.id.clone(),
                        focus: None,
                    },
                );
            }
        } else {
            ui.menu_button("Webcam", |ui| {
                if cams.is_empty() {
                    ui.label("No cameras found");
                }
                for c in &cams {
                    if ui.button(&c.name).clicked() {
                        add_source(
                            project,
                            st,
                            c.name.clone(),
                            VideoSourceKind::Webcam {
                                device_id: c.id.clone(),
                        focus: None,
                            },
                        );
                        ui.close();
                    }
                }
            });
        }
        ui.menu_button("Display", |ui| {
            for (i, m) in devices::monitors().iter().enumerate() {
                if ui.button(&m.name).clicked() {
                    add_source(
                        project,
                        st,
                        format!("Display {}", i + 1),
                        VideoSourceKind::Monitor { index: i as u32 },
                    );
                    ui.close();
                }
            }
        });
        ui.menu_button("Window", |ui| {
            egui::ScrollArea::vertical()
                .max_height(400.0)
                .show(ui, |ui| {
                    for w in devices::windows() {
                        let label = match &w.exe {
                            Some(exe) => format!("[{exe}] {}", w.title),
                            None => w.title.clone(),
                        };
                        if ui.button(label).clicked() {
                            let name = w.exe.clone().unwrap_or_else(|| w.title.clone());
                            add_source(
                                project,
                                st,
                                name,
                                VideoSourceKind::Window {
                                    title: w.title,
                                    exe: w.exe,
                                },
                            );
                            ui.close();
                        }
                    }
                });
        });
        if ui.button("Image").clicked() {
            st.add_dialog = Some(AddDialog::Image);
        }
        if ui.button("Browser").clicked() {
            st.add_dialog = Some(AddDialog::Browser);
        }
        if ui
            .button("Alert box")
            .on_hover_text("Your Streamlabs alerts for follows, subs and donations")
            .clicked()
        {
            st.add_dialog = Some(AddDialog::Widget(0));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let on = !st.no_snap;
            let text = if on { "Snap on" } else { "Snap off" };
            let b = egui::Button::new(egui::RichText::new(text).color(if on {
                theme::GOLD_LIGHT
            } else {
                theme::WEAK
            }))
            .fill(if on {
                theme::ACCENT.gamma_multiply(0.2)
            } else {
                theme::RAISED
            })
            .stroke(Stroke::new(1.0, if on { theme::ACCENT } else { theme::BORDER }));
            if ui
                .add(b)
                .on_hover_text("Sources snap to the canvas edges, its centre and each other while you drag. Hold Alt to skip it once.")
                .clicked()
            {
                st.no_snap = !st.no_snap;
            }
        });
    });
}

/// A colour per scene for cards without a picture, from its id.
fn scene_tint(id: Id) -> Color32 {
    const TINTS: [Color32; 5] = [
        Color32::from_rgb(0x2B, 0x33, 0x45),
        Color32::from_rgb(0x3A, 0x30, 0x24),
        Color32::from_rgb(0x24, 0x3A, 0x3A),
        Color32::from_rgb(0x3A, 0x2A, 0x34),
        Color32::from_rgb(0x2A, 0x36, 0x2C),
    ];
    TINTS[(id.0 % TINTS.len() as u64) as usize]
}

/// A small texture of an image file for scene cards, decoded once.
fn thumb(ctx: &egui::Context, st: &mut UiState, path: &std::path::Path) -> Option<egui::TextureId> {
    st.thumbs
        .entry(path.to_path_buf())
        .or_insert_with(|| {
            let (w, h, px) = chimcast_win::image::thumbnail(path, 320, 180).ok()?;
            Some(ctx.load_texture(
                format!("thumb:{}", path.display()),
                egui::ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &px),
                egui::TextureOptions::LINEAR,
            ))
        })
        .as_ref()
        .map(|t| t.id())
}

/// A scene card: picture (its bottom image, or a tint and its initial) and name.
fn scene_card(
    ui: &mut Ui,
    size: Vec2,
    name: &str,
    picture: Option<egui::TextureId>,
    tint: Color32,
    on: bool,
) -> egui::Response {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    let name_h = 22.0;
    let pic = ERect::from_min_max(rect.min, Pos2::new(rect.max.x, rect.max.y - name_h));
    p.rect_filled(rect, CornerRadius::same(7), theme::RAISED);
    match picture {
        Some(tex) => {
            p.image(
                tex,
                pic,
                ERect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
                Color32::WHITE,
            );
        }
        None => {
            let mut mesh = egui::Mesh::default();
            mesh.colored_vertex(pic.left_top(), tint);
            mesh.colored_vertex(pic.right_top(), tint.gamma_multiply(0.6));
            mesh.colored_vertex(pic.right_bottom(), theme::BG);
            mesh.colored_vertex(pic.left_bottom(), tint.gamma_multiply(0.6));
            mesh.add_triangle(0, 1, 2);
            mesh.add_triangle(0, 2, 3);
            p.add(egui::Shape::mesh(mesh));
            let initial: String = name.chars().next().unwrap_or('?').to_uppercase().collect();
            p.text(
                pic.center(),
                egui::Align2::CENTER_CENTER,
                initial,
                egui::FontId::proportional(pic.height() * 0.5),
                Color32::from_white_alpha(150),
            );
        }
    }
    p.text(
        Pos2::new(rect.min.x + 7.0, rect.max.y - name_h / 2.0),
        egui::Align2::LEFT_CENTER,
        name,
        egui::FontId::proportional(12.0),
        if on { Color32::WHITE } else { theme::TEXT },
    );
    let stroke = if on {
        Stroke::new(2.0, theme::ACCENT)
    } else if response.hovered() {
        Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.6))
    } else {
        Stroke::new(1.0, theme::BORDER)
    };
    p.rect_stroke(rect, CornerRadius::same(7), stroke, StrokeKind::Inside);
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

fn scenes(ui: &mut Ui, st: &mut UiState, project: &mut Project) {
    heading(ui, "Scenes");
    let cols = 3usize;
    let gap = 7.0;
    let w = (ui.available_width() - gap * (cols - 1) as f32) / cols as f32;
    let size = Vec2::new(w, w * 9.0 / 16.0 + 22.0);
    let active = project.active_scene;
    let mut clicked = None;
    let mut remove = None;
    let mut add = false;
    let ctx = ui.ctx().clone();
    egui::ScrollArea::vertical()
        .id_salt("scenes")
        .max_height(ui.available_height() - 30.0)
        .show(ui, |ui| {
            let cards: Vec<(Id, String, Option<std::path::PathBuf>)> = project
                .scenes
                .iter()
                .map(|s| {
                    let image = s.items.iter().find_map(|i| match &i.source {
                        VideoSourceKind::Image { path } if i.visible => Some(path.clone()),
                        _ => None,
                    });
                    (s.id, s.name.clone(), image)
                })
                .collect();
            let total = cards.len() + 1;
            for row in 0..total.div_ceil(cols) {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = gap;
                    for col in 0..cols {
                        let i = row * cols + col;
                        if i < cards.len() {
                            let (id, name, image) = &cards[i];
                            let picture = image.as_deref().and_then(|p| thumb(&ctx, st, p));
                            let r =
                                scene_card(ui, size, name, picture, scene_tint(*id), *id == active);
                            if r.clicked() {
                                clicked = Some(*id);
                            }
                            r.context_menu(|ui| {
                                if ui.button("Remove scene").clicked() {
                                    remove = Some(*id);
                                    ui.close();
                                }
                            });
                        } else if i == cards.len() {
                            let (rect, r) = ui.allocate_exact_size(size, Sense::click());
                            let p = ui.painter();
                            let stroke = if r.hovered() {
                                Stroke::new(1.0, theme::ACCENT)
                            } else {
                                Stroke::new(1.0, theme::BORDER)
                            };
                            p.rect_stroke(rect, CornerRadius::same(7), stroke, StrokeKind::Inside);
                            p.text(
                                rect.center() - Vec2::new(0.0, 8.0),
                                egui::Align2::CENTER_CENTER,
                                "+",
                                egui::FontId::proportional(24.0),
                                theme::WEAK,
                            );
                            p.text(
                                Pos2::new(rect.center().x, rect.max.y - 11.0),
                                egui::Align2::CENTER_CENTER,
                                "New scene",
                                egui::FontId::proportional(11.5),
                                theme::WEAK,
                            );
                            if r.on_hover_cursor(egui::CursorIcon::PointingHand).clicked() {
                                add = true;
                            }
                        }
                    }
                });
                ui.add_space(gap - ui.spacing().item_spacing.y);
            }
        });
    if let Some(id) = clicked {
        project.active_scene = id;
        st.selected = None;
    }
    if add {
        let n = project.scenes.len() + 1;
        project.active_scene = project.add_scene(&format!("Scene {n}"));
        st.selected = None;
    }
    if let Some(id) = remove {
        project.remove_scene(id);
        st.selected = None;
    }
    ui.horizontal(|ui| {
        ui.add(
            egui::TextEdit::singleline(&mut project.active_mut().name)
                .desired_width(ui.available_width() - 90.0),
        )
        .on_hover_text("Rename this scene");
        if ui
            .button("Templates")
            .on_hover_text("Starting Soon, Be Right Back, Ending and Just Chatting scenes")
            .clicked()
        {
            st.show_templates = true;
        }
    });
}

/// Ready-made scenes with Chimcast artwork: (scene name, file in assets/scenes).
const TEMPLATES: &[(&str, &str)] = &[
    ("Starting Soon", "starting-soon.jpg"),
    ("Be Right Back", "be-right-back.jpg"),
    ("Ending", "ending.jpg"),
    ("Just Chatting", "just-chatting.jpg"),
];

fn template_path(file: &str) -> std::path::PathBuf {
    crate::logger::data_dir().join("scenes").join(file)
}

/// Templates window: the artwork downloads once in the background (it isn't
/// built into the exe, so Chimcast stays small); click a picture to add it.
fn templates_window(ctx: &egui::Context, st: &mut UiState, project: &mut Project) {
    if !st.templates_fetching {
        st.templates_fetching = true;
        let repo = st.repo.clone();
        let error = st.template_error.clone();
        std::thread::spawn(move || {
            for &(_, file) in TEMPLATES {
                let url =
                    format!("https://raw.githubusercontent.com/{repo}/main/assets/scenes/{file}");
                if let Err(e) = fetch_template(&url, &template_path(file)) {
                    log::warn!("template {file}: {e}");
                    *error.lock().unwrap() = Some(e);
                }
            }
        });
    }
    let mut open = true;
    let mut chosen = None;
    egui::Window::new("Scene templates")
        .open(&mut open)
        .resizable(false)
        .collapsible(false)
        .show(ctx, |ui| {
            ui.label("Click one to add it as a new scene, then put your webcam and alerts on top.");
            ui.add_space(6.0);
            let size = Vec2::new(240.0, 240.0 * 9.0 / 16.0 + 22.0);
            for pair in TEMPLATES.chunks(2) {
                ui.horizontal(|ui| {
                    for &(name, file) in pair {
                        let path = template_path(file);
                        let picture = if path.exists() {
                            thumb(ctx, st, &path)
                        } else {
                            None
                        };
                        let r = scene_card(ui, size, name, picture, theme::RAISED, false);
                        if picture.is_none() {
                            ui.painter().text(
                                r.rect.center() - Vec2::new(0.0, 11.0),
                                egui::Align2::CENTER_CENTER,
                                "downloading...",
                                egui::FontId::proportional(12.0),
                                theme::WEAK,
                            );
                        } else if r.clicked() {
                            chosen = Some((name, path));
                        }
                    }
                });
            }
            if let Some(e) = st.template_error.lock().unwrap().clone() {
                ui.colored_label(Color32::LIGHT_RED, format!("Couldn't download: {e}"));
                if ui.button("Try again").clicked() {
                    *st.template_error.lock().unwrap() = None;
                    st.templates_fetching = false;
                }
            }
        });
    if !open {
        st.show_templates = false;
    }
    if let Some((name, path)) = chosen {
        let (cw, ch) = project.canvas_size();
        let scene = project.add_scene(name);
        project.active_scene = scene;
        if let Some(id) = project.add_item(scene, "Background", VideoSourceKind::Image { path }) {
            if let Some(item) = project.active_mut().item_mut(id) {
                item.rect = Rect::new(0.0, 0.0, cw, ch);
            }
        }
        st.selected = None;
        st.show_templates = false;
        st.say(format!(
            "Added the {name} scene. Add your webcam or alerts on top."
        ));
    }
}

/// Downloads a template image unless it's already on disk.
fn fetch_template(url: &str, path: &std::path::Path) -> Result<(), String> {
    if path.exists() {
        return Ok(());
    }
    let bytes = chimcast_win::http::get(url, "Chimcast", "image/*", 16 * 1024 * 1024)
        .map_err(|e| e.to_string())?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    // Write then rename, so a half-finished download is never used.
    let tmp = path.with_extension("part");
    std::fs::write(&tmp, bytes).map_err(|e| e.to_string())?;
    std::fs::rename(&tmp, path).map_err(|e| e.to_string())
}

fn status_bar(ui: &mut Ui, st: &mut UiState, engine: &Engine) {
    let s = engine.stats();
    let stat = |ui: &mut Ui, text: String| theme::chip(ui, text, theme::WEAK, theme::CARD);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 6.0;
        let fps_ok = s.encoder_dropped_frames + s.skipped_frames == 0;
        theme::dot_chip(
            ui,
            format!("{:.0} fps", s.fps),
            if fps_ok { theme::GOOD } else { theme::WARN },
        );
        stat(ui, format!("render {:.1} ms", s.render_ms));
        stat(ui, format!("RAM {} MB", s.private_bytes / (1024 * 1024)));
        if let Some(enc) = &s.video_encoder {
            stat(ui, enc.clone());
        }
        if s.encoder_dropped_frames + s.skipped_frames > 0 {
            theme::chip(
                ui,
                format!(
                    "dropped {} / skipped {}",
                    s.encoder_dropped_frames, s.skipped_frames
                ),
                theme::WARN,
                theme::CARD,
            );
        }
        if let Some(err) = &s.last_error {
            theme::chip(
                ui,
                err.clone(),
                Color32::WHITE,
                theme::LIVE.gamma_multiply(0.6),
            );
        }
        if let Some(note) = &st.update {
            theme::chip(ui, note.clone(), theme::MINT, theme::CARD);
        }
        if let Some((msg, at)) = &st.message {
            if at.elapsed() < Duration::from_secs(8) {
                ui.add(egui::Label::new(msg.as_str()).truncate());
            } else {
                st.message = None;
            }
        }
    });
}

fn add_source(project: &mut Project, st: &mut UiState, name: String, kind: VideoSourceKind) {
    let scene = project.active_scene;
    st.selected = project.add_item(scene, &name, kind);
}

fn sources(ui: &mut Ui, st: &mut UiState, project: &mut Project, engine: &Engine) {
    heading(ui, "Sources");
    let scene_id = project.active_scene;
    let count = project.active().items.len();
    if count == 0 {
        ui.weak("No sources yet. Use \"+ Add source\" below.");
    } else {
        ui.weak("Top layer first. Click the eye to show or hide.");
    }
    egui::ScrollArea::vertical()
        .id_salt("sources")
        .max_height((ui.available_height() * 0.45).max(60.0))
        .show(ui, |ui| {
            let scene = project.active_mut();
            // Top of the stack first, like OBS.
            for (layer, item) in scene.items.iter_mut().rev().enumerate() {
                let error = engine.source_error(item.id);
                source_row(ui, st, item, layer + 1, error.as_deref());
            }
        });
    ui.add_space(4.0);

    ui.horizontal(|ui| {
        ui.menu_button("+ Add source", |ui| {
            ui.menu_button("Display", |ui| {
                for (i, m) in devices::monitors().iter().enumerate() {
                    if ui.button(&m.name).clicked() {
                        add_source(
                            project,
                            st,
                            format!("Display {}", i + 1),
                            VideoSourceKind::Monitor { index: i as u32 },
                        );
                        ui.close();
                    }
                }
            });
            ui.menu_button("Window", |ui| {
                egui::ScrollArea::vertical()
                    .max_height(400.0)
                    .show(ui, |ui| {
                        for w in devices::windows() {
                            let label = match &w.exe {
                                Some(exe) => format!("[{exe}] {}", w.title),
                                None => w.title.clone(),
                            };
                            if ui.button(label).clicked() {
                                let name = w.exe.clone().unwrap_or_else(|| w.title.clone());
                                add_source(
                                    project,
                                    st,
                                    name,
                                    VideoSourceKind::Window {
                                        title: w.title,
                                        exe: w.exe,
                                    },
                                );
                                ui.close();
                            }
                        }
                    });
            });
            ui.menu_button("Webcam", |ui| match devices::webcams() {
                Ok(cams) if !cams.is_empty() => {
                    for c in cams {
                        if ui.button(&c.name).clicked() {
                            add_source(
                                project,
                                st,
                                c.name.clone(),
                                VideoSourceKind::Webcam {
                                    device_id: c.id,
                                    focus: None,
                                },
                            );
                            ui.close();
                        }
                    }
                }
                _ => {
                    ui.label("No cameras found");
                }
            });
            // Text fields live in their own window: a menu closes on the first click inside it.
            if ui.button("Image...").clicked() {
                st.add_dialog = Some(AddDialog::Image);
                ui.close();
            }
            if ui.button("Browser...").clicked() {
                st.add_dialog = Some(AddDialog::Browser);
                ui.close();
            }
            ui.menu_button("Streamlabs widget", |ui| {
                for (i, (name, ..)) in WIDGETS.iter().enumerate() {
                    if ui.button(format!("{name}...")).clicked() {
                        st.add_dialog = Some(AddDialog::Widget(i));
                        ui.close();
                    }
                }
            });
            if ui.button("Color").clicked() {
                add_source(
                    project,
                    st,
                    "Color".into(),
                    VideoSourceKind::Color {
                        rgba: [32, 32, 40, 255],
                    },
                );
                ui.close();
            }
        });
        let selected = st.selected;
        ui.add_enabled_ui(selected.is_some(), |ui| {
            let sel = selected.unwrap_or(Id(0));
            let items = &project.active().items;
            let pos = items.iter().position(|i| i.id == sel);
            let at_top = pos.is_none_or(|p| p + 1 == items.len());
            let at_bottom = pos.is_none_or(|p| p == 0);
            if ui.button("Remove").clicked() {
                project.remove_item(scene_id, sel);
                st.selected = None;
            }
            if ui
                .add_enabled(!at_top, egui::Button::new("Move up"))
                .on_hover_text("Bring forward one layer")
                .clicked()
            {
                project.active_mut().raise(sel);
            }
            if ui
                .add_enabled(!at_bottom, egui::Button::new("Move down"))
                .on_hover_text("Send back one layer")
                .clicked()
            {
                project.active_mut().lower(sel);
            }
            let (cw, ch) = project.canvas_size();
            if ui
                .button("Fit")
                .on_hover_text("Fit to canvas, keeping the source's aspect ratio")
                .clicked()
            {
                let aspect = engine
                    .source_size(sel)
                    .map(|(w, h)| w as f32 / h as f32)
                    .unwrap_or(cw / ch);
                if let Some(item) = project.active_mut().item_mut(sel) {
                    item.rect = Rect::new(0.0, 0.0, cw, ch).fit_aspect(aspect);
                }
            }
        });
    });
    let canvas = project.canvas_size();
    if let Some(item) = st.selected.and_then(|id| project.active_mut().item_mut(id)) {
        ui.add_space(4.0);
        egui::Frame::group(ui.style()).show(ui, |ui| {
            ui.set_width(ui.available_width());
            egui::ScrollArea::vertical()
                .id_salt("source-props")
                .show(ui, |ui| properties(ui, st, item, engine, canvas));
        });
    }
}

fn properties(
    ui: &mut Ui,
    st: &mut UiState,
    item: &mut chimcast_core::SceneItem,
    engine: &Engine,
    canvas: (f32, f32),
) {
    ui.label(egui::RichText::new(format!("{} properties", item.source.label())).strong());
    ui.horizontal(|ui| {
        ui.label("Name");
        ui.text_edit_singleline(&mut item.name);
    });
    ui.checkbox(&mut item.visible, "Visible");
    ui.horizontal_wrapped(|ui| {
        ui.label("Position");
        ui.add(
            egui::DragValue::new(&mut item.rect.x)
                .speed(1.0)
                .prefix("x "),
        );
        ui.add(
            egui::DragValue::new(&mut item.rect.y)
                .speed(1.0)
                .prefix("y "),
        );
        ui.label("Size");
        ui.add(
            egui::DragValue::new(&mut item.rect.w)
                .speed(1.0)
                .prefix("w "),
        );
        ui.add(
            egui::DragValue::new(&mut item.rect.h)
                .speed(1.0)
                .prefix("h "),
        );
    });
    if let VideoSourceKind::Color { rgba } = &mut item.source {
        ui.color_edit_button_srgba_unmultiplied(rgba);
    }
    if let VideoSourceKind::Webcam { focus, .. } = &mut item.source {
        webcam_properties(ui, item.id, focus, engine);
    }
    if let VideoSourceKind::Browser { url, width, height } = &mut item.source {
        // Edits go to a buffer: changing the source re-creates the page.
        if st
            .browser_edit
            .as_ref()
            .is_none_or(|(id, ..)| *id != item.id)
        {
            st.browser_edit = Some((item.id, url.clone(), [*width, *height]));
        }
        let (_, edit_url, edit_size) = st.browser_edit.as_mut().unwrap();
        ui.horizontal(|ui| {
            ui.label("URL");
            ui.add(egui::TextEdit::singleline(edit_url).desired_width(f32::INFINITY));
        });
        ui.horizontal_wrapped(|ui| page_size(ui, edit_size));
        ui.horizontal(|ui| {
            let changed = *edit_url.trim() != *url || *edit_size != [*width, *height];
            if ui
                .add_enabled(changed, egui::Button::new("Apply"))
                .clicked()
            {
                *url = edit_url.trim().to_string();
                [*width, *height] = *edit_size;
                item.rect = page_rect(*width, *height, canvas);
            }
            if let Some(page) = widget_page(url) {
                if ui
                    .button("Edit on Streamlabs")
                    .on_hover_text("Change images, sounds and text for each event")
                    .clicked()
                {
                    crate::dialog::open_url(page);
                }
            }
            if ui
                .button("Refresh")
                .on_hover_text("Reload the page, e.g. after changing the widget in Streamlabs")
                .clicked()
            {
                engine.reload_source(item.id);
            }
        });
        if let Some(err) = engine.source_error(item.id) {
            ui.colored_label(Color32::LIGHT_RED, err);
        }
    }
}

/// Camera info, focus lock and restart for a webcam source.
fn webcam_properties(ui: &mut Ui, id: Id, focus: &mut Option<i32>, engine: &Engine) {
    // Info first: a "focus now" that finishes in between is still picked up.
    let info = engine.webcam_info(id);
    if let Some(v) = engine.take_webcam_locked_focus(id) {
        *focus = Some(v);
    }
    let Some(info) = info else {
        if let Some(err) = engine.source_error(id) {
            ui.colored_label(Color32::LIGHT_RED, err);
        } else {
            ui.weak("Starting camera...");
        }
        return;
    };
    let camera = format!(
        "Camera: {}x{} at {:.0} fps",
        info.width, info.height, info.fps
    );
    if info.height < 720 {
        ui.colored_label(Color32::from_rgb(0xF5, 0xB7, 0x3B), camera)
            .on_hover_text(
                "Low resolution. Another app (Discord, Zoom, a browser) may be using the \
                 camera: close its video and click Restart camera.",
            );
    } else {
        ui.weak(camera);
    }
    match info.focus_range {
        None => {
            ui.weak("This camera has no adjustable focus.");
        }
        Some(range) => {
            ui.horizontal(|ui| {
                let mut locked = focus.is_some();
                if ui
                    .checkbox(&mut locked, "Lock focus")
                    .on_hover_text(
                        "Stops autofocus from drifting and going blurry. \
                         Drag the slider until your face is sharp.",
                    )
                    .changed()
                {
                    if locked {
                        // Lock wherever autofocus lands on the user.
                        engine.webcam_focus_now(id);
                    } else {
                        *focus = None;
                    }
                }
                if info.focusing {
                    ui.ctx().request_repaint_after(Duration::from_millis(100));
                    ui.add(egui::Spinner::new());
                    ui.weak("Focusing...");
                } else if ui
                    .button("Focus now")
                    .on_hover_text(
                        "Sit where you'll be, then click: the camera focuses on you \
                         and locks there.",
                    )
                    .clicked()
                {
                    engine.webcam_focus_now(id);
                }
            });
            if let Some(v) = focus {
                ui.add(
                    egui::Slider::new(v, range.min..=range.max)
                        .step_by(range.step as f64)
                        .text("Focus"),
                );
            }
        }
    }
    if ui
        .button("Restart camera")
        .on_hover_text("Same as turning the camera off and on again")
        .clicked()
    {
        engine.reload_source(id);
    }
}

/// One line in the source list: eye toggle, layer number, name, type.
fn source_row(
    ui: &mut Ui,
    st: &mut UiState,
    item: &mut chimcast_core::SceneItem,
    layer: usize,
    error: Option<&str>,
) {
    let selected = st.selected == Some(item.id);
    let visuals = ui.visuals().clone();
    let fill = if selected {
        visuals.selection.bg_fill
    } else {
        Color32::TRANSPARENT
    };
    let row = egui::Frame::NONE
        .fill(fill)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(egui::Margin::symmetric(4, 2))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                let eye = eye_icon(ui, item.visible);
                ui.weak(format!("{layer}."));
                let mut name = egui::RichText::new(&item.name);
                if !item.visible {
                    name = name.weak().italics();
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    theme::chip(ui, item.source.label(), theme::WEAK, theme::RAISED);
                    if !item.visible {
                        let hidden = egui::RichText::new("hidden").small().weak();
                        ui.add(egui::Label::new(hidden).selectable(false));
                    }
                    if let Some(err) = error {
                        ui.colored_label(Color32::LIGHT_RED, "error")
                            .on_hover_text(err);
                    }
                    // The name takes whatever width is left, cut short with "...".
                    ui.with_layout(egui::Layout::left_to_right(egui::Align::Center), |ui| {
                        ui.add(egui::Label::new(name).truncate().selectable(false));
                    });
                });
                eye
            })
            .inner
        });
    // One click target for the whole row (drawn on top of its contents): the eye
    // toggles visibility, anywhere else selects.
    let eye = row.inner;
    let response = ui.interact(
        row.response.rect,
        ui.make_persistent_id(("source-row", item.id.0)),
        Sense::click(),
    );
    if response.clicked() {
        let on_eye = response
            .interact_pointer_pos()
            .is_some_and(|p| eye.expand(3.0).contains(p));
        if on_eye {
            item.visible = !item.visible;
        } else {
            st.selected = Some(item.id);
        }
    }
    if response.hovered() {
        let on_eye = response
            .hover_pos()
            .is_some_and(|p| eye.expand(3.0).contains(p));
        if on_eye {
            response
                .clone()
                .on_hover_text(if item.visible { "Hide" } else { "Show" });
        }
    }
    if response.hovered() && !selected {
        ui.painter().rect_stroke(
            row.response.rect,
            CornerRadius::same(4),
            Stroke::new(1.0, visuals.widgets.hovered.bg_stroke.color),
            StrokeKind::Inside,
        );
    }
}

/// Paints an eye: open when visible, crossed out when hidden. Returns its rect.
fn eye_icon(ui: &mut Ui, visible: bool) -> ERect {
    let (rect, _) = ui.allocate_exact_size(Vec2::new(20.0, 16.0), Sense::hover());
    let color = if visible {
        ui.visuals().strong_text_color()
    } else {
        ui.visuals().weak_text_color()
    };
    let p = ui.painter();
    let c = rect.center();
    let stroke = Stroke::new(1.5, color);
    // Almond outline from two arcs, approximated with line segments.
    let (hw, hh) = (8.0, 5.0);
    let arc = |sign: f32| -> Vec<Pos2> {
        (0..=12)
            .map(|i| {
                let t = i as f32 / 12.0 * std::f32::consts::PI;
                Pos2::new(c.x - hw * t.cos(), c.y + sign * hh * t.sin())
            })
            .collect()
    };
    p.add(egui::Shape::line(arc(-1.0), stroke));
    p.add(egui::Shape::line(arc(1.0), stroke));
    if visible {
        p.circle_filled(c, 2.5, color);
    } else {
        p.line_segment([c + Vec2::new(-7.0, 6.0), c + Vec2::new(7.0, -6.0)], stroke);
    }
    rect
}

/// The "Test Widgets" strip above the preview, like Streamlabs Desktop.
fn test_widgets(ui: &mut Ui, st: &mut UiState, project: &Project) {
    use chimcast_win::streamlabs::{send_test_alert, TEST_ALERTS};
    ui.horizontal(|ui| {
        heading(ui, "Test alerts");
        ui.add_space(4.0);
        for (label, kind) in TEST_ALERTS {
            let pill = egui::Button::new(*label)
                .corner_radius(CornerRadius::same(12))
                .stroke(Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.6)));
            if !ui.add(pill).clicked() {
                continue;
            }
            let token = project.settings.stream.streamlabs_token.trim().to_string();
            if token.is_empty() {
                st.show_token = true;
                continue;
            }
            st.say(format!("Sending a test {label} alert..."));
            let result = st.alert_result.clone();
            let (label, kind) = (*label, *kind);
            std::thread::spawn(move || {
                let msg = match send_test_alert(&token, kind) {
                    Ok(()) => format!("Test {label} sent"),
                    Err(e) => {
                        log::warn!("test {kind} alert: {e}");
                        format!("Test {label} failed: {e}")
                    }
                };
                *result.lock().unwrap() = Some(msg);
            });
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Streamlabs token...").clicked() {
                st.show_token = true;
            }
        });
    });
}

/// Asks for the Streamlabs API access token the test buttons need.
fn token_dialog(ctx: &egui::Context, st: &mut UiState, project: &mut Project) {
    let mut open = true;
    let mut done = false;
    egui::Window::new("Connect Streamlabs")
        .open(&mut open)
        .resizable(false)
        .collapsible(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            ui.label("Test Widgets plays test alerts on your Streamlabs widgets.");
            ui.label("1. Open Streamlabs API Settings, then the \"API Tokens\" tab:");
            if ui.button("Open Streamlabs API Settings").clicked() {
                crate::dialog::open_url(chimcast_win::streamlabs::TOKEN_PAGE);
            }
            ui.label("2. Copy \"Your API Access Token\" and paste it here:");
            let token = &mut project.settings.stream.streamlabs_token;
            ui.add(
                egui::TextEdit::singleline(token)
                    .password(true)
                    .desired_width(360.0),
            );
            ui.weak("Keep it private: it gives access to your Streamlabs account.");
            if ui
                .add_enabled(!token.trim().is_empty(), egui::Button::new("Save"))
                .clicked()
            {
                done = true;
            }
        });
    if done || !open {
        st.show_token = false;
    }
}

/// A Twitch login from whatever was typed: "Chimbita Music", "@x",
/// "https://www.twitch.tv/x" all work. Logins are lowercase letters, digits, _.
fn channel_name(input: &str) -> String {
    let s = input.trim();
    let s = s.rsplit_once("twitch.tv/").map_or(s, |(_, rest)| rest);
    let s = s.split(['/', '?']).next().unwrap_or_default();
    s.chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_')
        .collect::<String>()
        .to_ascii_lowercase()
}

/// Live Twitch chat next to the preview, like Streamlabs Desktop.
fn chat_panel(ui: &mut Ui, st: &mut UiState, project: &mut Project) {
    use chimcast_media::chat::{ChatAuth, ChatState, TwitchChat};
    poll_login(st, project);
    let channel = channel_name(&project.settings.stream.twitch_channel);
    let s = &project.settings.stream;
    let auth = (!s.twitch_token.is_empty() && !s.twitch_login.is_empty()).then(|| ChatAuth {
        login: s.twitch_login.clone(),
        token: s.twitch_token.clone(),
    });
    // (Re)connect when the channel or the login changes; disconnect when cleared.
    let current = st.chat.as_ref().map(|c| (c.channel(), c.auth()));
    if current != Some((channel.as_str(), auth.as_ref())) {
        st.chat = (!channel.is_empty()).then(|| TwitchChat::connect(&channel, auth.clone()));
        st.chat_seen = 0;
    }
    // The token expired (they last a few hours): renew it in the background.
    if st
        .chat
        .as_ref()
        .is_some_and(|c| c.state() == ChatState::AuthFailed)
        && matches!(*st.login.lock().unwrap(), Login::Idle)
    {
        let id = chimcast_win::twitch_auth::client_id(&s.twitch_client_id).to_string();
        let refresh = s.twitch_refresh.clone();
        let login = st.login.clone();
        *login.lock().unwrap() = Login::Starting;
        std::thread::spawn(move || {
            let next = match chimcast_win::twitch_auth::refresh(&id, &refresh) {
                Ok(t) => Login::Done(t),
                Err(e) => Login::Failed(e),
            };
            *login.lock().unwrap() = next;
        });
    }

    ui.horizontal(|ui| {
        ui.label(egui::RichText::new("Chat").strong());
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.small_button("Hide").clicked() {
                st.hide_chat = true;
            }
            if !channel.is_empty() {
                if ui
                    .small_button("Pop out")
                    .on_hover_text("Open Twitch chat in your browser to type")
                    .clicked()
                {
                    crate::dialog::open_url(&format!(
                        "https://www.twitch.tv/popout/{channel}/chat"
                    ));
                }
                if ui.small_button("Change").clicked() {
                    st.chat_channel = channel.clone();
                    project.settings.stream.twitch_channel.clear();
                }
            }
        });
    });
    if !channel.is_empty() {
        ui.weak(format!("twitch.tv/{channel}"));
    }
    ui.separator();

    let Some(chat) = &st.chat else {
        ui.label("Your Twitch channel name:");
        let field = ui.add(
            egui::TextEdit::singleline(&mut st.chat_channel)
                .hint_text("chimbita813")
                .desired_width(f32::INFINITY),
        );
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let name = channel_name(&st.chat_channel);
        if (ui.button("Show chat").clicked() || enter) && !name.is_empty() {
            project.settings.stream.twitch_channel = name;
        }
        let preview = channel_name(&st.chat_channel);
        if !preview.is_empty() {
            ui.weak(format!("Will show chat from twitch.tv/{preview}"));
        }
        return;
    };

    let state = chat.state();
    let joined = state == ChatState::Joined;
    match state {
        ChatState::Connecting => {
            ui.weak("Connecting to chat...");
        }
        ChatState::Disconnected(e) => {
            ui.colored_label(
                Color32::LIGHT_RED,
                format!("Chat disconnected ({e}), retrying..."),
            );
        }
        ChatState::Joined => {}
        ChatState::AuthFailed => {
            ui.weak("Renewing your Twitch login...");
        }
    }
    let count = chat.count();
    let new = count != st.chat_seen;
    st.chat_seen = count;
    // Message box at the bottom, messages fill the rest.
    let logged_in = chat.auth().is_some();
    let mut send = None;
    egui::Panel::bottom("chat-input")
        .show_separator_line(false)
        .show(ui, |ui| {
            ui.add_space(4.0);
            if logged_in {
                let field = ui.add(
                    egui::TextEdit::singleline(&mut st.chat_input)
                        .hint_text(format!(
                            "Send a message as {}",
                            project.settings.stream.twitch_login
                        ))
                        .desired_width(f32::INFINITY),
                );
                if field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter)) {
                    send = Some(std::mem::take(&mut st.chat_input));
                    field.request_focus();
                }
                ui.horizontal(|ui| {
                    if let Some(e) = &st.chat_error {
                        ui.colored_label(Color32::LIGHT_RED, e);
                    }
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        if ui.small_button("Log out").clicked() {
                            let s = &mut project.settings.stream;
                            s.twitch_login.clear();
                            s.twitch_token.clear();
                            s.twitch_refresh.clear();
                        }
                    });
                });
            } else {
                login_ui(ui, st, project);
            }
        });
    if let (Some(text), Some(chat)) = (send, &st.chat) {
        st.chat_error = chat.send(&text).err();
    }
    let Some(chat) = &st.chat else {
        return;
    };
    let messages = chat.messages();
    egui::ScrollArea::vertical()
        .id_salt("chat-messages")
        .stick_to_bottom(true)
        .auto_shrink([false, false])
        .show(ui, |ui| {
            if messages.is_empty() && joined {
                ui.weak("Connected. New messages appear here as people type.");
            }
            for m in &messages {
                let name_color = m
                    .color
                    .map(|[r, g, b]| Color32::from_rgb(r, g, b))
                    .unwrap_or(Color32::from_rgb(180, 140, 255));
                let mut job = egui::text::LayoutJob::default();
                let font = egui::TextStyle::Body.resolve(ui.style());
                let text_color = if m.action {
                    name_color
                } else {
                    ui.visuals().text_color()
                };
                job.append(
                    &m.name,
                    0.0,
                    egui::TextFormat::simple(font.clone(), name_color),
                );
                job.append(
                    if m.action { " " } else { ": " },
                    0.0,
                    egui::TextFormat::simple(font.clone(), text_color),
                );
                job.append(&m.text, 0.0, egui::TextFormat::simple(font, text_color));
                job.wrap.max_width = ui.available_width();
                ui.label(job);
            }
            if new {
                ui.ctx().request_repaint();
            }
        });
}

/// Picks up the result of a login or token refresh.
fn poll_login(st: &mut UiState, project: &mut Project) {
    let mut login = st.login.lock().unwrap();
    match std::mem::take(&mut *login) {
        Login::Done(t) => {
            let s = &mut project.settings.stream;
            s.twitch_login = t.login;
            s.twitch_token = t.access;
            s.twitch_refresh = t.refresh;
        }
        Login::Failed(e) => {
            // A refresh that failed means logging in again.
            let s = &mut project.settings.stream;
            s.twitch_token.clear();
            s.twitch_refresh.clear();
            st.chat_error = Some(e);
        }
        other => *login = other,
    }
}

/// "Log in to type": device code login, plus the one-time app setup.
fn login_ui(ui: &mut Ui, st: &mut UiState, project: &mut Project) {
    use chimcast_win::twitch_auth;
    let waiting = match &*st.login.lock().unwrap() {
        Login::Waiting { code, url } => Some((code.clone(), url.clone())),
        Login::Starting => Some((String::new(), String::new())),
        _ => None,
    };
    if let Some((code, url)) = waiting {
        if code.is_empty() {
            ui.weak("Contacting Twitch...");
        } else {
            ui.label("Approve Chimcast on twitch.tv with this code:");
            ui.label(egui::RichText::new(&code).heading().strong());
            if ui.small_button("Open the Twitch page again").clicked() {
                crate::dialog::open_url(&url);
            }
        }
        return;
    }
    if let Some(e) = &st.chat_error {
        ui.colored_label(Color32::LIGHT_RED, e);
    }
    let client_id = twitch_auth::client_id(&project.settings.stream.twitch_client_id).to_string();
    if client_id.is_empty() {
        ui.weak("To type here, register Chimcast with Twitch once:");
        if ui
            .small_button("Open the Twitch developer console")
            .clicked()
        {
            crate::dialog::open_url(twitch_auth::CONSOLE_PAGE);
        }
        ui.weak("Register Your Application > Client Type: Public, then paste its Client ID:");
        ui.add(
            egui::TextEdit::singleline(&mut project.settings.stream.twitch_client_id)
                .hint_text("Client ID")
                .desired_width(f32::INFINITY),
        );
        return;
    }
    ui.horizontal(|ui| {
        if ui.button("Log in to type").clicked() {
            st.chat_error = None;
            let login = st.login.clone();
            *login.lock().unwrap() = Login::Starting;
            std::thread::spawn(move || {
                let code = match twitch_auth::start(&client_id) {
                    Ok(c) => c,
                    Err(e) => {
                        *login.lock().unwrap() = Login::Failed(e);
                        return;
                    }
                };
                crate::dialog::open_url(&code.verification_uri);
                *login.lock().unwrap() = Login::Waiting {
                    code: code.user_code.clone(),
                    url: code.verification_uri.clone(),
                };
                let next = match twitch_auth::wait(&client_id, &code) {
                    Ok(t) => Login::Done(t),
                    Err(e) => Login::Failed(e),
                };
                *login.lock().unwrap() = next;
            });
        }
        if ui.small_button("Pop out").clicked() {
            let channel = channel_name(&project.settings.stream.twitch_channel);
            crate::dialog::open_url(&format!("https://www.twitch.tv/popout/{channel}/chat"));
        }
    });
}

fn go_live(st: &mut UiState, project: &Project, engine: &mut Engine) {
    match engine.start_streaming(project) {
        Ok(()) => {
            st.stream_error = None;
            st.streaming_started = Some(Instant::now());
            st.say("Connecting to the stream server...");
        }
        Err(e) => {
            log::warn!("can't stream: {e}");
            st.stream_error = Some(e);
        }
    }
}

/// Where each service shows the stream key.
fn key_page(service: &str) -> Option<&'static str> {
    match service {
        "Twitch" => Some("https://dashboard.twitch.tv/settings/stream"),
        "YouTube" => Some("https://studio.youtube.com/channel/UC/livestreaming"),
        "Kick" => Some("https://kick.com/dashboard/settings/stream"),
        _ => None,
    }
}

/// "Connect to Twitch": pick the service, paste the stream key, go live.
fn connect_dialog(
    ctx: &egui::Context,
    st: &mut UiState,
    project: &mut Project,
    engine: &mut Engine,
) {
    let mut open = true;
    let mut go = false;
    egui::Window::new("Connect your stream")
        .open(&mut open)
        .resizable(false)
        .collapsible(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| {
            let s = &mut project.settings.stream;
            let service = STREAM_PRESETS
                .iter()
                .find(|(_, url)| *url == s.server)
                .map(|(name, _)| *name)
                .unwrap_or("Custom");
            ui.horizontal(|ui| {
                ui.label("Service");
                for (name, url) in STREAM_PRESETS {
                    if ui.selectable_label(s.server == *url, *name).clicked() {
                        s.server = url.to_string();
                    }
                }
            });
            ui.add_space(6.0);
            if let Some(page) = key_page(service) {
                ui.label(format!(
                    "1. Copy your stream key from the {service} dashboard:"
                ));
                if ui
                    .button(format!("Open {service} stream key page"))
                    .clicked()
                {
                    crate::dialog::open_url(page);
                }
                ui.add_space(4.0);
                ui.label("2. Paste it here (Ctrl+V):");
            } else {
                ui.label(format!("Server: {}", s.server));
                ui.label("Stream key:");
            }
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut s.key)
                        .password(!st.show_key)
                        .hint_text("live_...")
                        .desired_width(320.0),
                );
                ui.checkbox(&mut st.show_key, "show");
            });
            ui.weak("Keep this key private: anyone with it can stream to your channel.");
            ui.add_space(6.0);
            let ready = !s.key.trim().is_empty();
            if ui
                .add_enabled(
                    ready,
                    egui::Button::new(format!("Save and go live on {service}")),
                )
                .clicked()
            {
                go = true;
            }
        });
    if go {
        st.show_connect = false;
        go_live(st, project, engine);
    } else if !open {
        st.show_connect = false;
    }
}

fn add_dialog(ctx: &egui::Context, st: &mut UiState, project: &mut Project, dialog: AddDialog) {
    let title = match dialog {
        AddDialog::Image => "Add image",
        AddDialog::Browser => "Add browser source",
        AddDialog::Widget(_) => "Add Streamlabs widget",
    };
    let mut open = true;
    let mut done = false;
    egui::Window::new(title)
        .open(&mut open)
        .resizable(false)
        .collapsible(false)
        .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
        .show(ctx, |ui| match dialog {
            AddDialog::Image => {
                ui.label("Path to a PNG/JPEG/BMP file:");
                let field = ui
                    .horizontal(|ui| {
                        let field = ui.add(
                            egui::TextEdit::singleline(&mut st.image_path)
                                .hint_text("C:\\Users\\you\\Pictures\\logo.png")
                                .desired_width(340.0),
                        );
                        if ui.button("Browse...").clicked() {
                            if let Some(p) = crate::dialog::pick_file(
                                "Choose an image",
                                &[
                                    ("Images", "*.png;*.jpg;*.jpeg;*.bmp;*.gif"),
                                    ("All files", "*.*"),
                                ],
                            ) {
                                st.image_path = p.display().to_string();
                            }
                        }
                        field
                    })
                    .inner;
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                if (ui.button("Add").clicked() || enter) && !st.image_path.trim().is_empty() {
                    let path = std::path::PathBuf::from(st.image_path.trim().trim_matches('"'));
                    let name = path
                        .file_name()
                        .map(|n| n.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Image".into());
                    add_source(project, st, name, VideoSourceKind::Image { path });
                    st.image_path.clear();
                    done = true;
                }
            }
            AddDialog::Widget(i) => {
                let (name, page, _) = WIDGETS[i];
                ui.label(egui::RichText::new(name).strong());
                ui.label(format!(
                    "1. Set up the {name} on Streamlabs: what each event (follow, sub, bits...) shows and plays."
                ));
                if ui.button(format!("Open {name} settings on Streamlabs")).clicked() {
                    crate::dialog::open_url(page);
                }
                ui.label("2. Copy the Widget URL at the top of that page and paste it here:");
                let field = ui.add(
                    egui::TextEdit::singleline(&mut st.browser_url)
                        .hint_text("https://streamlabs.com/...")
                        .desired_width(420.0),
                );
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                let url = st.browser_url.trim().to_string();
                if (ui.button("Add").clicked() || enter) && !url.is_empty() {
                    // Widgets are laid out for the whole canvas.
                    let v = &project.settings.video;
                    let (width, height) = (v.width, v.height);
                    add_source(
                        project,
                        st,
                        name.to_string(),
                        VideoSourceKind::Browser { url, width, height },
                    );
                    st.browser_url.clear();
                    done = true;
                }
            }
            AddDialog::Browser => {
                if st.browser_size == [0, 0] {
                    // Overlays are usually designed for the full canvas.
                    let s = &project.settings.video;
                    st.browser_size = [s.width, s.height];
                }
                ui.label("Widget URL (from the Streamlabs dashboard) or path to an HTML file:");
                let field = ui
                    .horizontal(|ui| {
                        let field = ui.add(
                            egui::TextEdit::singleline(&mut st.browser_url)
                                .hint_text("https://streamlabs.com/alert-box/v3/...")
                                .desired_width(340.0),
                        );
                        if ui.button("Browse...").clicked() {
                            if let Some(p) = crate::dialog::pick_file(
                                "Choose a web page",
                                &[("Web pages", "*.html;*.htm"), ("All files", "*.*")],
                            ) {
                                st.browser_url = p.display().to_string();
                            }
                        }
                        field
                    })
                    .inner;
                let enter = field.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
                ui.horizontal_wrapped(|ui| page_size(ui, &mut st.browser_size));
                if (ui.button("Add").clicked() || enter) && !st.browser_url.trim().is_empty() {
                    let url = st.browser_url.trim().to_string();
                    let [width, height] = st.browser_size;
                    add_source(
                        project,
                        st,
                        browser_name(&url),
                        VideoSourceKind::Browser { url, width, height },
                    );
                    st.browser_url.clear();
                    done = true;
                }
            }
        });
    if !open || done {
        st.add_dialog = None;
    }
}

/// Where a page of this size goes: covering the canvas if it matches it,
/// otherwise centered at 1:1.
fn page_rect(width: u32, height: u32, (cw, ch): (f32, f32)) -> Rect {
    let (w, h) = (width as f32, height as f32);
    Rect::new((cw - w) / 2.0, (ch - h) / 2.0, w, h)
}

fn page_size(ui: &mut Ui, size: &mut [u32; 2]) {
    ui.label("Page size");
    for preset in [[800, 600], [1280, 720], [1920, 1080]] {
        let label = format!("{}x{}", preset[0], preset[1]);
        if ui.selectable_label(*size == preset, label).clicked() {
            *size = preset;
        }
    }
    ui.add(
        egui::DragValue::new(&mut size[0])
            .range(16..=7680)
            .prefix("w "),
    );
    ui.add(
        egui::DragValue::new(&mut size[1])
            .range(16..=4320)
            .prefix("h "),
    );
}

/// "streamlabs.com/alert-box/..." -> "Alert Box"-ish short names for the list.
fn browser_name(url: &str) -> String {
    let path = url.split(['?', '#']).next().unwrap_or(url);
    let mut parts = path.trim_end_matches('/').rsplit(['/', '\\']);
    let last = parts.next().unwrap_or_default();
    let name = if url.contains("streamlabs.com") {
        path.split('/').find(|p| p.contains('-')).unwrap_or(last)
    } else {
        last
    };
    if name.is_empty() || name.contains(':') {
        "Browser".into()
    } else {
        name.to_string()
    }
}

fn db_to_meter(db: f32) -> f32 {
    ((db + 60.0) / 60.0).clamp(0.0, 1.0)
}

/// Stream loudness against what sounds right on Twitch and YouTube.
fn loudness_verdict(lufs: f32) -> (String, Color32, &'static str) {
    if !lufs.is_finite() || lufs < -50.0 {
        return (
            "silent".into(),
            theme::WEAK,
            "Nothing is reaching the stream yet.",
        );
    }
    let text = format!("{lufs:.0} LUFS");
    if lufs > -9.0 {
        (
            text,
            theme::LIVE,
            "Too loud: viewers will turn you down. Lower music or desktop audio.",
        )
    } else if lufs > -12.0 {
        (
            text,
            theme::WARN,
            "A bit hot. Fine for music, loud for talking.",
        )
    } else if lufs >= -18.0 {
        (
            text,
            theme::GOOD,
            "Sweet spot. Streaming sites play around -14 to -16 LUFS.",
        )
    } else if lufs >= -24.0 {
        (text, theme::WARN, "A bit quiet. Raise your mic or music.")
    } else {
        (
            text,
            theme::WARN,
            "Very quiet. Viewers will have to turn you up.",
        )
    }
}

/// A vertical meter with a peak-hold tick.
fn vmeter(p: &egui::Painter, rect: ERect, m: &MeterState) {
    const SEGMENTS: usize = 36;
    let gap = 1.5;
    let h = (rect.height() - gap * (SEGMENTS - 1) as f32) / SEGMENTS as f32;
    for i in 0..SEGMENTS {
        let t = (i as f32 + 0.5) / SEGMENTS as f32;
        let db = t * 60.0 - 60.0;
        let color = if db > -3.0 {
            theme::LIVE
        } else if db > -12.0 {
            theme::WARN
        } else {
            theme::GOOD
        };
        let color = if t <= m.level {
            color
        } else {
            color.gamma_multiply(0.12)
        };
        let y = rect.max.y - (i as f32 + 1.0) * h - i as f32 * gap;
        p.rect_filled(
            ERect::from_min_size(Pos2::new(rect.min.x, y), Vec2::new(rect.width(), h)),
            CornerRadius::same(1),
            color,
        );
    }
    if m.peak > 0.02 {
        let y = rect.max.y - m.peak * rect.height();
        p.line_segment(
            [
                Pos2::new(rect.min.x - 1.0, y),
                Pos2::new(rect.max.x + 1.0, y),
            ],
            Stroke::new(2.0, Color32::WHITE),
        );
    }
}

/// A small on/off pill for a channel strip.
fn pill(ui: &mut Ui, on: &mut bool, text: &str, color: Color32, tip: &str) {
    let fg = if *on { color } else { theme::WEAK };
    let bg = if *on {
        color.gamma_multiply(0.18)
    } else {
        theme::BG
    };
    let b = egui::Button::new(egui::RichText::new(text).size(10.5).color(fg))
        .fill(bg)
        .stroke(Stroke::NONE)
        .corner_radius(CornerRadius::same(5))
        .min_size(Vec2::new(0.0, 18.0));
    if ui.add(b).on_hover_text(tip).clicked() {
        *on = !*on;
    }
}

const VOICE_TIP: &str = "Studio voice chain: cuts rumble below 80 Hz, gates out background noise, \
     and evens out your level with a gentle compressor. Right-click the channel for the gate level.";
const DUCK_TIP: &str =
    "Turn this down while you talk, and bring it back when you stop. Use it on music.";

fn mixer(ui: &mut Ui, st: &mut UiState, project: &mut Project, engine: &Engine) {
    heading(ui, "Audio Mixer");
    let stats = engine.stats();
    let peaks = stats.audio_peaks;
    let master = stats.master;
    let strip_w = 88.0;
    let master_w = 124.0;
    let h = ui.available_height();
    let mut remove = None;

    ui.horizontal_top(|ui| {
        ui.spacing_mut().item_spacing.x = 8.0;
        let channels_w = (ui.available_width() - master_w - 8.0).max(strip_w);
        ui.allocate_ui(Vec2::new(channels_w, h), |ui| {
            egui::ScrollArea::horizontal()
                .id_salt("mixer")
                .show(ui, |ui| {
                    ui.horizontal_top(|ui| {
                        for a in &mut project.audio {
                            let peak = peaks.get(&a.id.0).copied().unwrap_or(f32::NEG_INFINITY);
                            let m = st.meters.entry(a.id.0).or_default();
                            m.update(if a.muted { 0.0 } else { db_to_meter(peak) });
                            let m = *m;
                            let frame = egui::Frame::new()
                                .fill(theme::RAISED)
                                .corner_radius(CornerRadius::same(7))
                                .inner_margin(egui::Margin::same(6));
                            let r = frame.show(ui, |ui| {
                                ui.set_width(strip_w - 12.0);
                                ui.set_height(h - 22.0);
                                ui.vertical_centered(|ui| {
                                    ui.spacing_mut().item_spacing.y = 4.0;
                                    ui.add(
                                        egui::Label::new(
                                            egui::RichText::new(&a.name).strong().size(11.5),
                                        )
                                        .truncate(),
                                    )
                                    .on_hover_text(&a.name);
                                    let fader_h = (ui.available_height() - 52.0).max(40.0);
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 6.0;
                                        ui.add_space(6.0);
                                        let (mr, _) = ui.allocate_exact_size(
                                            Vec2::new(10.0, fader_h),
                                            Sense::hover(),
                                        );
                                        vmeter(ui.painter(), mr, &m);
                                        let mut db = if a.volume > 0.0 {
                                            20.0 * a.volume.log10()
                                        } else {
                                            -60.0
                                        };
                                        ui.spacing_mut().slider_width = fader_h;
                                        let s = egui::Slider::new(&mut db, -60.0..=6.0)
                                            .vertical()
                                            .show_value(false);
                                        if ui
                                            .add(s)
                                            .on_hover_text("Volume. Double-click the number below to reset.")
                                            .changed()
                                        {
                                            a.volume = if db <= -60.0 {
                                                0.0
                                            } else {
                                                10f32.powf(db / 20.0)
                                            };
                                        }
                                    });
                                    let db = if a.volume > 0.0 {
                                        20.0 * a.volume.log10()
                                    } else {
                                        f32::NEG_INFINITY
                                    };
                                    let text = if db.is_finite() {
                                        format!("{db:.0} dB")
                                    } else {
                                        "off".into()
                                    };
                                    if ui
                                        .add(egui::Label::new(egui::RichText::new(text).size(11.0)).sense(Sense::click()))
                                        .double_clicked()
                                    {
                                        a.volume = 1.0;
                                    }
                                    ui.horizontal(|ui| {
                                        ui.spacing_mut().item_spacing.x = 3.0;
                                        let mic = matches!(a.kind, AudioSourceKind::Microphone { .. });
                                        if mic {
                                            pill(ui, &mut a.voice_fx, "Voice", theme::MINT, VOICE_TIP);
                                        } else {
                                            pill(ui, &mut a.duck, "Duck", theme::ACCENT_HOVER, DUCK_TIP);
                                        }
                                        pill(ui, &mut a.muted, "Mute", theme::LIVE, "Mute this source");
                                    });
                                });
                            });
                            r.response.context_menu(|ui| {
                                ui.label(egui::RichText::new(&a.name).strong());
                                ui.separator();
                                ui.checkbox(&mut a.voice_fx, "Voice chain").on_hover_text(VOICE_TIP);
                                if a.voice_fx {
                                    ui.add(
                                        egui::Slider::new(&mut a.gate_db, -70.0..=-20.0)
                                            .text("noise gate")
                                            .suffix(" dB")
                                            .step_by(1.0),
                                    )
                                    .on_hover_text(
                                        "Sound quieter than this is turned down. Raise it if keyboard or fan \
                                         noise gets through; lower it if your quiet words get cut.",
                                    );
                                }
                                ui.checkbox(&mut a.duck, "Duck under my voice").on_hover_text(DUCK_TIP);
                                ui.checkbox(&mut a.monitor, "Hear it in my monitor").on_hover_text(
                                    "Play this source on your speakers or headphones too. \
                                     Turn monitoring on and pick a sound profile under Monitor.",
                                );
                                ui.separator();
                                if ui.button("Remove").clicked() {
                                    remove = Some(a.id);
                                    ui.close();
                                }
                            });
                        }
                        add_audio_strip(ui, st, Vec2::new(44.0, h - 2.0));
                    });
                });
        });

        // Master strip: what viewers actually hear, after the limiter.
        let frame = egui::Frame::new()
            .fill(theme::RAISED)
            .stroke(Stroke::new(1.0, theme::ACCENT.gamma_multiply(0.7)))
            .corner_radius(CornerRadius::same(7))
            .inner_margin(egui::Margin::same(6));
        frame.show(ui, |ui| {
            ui.set_width(master_w - 12.0);
            ui.set_height(h - 22.0);
            ui.vertical_centered(|ui| {
                ui.spacing_mut().item_spacing.y = 3.0;
                ui.label(egui::RichText::new("STREAM OUT").strong().size(11.0));
                let (text, color, tip) = loudness_verdict(master.loudness_lufs);
                let big = if master.loudness_lufs.is_finite() && master.loudness_lufs > -50.0 {
                    format!("{:.0}", master.loudness_lufs)
                } else {
                    "--".into()
                };
                ui.label(egui::RichText::new(big).size(26.0).strong().color(color))
                    .on_hover_text(tip);
                ui.label(egui::RichText::new(format!("LUFS · {}", short_verdict(&text, master.loudness_lufs))).size(10.5).color(theme::WEAK))
                    .on_hover_text(tip);
                let mh = (ui.available_height() - 46.0).max(30.0);
                let (mr, _) = ui.allocate_exact_size(Vec2::new(14.0, mh), Sense::hover());
                let m = st.meters.entry(MASTER).or_default();
                m.update(db_to_meter(master.peak_db));
                vmeter(ui.painter(), mr, m);
                let lim = if master.limiter_db < -0.5 {
                    egui::RichText::new(format!("limiting {:.0} dB", master.limiter_db)).color(theme::WARN)
                } else {
                    egui::RichText::new("limiter ready").color(theme::WEAK)
                };
                ui.label(lim.size(10.0)).on_hover_text(
                    "The limiter catches peaks at -1 dB so the stream never crackles. If it's busy all the time, something is too loud.",
                );
                monitor_button(ui, st, project, &stats.monitor);
            });
        });
    });
    if let Some(id) = remove {
        project.remove_audio(id);
        st.meters.remove(&id.0);
    }
    if let Some((name, kind)) = st.add_audio.take() {
        project.add_audio(&name, kind);
    }
}

fn short_kind(kind: DeviceKind) -> &'static str {
    match kind {
        DeviceKind::Flat => "Flat",
        DeviceKind::DesktopSpeakers => "Speakers",
        DeviceKind::LaptopSpeakers => "Laptop",
        DeviceKind::Headphones => "Headphones",
        DeviceKind::Earbuds => "Earbuds",
        DeviceKind::Soundbar => "Soundbar",
    }
}

/// Small button under the master meter that opens the monitor window and
/// says what's playing where.
fn monitor_button(
    ui: &mut Ui,
    st: &mut UiState,
    project: &Project,
    status: &Option<chimcast_win::monitor::MonitorStatus>,
) {
    let m = &project.settings.monitor;
    let (text, color, tip) = match status {
        Some(s) if s.error.is_some() => (
            "Monitor: no device".to_string(),
            theme::WARN,
            s.error.clone().unwrap_or_default(),
        ),
        Some(s) => {
            let kind = s
                .device
                .as_ref()
                .map(|d| m.profiles.get(&d.id).map_or(d.kind, |p| p.kind))
                .unwrap_or(DeviceKind::Flat);
            let name = s.device.as_ref().map_or("", |d| d.name.as_str());
            (
                format!("Monitor · {}", short_kind(kind)),
                theme::ACCENT,
                format!(
                    "Playing on {name} with the {} profile. Click to change.",
                    kind.label()
                ),
            )
        }
        None => (
            "Monitor off".to_string(),
            theme::WEAK,
            "Hear yourself on speakers, headphones or AirPods, with a sound profile for each. \
             Your stream is never affected."
                .to_string(),
        ),
    };
    let b = egui::Button::new(egui::RichText::new(text).size(10.5).color(color))
        .fill(theme::BG)
        .stroke(Stroke::new(1.0, color.gamma_multiply(0.35)))
        .corner_radius(CornerRadius::same(5))
        .min_size(Vec2::new(ui.available_width(), 20.0));
    if ui.add(b).on_hover_text(tip).clicked() {
        st.show_monitor = !st.show_monitor;
    }
}

/// Monitor output and per-device sound profiles.
fn monitor_window(ctx: &egui::Context, st: &mut UiState, project: &mut Project, engine: &Engine) {
    let stale = st
        .outputs
        .as_ref()
        .is_none_or(|(at, _, _)| at.elapsed() > Duration::from_secs(3));
    if stale {
        st.outputs = Some((
            Instant::now(),
            devices::outputs().unwrap_or_default(),
            devices::default_output().ok(),
        ));
    }
    let (list, default) = match &st.outputs {
        Some((_, l, d)) => (l.clone(), d.clone()),
        None => (Vec::new(), None),
    };
    let status = engine.stats().monitor;
    let mut open = true;
    egui::Window::new("Monitor & sound profiles")
        .open(&mut open)
        .resizable(false)
        .default_width(420.0)
        .show(ctx, |ui| {
            let m = &mut project.settings.monitor;
            ui.label(
                egui::RichText::new(
                    "Hear your mic and other sources on your own speakers or headphones. \
                     Each device keeps its own sound profile. Only what you hear changes: \
                     your stream and recordings stay exactly the same.",
                )
                .color(theme::WEAK),
            );
            ui.add_space(6.0);
            ui.checkbox(&mut m.enabled, egui::RichText::new("Monitor on").strong());

            ui.horizontal(|ui| {
                ui.label("Play on");
                let label = |d: &devices::OutputDevice| format!("{} ({})", d.name, short_kind(d.kind));
                let current = match &m.device_id {
                    None => "Windows default (follows Windows)".to_string(),
                    Some(id) => list
                        .iter()
                        .find(|d| d.id == *id)
                        .map_or("Device not connected".to_string(), label),
                };
                egui::ComboBox::from_id_salt("monitor-device")
                    .width(300.0)
                    .selected_text(current)
                    .show_ui(ui, |ui| {
                        ui.selectable_value(&mut m.device_id, None, "Windows default (follows Windows)")
                            .on_hover_text(
                                "Switches when Windows does, e.g. when AirPods connect, \
                                 and picks up that device's profile.",
                            );
                        for d in &list {
                            ui.selectable_value(&mut m.device_id, Some(d.id.clone()), label(d));
                        }
                    });
            });

            // The device whose profile is shown: what's playing, else what would.
            let target = status
                .as_ref()
                .and_then(|s| s.device.clone())
                .or_else(|| match &m.device_id {
                    Some(id) => list.iter().find(|d| d.id == *id).cloned(),
                    None => default.clone(),
                });
            if let Some(s) = &status {
                if let Some(e) = &s.error {
                    ui.colored_label(theme::WARN, format!("Can't play on that device: {e}"));
                } else if let Some(d) = &s.device {
                    ui.colored_label(theme::MINT, format!("Playing on {}", d.name));
                }
            }

            ui.add_space(8.0);
            ui.separator();
            let Some(device) = target else {
                ui.label("No playback device found.");
                return;
            };
            let saved = m.profiles.contains_key(&device.id);
            let mut p = m
                .profiles
                .get(&device.id)
                .copied()
                .unwrap_or_else(|| SoundProfile::preset(device.kind));
            let before = p;
            ui.label(egui::RichText::new(format!("Sound profile for {}", device.name)).strong());
            if !saved {
                ui.label(
                    egui::RichText::new(format!(
                        "Looks like {}, so it starts on that preset.",
                        device.kind.label().to_lowercase()
                    ))
                    .size(11.0)
                    .color(theme::WEAK),
                );
            }
            egui::Grid::new("monitor-profile")
                .num_columns(2)
                .spacing([12.0, 6.0])
                .show(ui, |ui| {
                    ui.label("Preset");
                    egui::ComboBox::from_id_salt("monitor-preset")
                        .width(220.0)
                        .selected_text(if p.is_preset() {
                            p.kind.label().to_string()
                        } else {
                            format!("{} (adjusted)", p.kind.label())
                        })
                        .show_ui(ui, |ui| {
                            for k in DeviceKind::ALL {
                                if ui
                                    .selectable_label(p.kind == k && p.is_preset(), k.label())
                                    .on_hover_text(k.blurb())
                                    .clicked()
                                {
                                    p = SoundProfile::preset(k);
                                }
                            }
                        });
                    ui.end_row();
                    ui.label("");
                    ui.label(egui::RichText::new(p.kind.blurb()).size(11.0).color(theme::WEAK));
                    ui.end_row();

                    let db = |ui: &mut Ui, v: &mut f32, range, tip: &str| {
                        ui.add(
                            egui::Slider::new(v, range)
                                .suffix(" dB")
                                .step_by(0.5)
                                .fixed_decimals(1),
                        )
                        .on_hover_text(tip);
                    };
                    ui.label("Volume");
                    db(ui, &mut p.volume_db, -30.0..=6.0, "How loud the monitor plays on this device.");
                    ui.end_row();
                    ui.label("Bass");
                    db(ui, &mut p.bass_db, -12.0..=12.0, "Low end, around 120 Hz and below.");
                    ui.end_row();
                    ui.label("Voices");
                    db(ui, &mut p.voice_db, -12.0..=12.0, "Presence around 2.5 kHz: makes speech and vocals clearer.");
                    ui.end_row();
                    ui.label("Treble");
                    db(ui, &mut p.treble_db, -12.0..=12.0, "Sparkle and hiss, 8 kHz and up. Turn down if it's harsh.");
                    ui.end_row();
                    ui.label("Low cut");
                    ui.add(
                        egui::Slider::new(&mut p.low_cut_hz, 0.0..=250.0)
                            .step_by(10.0)
                            .custom_formatter(|v, _| {
                                if v < 20.0 { "off".into() } else { format!("{v:.0} Hz") }
                            }),
                    )
                    .on_hover_text("Removes bass the speaker can't play, so it doesn't rattle or distort.");
                    ui.end_row();
                    ui.label("Balance");
                    ui.add(
                        egui::Slider::new(&mut p.balance, -1.0..=1.0)
                            .step_by(0.05)
                            .custom_formatter(|v, _| {
                                if v.abs() < 0.01 {
                                    "center".into()
                                } else if v < 0.0 {
                                    format!("L {:.0}%", -v * 100.0)
                                } else {
                                    format!("R {:.0}%", v * 100.0)
                                }
                            }),
                    );
                    ui.end_row();
                    ui.label("");
                    ui.vertical(|ui| {
                        ui.checkbox(&mut p.crossfeed, "Crossfeed").on_hover_text(
                            "Lets each ear hear a little of the other side, like speakers do. \
                             Less tiring on headphones.",
                        );
                        ui.checkbox(&mut p.night_mode, "Night mode").on_hover_text(
                            "Turns loud moments down and quiet ones up, for late nights or TV speakers.",
                        );
                        ui.checkbox(&mut p.mono, "Mono").on_hover_text(
                            "Both sides the same. Handy with one earbud in.",
                        );
                    });
                    ui.end_row();
                });
            if p != before {
                m.profiles.insert(device.id.clone(), p);
            }
            if saved && !p.is_preset() && ui.button("Reset to preset").clicked() {
                m.profiles.insert(device.id.clone(), SoundProfile::preset(p.kind));
            }

            ui.add_space(8.0);
            ui.separator();
            ui.label(egui::RichText::new("What you hear").strong());
            if project.audio.is_empty() {
                ui.label("No audio sources yet.");
            }
            let default_id = default.as_ref().map(|d| d.id.clone());
            for a in &mut project.audio {
                let echo = match &a.kind {
                    AudioSourceKind::Desktop { device_id } => {
                        device_id.clone().or(default_id.clone()).as_deref() == Some(device.id.as_str())
                    }
                    AudioSourceKind::Microphone { .. } => false,
                };
                ui.horizontal(|ui| {
                    ui.add_enabled_ui(!echo, |ui| {
                        ui.checkbox(&mut a.monitor, &a.name);
                    });
                    if echo {
                        ui.label(
                            egui::RichText::new("already plays here (monitoring it would echo)")
                                .size(11.0)
                                .color(theme::WEAK),
                        );
                    }
                });
            }
            if project.settings.monitor.enabled && !project.audio.iter().any(|a| a.monitor) {
                ui.label(
                    egui::RichText::new("Tick a source above to hear it.")
                        .size(11.0)
                        .color(theme::WARN),
                );
            }
        });
    st.show_monitor = open;
}

fn short_verdict(text: &str, lufs: f32) -> &'static str {
    if text == "silent" {
        "silent"
    } else if lufs > -9.0 {
        "too loud"
    } else if lufs > -12.0 {
        "hot"
    } else if lufs >= -18.0 {
        "sweet spot"
    } else {
        "quiet"
    }
}

/// The "+" at the end of the channel strips: pick a microphone or output to add.
fn add_audio_strip(ui: &mut Ui, st: &mut UiState, size: Vec2) {
    let (rect, response) = ui.allocate_exact_size(size, Sense::click());
    let p = ui.painter();
    let stroke = if response.hovered() {
        Stroke::new(1.0, theme::ACCENT)
    } else {
        Stroke::new(1.0, theme::BORDER)
    };
    p.rect_stroke(rect, CornerRadius::same(7), stroke, StrokeKind::Inside);
    p.text(
        rect.center(),
        egui::Align2::CENTER_CENTER,
        "+",
        egui::FontId::proportional(24.0),
        theme::WEAK,
    );
    let response = response
        .on_hover_cursor(egui::CursorIcon::PointingHand)
        .on_hover_text("Add a microphone or desktop audio");
    egui::Popup::menu(&response).show(|ui| {
        let mut add = |ui: &mut Ui, name: String, kind: AudioSourceKind| {
            if ui.button(&name).clicked() {
                st.add_audio = Some((name, kind));
                ui.close();
            }
        };
        ui.label("Microphones");
        add(
            ui,
            "Mic".into(),
            AudioSourceKind::Microphone { device_id: None },
        );
        for d in devices::microphones().unwrap_or_default() {
            add(
                ui,
                d.name.clone(),
                AudioSourceKind::Microphone {
                    device_id: Some(d.id),
                },
            );
        }
        ui.separator();
        ui.label("Desktop audio");
        add(
            ui,
            "Desktop Audio".into(),
            AudioSourceKind::Desktop { device_id: None },
        );
        for d in devices::speakers().unwrap_or_default() {
            add(
                ui,
                d.name.clone(),
                AudioSourceKind::Desktop {
                    device_id: Some(d.id),
                },
            );
        }
    });
}

fn elapsed(since: Option<Instant>) -> String {
    let s = since.map_or(0, |t| t.elapsed().as_secs());
    format!("{:02}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60)
}

fn settings(ui: &mut Ui, st: &mut UiState, project: &mut Project, live: bool) {
    let s = &mut project.settings;
    egui::Grid::new("settings")
        .num_columns(2)
        .spacing([12.0, 8.0])
        .show(ui, |ui| {
            ui.label(egui::RichText::new("Video").strong());
            ui.end_row();
            ui.label("Resolution");
            ui.add_enabled_ui(!live, |ui| {
                egui::ComboBox::from_id_salt("res")
                    .selected_text(format!("{}x{}", s.video.width, s.video.height))
                    .show_ui(ui, |ui| {
                        for (w, h) in [(1920, 1080), (1600, 900), (1280, 720), (2560, 1440)] {
                            if ui
                                .selectable_label(
                                    (s.video.width, s.video.height) == (w, h),
                                    format!("{w}x{h}"),
                                )
                                .clicked()
                            {
                                s.video.width = w;
                                s.video.height = h;
                            }
                        }
                    });
            });
            ui.end_row();
            ui.label("Frame rate");
            ui.add_enabled_ui(!live, |ui| {
                ui.horizontal(|ui| {
                    ui.radio_value(&mut s.video.fps, 30, "30");
                    ui.radio_value(&mut s.video.fps, 60, "60");
                });
            });
            ui.end_row();

            ui.label(egui::RichText::new("Encoder").strong());
            ui.end_row();
            ui.label("Video bitrate");
            ui.add_enabled(
                !live,
                egui::Slider::new(&mut s.encoder.video_bitrate_kbps, 1000..=20000)
                    .suffix(" kbps")
                    .step_by(250.0),
            );
            ui.end_row();
            ui.label("Keyframe interval");
            ui.add_enabled(
                !live,
                egui::Slider::new(&mut s.encoder.keyframe_interval_secs, 1..=10).suffix(" s"),
            );
            ui.end_row();
            ui.label("Audio bitrate");
            ui.add_enabled_ui(!live, |ui| {
                egui::ComboBox::from_id_salt("abr")
                    .selected_text(format!("{} kbps", s.encoder.audio_bitrate_kbps))
                    .show_ui(ui, |ui| {
                        for &b in AUDIO_BITRATES_KBPS {
                            ui.selectable_value(
                                &mut s.encoder.audio_bitrate_kbps,
                                b,
                                format!("{b} kbps"),
                            );
                        }
                    });
            });
            ui.end_row();

            ui.label(egui::RichText::new("Recording").strong());
            ui.end_row();
            ui.label("Folder");
            let mut dir = s.recording.directory.display().to_string();
            if ui.text_edit_singleline(&mut dir).changed() {
                s.recording.directory = dir.into();
            }
            ui.end_row();

            ui.label(egui::RichText::new("Stream").strong());
            ui.end_row();
            ui.label("Service");
            let current = STREAM_PRESETS
                .iter()
                .find(|(_, url)| *url == s.stream.server)
                .map_or("Custom", |(n, _)| n);
            egui::ComboBox::from_id_salt("service")
                .selected_text(current)
                .show_ui(ui, |ui| {
                    for (name, url) in STREAM_PRESETS {
                        if ui
                            .selectable_label(s.stream.server == *url, *name)
                            .clicked()
                        {
                            s.stream.server = url.to_string();
                        }
                    }
                });
            ui.end_row();
            ui.label("Server");
            ui.add(egui::TextEdit::singleline(&mut s.stream.server).desired_width(320.0));
            ui.end_row();
            ui.label("Stream key");
            ui.horizontal(|ui| {
                ui.add(
                    egui::TextEdit::singleline(&mut s.stream.key)
                        .password(!st.show_key)
                        .desired_width(260.0),
                );
                ui.checkbox(&mut st.show_key, "show");
            });
            ui.end_row();

            ui.label("Streamlabs token");
            ui.add(
                egui::TextEdit::singleline(&mut s.stream.streamlabs_token)
                    .password(true)
                    .hint_text("for Test Widgets")
                    .desired_width(260.0),
            );
            ui.end_row();

            ui.label(egui::RichText::new("Audio").strong());
            ui.end_row();
            ui.label("Monitor");
            if ui
                .button("Monitor & sound profiles…")
                .on_hover_text(
                    "Hear yourself, with settings for speakers, headphones, AirPods or a soundbar",
                )
                .clicked()
            {
                st.show_monitor = true;
            }
            ui.end_row();

            ui.label(egui::RichText::new("App").strong());
            ui.end_row();
            ui.label("Updates");
            ui.checkbox(
                &mut s.auto_update,
                "Install new builds when Chimcast starts",
            );
            ui.end_row();
        });
    if live {
        ui.label("Video and encoder settings are locked while streaming or recording.");
    }
}

/// Canvas preview with click-to-select, drag-to-move and corner-drag-to-resize.
fn preview(ui: &mut Ui, st: &mut UiState, project: &mut Project, engine: &mut Engine) {
    let (cw, ch) = project.canvas_size();
    let avail = ui.available_rect_before_wrap();
    ui.painter().rect_filled(
        avail,
        CornerRadius::same(theme::RADIUS),
        Color32::from_rgb(0x08, 0x09, 0x0C),
    );
    let avail = avail.shrink(6.0);
    let fit =
        Rect::new(avail.min.x, avail.min.y, avail.width(), avail.height()).fit_aspect(cw / ch);
    let rect = ERect::from_min_size(Pos2::new(fit.x, fit.y), Vec2::new(fit.w, fit.h));
    ui.painter()
        .add(theme::card_shadow().as_shape(rect, CornerRadius::same(2)));
    let response = ui.allocate_rect(rect, Sense::click_and_drag());
    let painter = ui.painter_at(rect);
    painter.image(
        PREVIEW,
        rect,
        ERect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)),
        Color32::WHITE,
    );
    ui.painter().rect_stroke(
        rect.expand(1.0),
        CornerRadius::ZERO,
        Stroke::new(1.0, theme::BORDER),
        StrokeKind::Outside,
    );

    let scale = rect.width() / cw;
    let to_screen = |r: &Rect| {
        ERect::from_min_size(
            rect.min + Vec2::new(r.x, r.y) * scale,
            Vec2::new(r.w, r.h) * scale,
        )
    };
    let to_canvas = |p: Pos2| ((p.x - rect.min.x) / scale, (p.y - rect.min.y) / scale);
    const HANDLE: f32 = 8.0;

    if response.drag_started() || response.clicked() || response.secondary_clicked() {
        if let Some(pos) = response.interact_pointer_pos() {
            let on_handle = st
                .selected
                .and_then(|id| project.active().item(id))
                .is_some_and(|item| (to_screen(&item.rect).max - pos).length() <= HANDLE * 1.5);
            if on_handle {
                st.drag = Some(Drag::Resize);
            } else {
                let (x, y) = to_canvas(pos);
                st.selected = project.active().hit_test(x, y);
                st.drag = st.selected.map(|_| Drag::Move);
            }
            st.drag_origin = st
                .selected
                .and_then(|id| project.active().item(id))
                .map(|item| (item.rect, Vec2::ZERO));
        }
    }
    if response.dragged() {
        if let (Some(id), Some(mode), Some((origin, moved))) =
            (st.selected, st.drag, st.drag_origin.as_mut())
        {
            *moved += response.drag_delta() / scale;
            let (free, no_snap) = ui.input(|i| (i.modifiers.shift, i.modifiers.alt));
            let others: Vec<Rect> = project
                .active()
                .items
                .iter()
                .filter(|i| i.visible && i.id != id)
                .map(|i| i.rect)
                .collect();
            // Snap distance: about 8 screen pixels, whatever the preview size.
            let threshold = if no_snap || st.no_snap {
                -1.0
            } else {
                8.0 / scale
            };
            let (new_rect, guides) = match mode {
                Drag::Move => {
                    let raw = Rect::new(origin.x + moved.x, origin.y + moved.y, origin.w, origin.h);
                    snap::snap_move(raw, &others, (cw, ch), threshold)
                }
                Drag::Resize => {
                    let w = (origin.w + moved.x).max(16.0);
                    let h = if free {
                        (origin.h + moved.y).max(16.0)
                    } else {
                        w * origin.h / origin.w.max(1.0)
                    };
                    let raw = Rect::new(origin.x, origin.y, w, h);
                    snap::snap_resize(raw, &others, (cw, ch), threshold, !free)
                }
            };
            st.guides = guides;
            if let Some(item) = project.active_mut().item_mut(id) {
                item.rect = new_rect;
            }
        }
    }
    if response.drag_stopped() {
        st.drag = None;
        st.drag_origin = None;
        st.guides.clear();
    }
    for g in &st.guides {
        let stroke = Stroke::new(1.0, theme::ACCENT_HOVER);
        match *g {
            Guide::X(x) => {
                let x = rect.min.x + x * scale;
                painter.line_segment([Pos2::new(x, rect.min.y), Pos2::new(x, rect.max.y)], stroke);
            }
            Guide::Y(y) => {
                let y = rect.min.y + y * scale;
                painter.line_segment([Pos2::new(rect.min.x, y), Pos2::new(rect.max.x, y)], stroke);
            }
        }
    }
    preview_menu(&response, st, project, engine);

    if let Some(item) = st.selected.and_then(|id| project.active().item(id)) {
        let r = to_screen(&item.rect);
        let stroke = Stroke::new(1.5, theme::ACCENT);
        painter.rect_stroke(r, CornerRadius::ZERO, stroke, StrokeKind::Inside);
        painter.rect_filled(
            ERect::from_center_size(r.max, Vec2::splat(HANDLE)),
            CornerRadius::ZERO,
            theme::ACCENT,
        );
        if st.drag.is_some() {
            // Live numbers while dragging, so placing a webcam in a frame is exact.
            let text = format!(
                "x {:.0}  y {:.0}  ·  {:.0} × {:.0}",
                item.rect.x, item.rect.y, item.rect.w, item.rect.h
            );
            let galley =
                painter.layout_no_wrap(text, egui::FontId::monospace(12.0), Color32::WHITE);
            let at = Pos2::new(
                r.min.x,
                (r.min.y - galley.size().y - 6.0).max(rect.min.y + 2.0),
            );
            let bg = ERect::from_min_size(at, galley.size()).expand2(Vec2::new(6.0, 3.0));
            painter.rect_filled(bg, CornerRadius::same(4), theme::BG.gamma_multiply(0.85));
            painter.galley(at, galley, Color32::WHITE);
        }
    }
    go_live_overlay(ui, &painter, rect, st, project, engine);
}

/// Right-click on the preview: layer order and placement for the source under the pointer.
fn preview_menu(
    response: &egui::Response,
    st: &mut UiState,
    project: &mut Project,
    engine: &Engine,
) {
    let Some(id) = st.selected else {
        return;
    };
    let (cw, ch) = project.canvas_size();
    response.context_menu(|ui| {
        let Some(name) = project.active().item(id).map(|i| i.name.clone()) else {
            ui.close();
            return;
        };
        ui.label(egui::RichText::new(name).strong());
        ui.separator();
        let scene = project.active_mut();
        if ui.button("Bring to front").clicked() {
            scene.to_front(id);
            ui.close();
        }
        if ui.button("Send to back").clicked() {
            scene.to_back(id);
            ui.close();
        }
        ui.separator();
        if ui.button("Center on canvas").clicked() {
            if let Some(item) = scene.item_mut(id) {
                item.rect.x = (cw - item.rect.w) / 2.0;
                item.rect.y = (ch - item.rect.h) / 2.0;
            }
            ui.close();
        }
        if ui.button("Fit to canvas").clicked() {
            let aspect = engine
                .source_size(id)
                .map(|(w, h)| w as f32 / h as f32)
                .unwrap_or(cw / ch);
            if let Some(item) = scene.item_mut(id) {
                item.rect = Rect::new(0.0, 0.0, cw, ch).fit_aspect(aspect);
            }
            ui.close();
        }
        if ui.button("Stretch to canvas").clicked() {
            if let Some(item) = scene.item_mut(id) {
                item.rect = Rect::new(0.0, 0.0, cw, ch);
            }
            ui.close();
        }
        ui.separator();
        if ui.button("Hide").clicked() {
            if let Some(item) = scene.item_mut(id) {
                item.visible = false;
            }
            ui.close();
        }
        if ui.button("Remove").clicked() {
            let scene_id = project.active_scene;
            project.remove_item(scene_id, id);
            st.selected = None;
            ui.close();
        }
    });
}

/// Seconds the Go Live countdown runs before the stream starts.
const COUNTDOWN_SECS: f32 = 3.0;
/// How long the "You're live" burst plays.
const CELEBRATE_SECS: f32 = 2.2;

/// Countdown before going live (so you can get ready, or cancel), then a
/// short burst once the stream is really on air.
fn go_live_overlay(
    ui: &mut Ui,
    painter: &egui::Painter,
    rect: ERect,
    st: &mut UiState,
    project: &Project,
    engine: &mut Engine,
) {
    let ease_out = |t: f32| 1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3);
    if let Some(start) = st.countdown {
        let t = start.elapsed().as_secs_f32();
        if t >= COUNTDOWN_SECS {
            st.countdown = None;
            go_live(st, project, engine);
        } else {
            painter.rect_filled(rect, CornerRadius::ZERO, Color32::from_black_alpha(140));
            let n = (COUNTDOWN_SECS - t).ceil() as i32;
            let frac = t.fract();
            // Each number pops in big and settles, then fades out at the end of its second.
            let size = 140.0 * (1.35 - 0.35 * ease_out(frac * 3.0));
            let alpha = 1.0 - (frac - 0.7).max(0.0) / 0.3;
            let c = rect.center();
            let ring = rect.height() * 0.22;
            // Ring that drains as the second passes.
            let steps = 64;
            let sweep = (1.0 - frac) * std::f32::consts::TAU;
            let pts: Vec<Pos2> = (0..=steps)
                .map(|i| {
                    let a = -std::f32::consts::FRAC_PI_2 + sweep * i as f32 / steps as f32;
                    c + Vec2::angled(a) * ring
                })
                .collect();
            painter.circle_stroke(c, ring, Stroke::new(3.0, Color32::from_white_alpha(25)));
            painter.add(egui::Shape::line(
                pts,
                Stroke::new(5.0, theme::ACCENT_HOVER),
            ));
            painter.text(
                c,
                egui::Align2::CENTER_CENTER,
                n.to_string(),
                egui::FontId::proportional(size.min(rect.height() * 0.4)),
                Color32::WHITE.gamma_multiply(alpha),
            );
            painter.text(
                c + Vec2::new(0.0, ring + 28.0),
                egui::Align2::CENTER_CENTER,
                "Going live. Press Cancel countdown to stop.",
                egui::FontId::proportional(15.0),
                theme::TEXT,
            );
        }
    }

    // Start the burst the first time the stream is actually running.
    let running = engine
        .streaming_status()
        .is_some_and(|s| s.state == OutputState::Running);
    if running && !st.was_running {
        st.celebrate = Some(Instant::now());
    }
    st.was_running = running;
    if let Some(start) = st.celebrate {
        let t = start.elapsed().as_secs_f32();
        if t > CELEBRATE_SECS {
            st.celebrate = None;
            return;
        }
        let c = rect.center();
        let fade = 1.0 - (t / CELEBRATE_SECS).powi(2);
        // Two shock rings.
        for (delay, color) in [(0.0, theme::LIVE), (0.18, theme::ACCENT_HOVER)] {
            let k = ease_out((t - delay) / 0.9);
            if k > 0.0 {
                let r = k * rect.width() * 0.45;
                painter.circle_stroke(
                    c,
                    r,
                    Stroke::new(6.0 * (1.0 - k) + 1.0, color.gamma_multiply(fade)),
                );
            }
        }
        // Sparks on fixed angles: the same burst every time, nothing random.
        let k = ease_out(t / 1.2);
        for i in 0..28 {
            let a = i as f32 * 2.399_963; // golden angle spreads them evenly
            let speed = 0.55 + 0.45 * ((i * 7 % 11) as f32 / 10.0);
            let d = k * speed * rect.height() * 0.5;
            let p = c + Vec2::angled(a) * d + Vec2::new(0.0, 40.0 * t * t);
            let color = [theme::LIVE, theme::ACCENT_HOVER, theme::MINT, theme::WARN][i % 4];
            painter.circle_filled(p, 3.0 * fade + 0.5, color.gamma_multiply(fade));
        }
        // Banner pops in with a little overshoot, holds, then fades.
        let x = (t / 0.35).clamp(0.0, 1.0);
        let pop = 1.0 + 0.25 * (x * std::f32::consts::PI).sin();
        let scale = (ease_out(t / 0.25) * pop).max(0.01);
        let banner = ERect::from_center_size(c, Vec2::new(260.0, 64.0) * scale);
        painter.rect_filled(
            banner,
            CornerRadius::same(12),
            theme::LIVE.gamma_multiply(0.92 * fade),
        );
        painter.text(
            c,
            egui::Align2::CENTER_CENTER,
            "YOU'RE LIVE",
            egui::FontId::proportional(30.0 * scale),
            Color32::WHITE.gamma_multiply(fade),
        );
        ui.ctx().request_repaint();
    }
}
