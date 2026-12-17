//! Native macOS Liquid Glass floating volume HUD built with Rune.
//!
//! Shared between the live non-activating overlay panel and Rune's headless CLI (`--snap`,
//! `--tree`, `--script`) so visual verification exercises the exact production view tree.

use std::sync::{Arc, OnceLock};

use rune::tok::motion;
use rune::{
    Align, Color, Cx, Drag, El, LineCap, Path, Phase, Shadow, Shape, SystemMaterial, TextStyle, Tx,
    canvas, col, el, memo, oklch, row, text,
};

use crate::protocol::VolumeState;

pub const CARD_W: f32 = 316.0;
pub const CARD_H: f32 = 76.0;
pub const SHADOW_MARGIN: f32 = 36.0;
pub const HUD_WINDOW_SIZE: (f32, f32) =
    (CARD_W + 2.0 * SHADOW_MARGIN, CARD_H + 2.0 * SHADOW_MARGIN);

const CARD_RADIUS: f32 = 22.0;
const CARD_PAD_X: f32 = 14.0;
const MUTE_BTN_SIZE: f32 = 38.0;
const ROW_GAP: f32 = 12.0;
const TRACK_W: f32 = CARD_W - 2.0 * CARD_PAD_X - MUTE_BTN_SIZE - ROW_GAP;
const TRACK_H: f32 = 8.0;
const KNOB_SIZE: f32 = 14.0;

const BLACK: Color = Color {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HudAction {
    SetPercent(u8),
    ToggleMute,
    HoverChanged(bool),
    DragChanged(bool),
}

pub struct HudState {
    pub monitor_name: String,
    pub serial_badge: String,
    pub volume: VolumeState,
    pub controllable: bool,
    pub status_hint: String,
    pub hovered: bool,
    pub dragging: bool,
    pub force_light: bool,
    drag_origin_volume: Option<VolumeState>,
    pub on_action: Option<Arc<dyn Fn(HudAction) + Send + Sync>>,
}

impl Default for HudState {
    fn default() -> Self {
        Self {
            monitor_name: "DELL S2725QC".into(),
            serial_badge: "DP-1".into(),
            volume: VolumeState::from_hardware(44, 100),
            controllable: true,
            status_hint: String::new(),
            hovered: false,
            dragging: false,
            force_light: false,
            drag_origin_volume: None,
            on_action: None,
        }
    }
}

impl HudState {
    pub fn with_action(on_action: impl Fn(HudAction) + Send + Sync + 'static) -> Self {
        Self {
            on_action: Some(Arc::new(on_action)),
            ..Self::default()
        }
    }

    fn emit(&self, action: HudAction) {
        if let Some(cb) = &self.on_action {
            cb(action);
        }
    }
}

pub type SceneEntry = (&'static str, fn(&mut HudState));

pub const SCENES: &[SceneEntry] = &[
    ("default", |s| {
        s.monitor_name = "DELL S2725QC".into();
        s.serial_badge = "DP-1".into();
        s.volume = VolumeState::from_hardware(44, 100);
        s.controllable = true;
        s.hovered = false;
        s.force_light = false;
    }),
    ("synced", |s| {
        s.monitor_name = "DELL S2725QC".into();
        s.serial_badge = "2 synced".into();
        s.volume = VolumeState::from_hardware(62, 100);
        s.controllable = true;
        s.hovered = false;
        s.force_light = false;
    }),
    ("muted", |s| {
        s.volume = VolumeState::from_hardware(44, 100);
        s.volume.toggle_mute();
        s.controllable = true;
    }),
    ("low", |s| {
        s.volume = VolumeState::from_hardware(12, 100);
        s.controllable = true;
    }),
    ("full", |s| {
        s.volume = VolumeState::from_hardware(100, 100);
        s.controllable = true;
    }),
    ("hovered", |s| {
        s.volume = VolumeState::from_hardware(68, 100);
        s.controllable = true;
        s.hovered = true;
    }),
    ("light", |s| {
        s.volume = VolumeState::from_hardware(62, 100);
        s.controllable = true;
        s.force_light = true;
    }),
    ("no-display", |s| {
        s.monitor_name = "MacBook Pro Speakers".into();
        s.serial_badge.clear();
        s.controllable = false;
        s.status_hint = "Using macOS native volume".into();
    }),
];

struct SpeakerPaths {
    cone: Path,
    muted_x: Path,
    wave1: Path,
    wave2: Path,
    wave3: Path,
}

fn speaker_paths() -> &'static SpeakerPaths {
    static PATHS: OnceLock<SpeakerPaths> = OnceLock::new();
    PATHS.get_or_init(|| SpeakerPaths {
        cone: Path::from_svg(
            "M 3.0 8.5 H 6.6 L 10.8 4.6 V 17.4 L 6.6 13.5 H 3.0 A 1.0 1.0 0 0 1 2.0 12.5 V 9.5 A 1.0 1.0 0 0 1 3.0 8.5 Z",
        ),
        muted_x: Path::from_svg("M 14.2 8.2 L 19.6 13.6 M 19.6 8.2 L 14.2 13.6"),
        wave1: Path::from_svg("M 13.8 8.3 A 3.8 3.8 0 0 1 13.8 13.7"),
        wave2: Path::from_svg("M 16.2 6.1 A 6.8 6.8 0 0 1 16.2 15.9"),
        wave3: Path::from_svg("M 18.6 3.9 A 9.8 9.8 0 0 1 18.6 18.1"),
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SpeakerGlyph {
    Native,
    Muted,
    Waves(u8),
}

fn speaker_glyph(controllable: bool, percent: u8, muted: bool) -> SpeakerGlyph {
    if !controllable {
        SpeakerGlyph::Native
    } else if muted || percent == 0 {
        SpeakerGlyph::Muted
    } else if percent >= 67 {
        SpeakerGlyph::Waves(3)
    } else if percent >= 34 {
        SpeakerGlyph::Waves(2)
    } else {
        SpeakerGlyph::Waves(1)
    }
}

fn speaker_shape(glyph: SpeakerGlyph, ink: Color, muted_accent: Color) -> Shape {
    let paths = speaker_paths();
    let cone_color = match glyph {
        SpeakerGlyph::Native => ink.alpha(0.55),
        _ => ink.alpha(0.90),
    };
    let mut shape = Shape::new().fill_path(&paths.cone, cone_color);

    match glyph {
        SpeakerGlyph::Muted => {
            shape = shape.stroke_path(&paths.muted_x, 1.8, LineCap::Round, muted_accent);
        }
        SpeakerGlyph::Native => {
            let dim = cone_color.alpha(0.24);
            shape = shape
                .stroke_path(&paths.wave1, 1.65, LineCap::Round, cone_color)
                .stroke_path(&paths.wave2, 1.65, LineCap::Round, cone_color)
                .stroke_path(&paths.wave3, 1.65, LineCap::Round, dim);
        }
        SpeakerGlyph::Waves(level) => {
            let dim = cone_color.alpha(0.24);
            shape = shape
                .stroke_path(&paths.wave1, 1.65, LineCap::Round, cone_color)
                .stroke_path(
                    &paths.wave2,
                    1.65,
                    LineCap::Round,
                    if level >= 2 { cone_color } else { dim },
                )
                .stroke_path(
                    &paths.wave3,
                    1.65,
                    LineCap::Round,
                    if level >= 3 { cone_color } else { dim },
                );
        }
    }
    shape
}

fn drag_x_to_percent(x: f32) -> u8 {
    let frac = (x / TRACK_W).clamp(0.0, 1.0);
    (frac * 100.0).round() as u8
}

fn on_slider_drag(s: &mut HudState, drag: &mut Drag, tx: &mut Tx) {
    if !s.controllable {
        return;
    }
    tx.instant();
    if drag.cancelled() {
        s.dragging = false;
        s.emit(HudAction::DragChanged(false));
        if let Some(origin) = s.drag_origin_volume.take() {
            let orig_pct = origin.effective_percent();
            s.volume = origin;
            s.emit(HudAction::SetPercent(orig_pct));
        }
        return;
    }
    match drag.phase {
        Phase::Down => {
            s.drag_origin_volume = Some(s.volume);
            s.dragging = true;
            s.emit(HudAction::DragChanged(true));
            let pct = drag_x_to_percent(drag.x);
            if s.volume.set_percent(pct) {
                s.emit(HudAction::SetPercent(pct));
            }
        }
        Phase::Move => {
            let pct = drag_x_to_percent(drag.x);
            if s.volume.set_percent(pct) {
                s.emit(HudAction::SetPercent(pct));
            }
        }
        Phase::Up => {
            s.drag_origin_volume = None;
            s.dragging = false;
            s.emit(HudAction::DragChanged(false));
        }
    }
}

fn on_mute_press(s: &mut HudState, _: &mut Tx) {
    if !s.controllable {
        return;
    }
    s.volume.toggle_mute();
    s.emit(HudAction::ToggleMute);
}

fn on_card_hover(s: &mut HudState, hovered: bool, _: &mut Tx) {
    if s.hovered != hovered {
        s.hovered = hovered;
        s.emit(HudAction::HoverChanged(hovered));
    }
}

pub fn hud_view(s: &HudState, cx: &mut Cx<HudState>) -> El {
    let dark = if s.force_light {
        false
    } else {
        cx.system_dark()
    };
    let ink = if dark { Color::WHITE } else { BLACK };
    let frost = if dark {
        rune::color::hex("#1c1c1e").unwrap_or(BLACK).alpha(0.60)
    } else {
        Color::WHITE.alpha(0.68)
    };
    let muted_accent = if dark {
        oklch(0.70, 0.17, 25.0)
    } else {
        oklch(0.56, 0.19, 25.0)
    };

    let pct = s.volume.effective_percent();
    let muted = s.volume.is_muted();
    let active_tactile = s.hovered || s.dragging;

    let glyph = speaker_glyph(s.controllable, pct, muted);
    let speaker_icon = memo("speaker-icon", (dark, glyph), move || {
        canvas(speaker_shape(glyph, ink, muted_accent))
            .size(22.0, 22.0)
            .a11y_hidden()
    });

    let mut mute_button = row()
        .key("mute-btn")
        .role("button")
        .label(if muted {
            "Unmute monitor"
        } else {
            "Mute monitor"
        })
        .focusable(s.controllable)
        .size(MUTE_BTN_SIZE, MUTE_BTN_SIZE)
        .center()
        .radius(12.0)
        .continuous_corners()
        .fill(ink.alpha(if muted && s.controllable { 0.12 } else { 0.07 }))
        .motion(motion::SNAPPY)
        .child(speaker_icon);
    if s.controllable {
        mute_button = mute_button
            .hover_fill(ink.alpha(0.15))
            .press_fill(ink.alpha(0.22))
            .on_press(on_mute_press);
    }

    let title_row = {
        let mut left = row().key("monitor-id").gap(6.0).center_y().shrink();
        left = left.child(
            text(s.monitor_name.clone())
                .key("monitor-name")
                .font(TextStyle::new(13.0, 620.0))
                .color(ink.alpha(0.90))
                .truncate(),
        );
        if !s.serial_badge.is_empty() {
            left = left.child(
                row()
                    .key("serial-badge")
                    .px(5.0)
                    .h(16.0)
                    .center()
                    .radius(5.0)
                    .fill(ink.alpha(0.08))
                    .child(
                        text(s.serial_badge.clone())
                            .font(TextStyle::new(10.0, 540.0))
                            .color(ink.alpha(0.58)),
                    ),
            );
        }

        let readout_label = if !s.controllable {
            "Native".to_owned()
        } else if muted {
            "Muted".to_owned()
        } else {
            format!("{pct}%")
        };
        let readout_color = if muted && s.controllable {
            muted_accent
        } else {
            ink.alpha(0.72)
        };

        row()
            .key("header-row")
            .w(TRACK_W)
            .justify_between()
            .center_y()
            .gap(8.0)
            .child(left)
            .child(
                text(readout_label)
                    .key("volume-readout")
                    .font(TextStyle::new(12.5, 620.0))
                    .color(readout_color)
                    .align(Align::End),
            )
    };

    let bottom_control = if s.controllable {
        let fill_w = (pct as f32 / 100.0) * TRACK_W;
        let fill_color = if muted {
            ink.alpha(0.24)
        } else if dark {
            Color::WHITE.alpha(0.92)
        } else {
            BLACK.alpha(0.84)
        };
        let track_bg = ink.alpha(if dark { 0.16 } else { 0.12 });
        let knob_x = (fill_w - KNOB_SIZE * 0.5).clamp(0.0, TRACK_W - KNOB_SIZE);

        el().key("volume-slider")
            .role("slider")
            .label("Monitor volume")
            .focusable(true)
            .size(TRACK_W, 24.0)
            .on_drag(on_slider_drag)
            .child(
                el().key("track")
                    .absolute(0.0, (24.0 - TRACK_H) * 0.5)
                    .size(TRACK_W, TRACK_H)
                    .radius(TRACK_H * 0.5)
                    .clip_rounded(TRACK_H * 0.5)
                    .fill(track_bg)
                    .border(0.5, ink.alpha(0.08))
                    .child(
                        el().key("track-fill")
                            .absolute(0.0, 0.0)
                            .size(fill_w.max(0.0), TRACK_H)
                            .radius(TRACK_H * 0.5)
                            .fill(fill_color)
                            .motion(motion::SNAPPY),
                    ),
            )
            .child(
                el().key("slider-knob")
                    .absolute(knob_x, (24.0 - KNOB_SIZE) * 0.5)
                    .size(KNOB_SIZE, KNOB_SIZE)
                    .radius(KNOB_SIZE * 0.5)
                    .fill(Color::WHITE)
                    .opacity(if active_tactile { 1.0 } else { 0.0 })
                    .shadow(1.0, 3.0, BLACK.alpha(0.32))
                    .border(0.5, BLACK.alpha(0.10))
                    .motion(motion::SNAPPY)
                    .a11y_hidden(),
            )
    } else {
        row()
            .key("status-hint-row")
            .w(TRACK_W)
            .h(24.0)
            .center_y()
            .child(
                text(if s.status_hint.is_empty() {
                    "No DDC/CI monitor selected".to_owned()
                } else {
                    s.status_hint.clone()
                })
                .key("status-hint")
                .font(TextStyle::new(11.5, 480.0))
                .color(ink.alpha(0.56)),
            )
    };

    let content = row()
        .key("hud-content")
        .w_full()
        .h_full()
        .px(CARD_PAD_X)
        .gap(ROW_GAP)
        .center_y()
        .child(mute_button)
        .child(
            col()
                .key("right-col")
                .w(TRACK_W)
                .gap(4.0)
                .justify_center()
                .child(title_row)
                .child(bottom_control),
        );

    let frosted = el()
        .key("frost")
        .w_full()
        .h_full()
        .radius(CARD_RADIUS)
        .continuous_corners()
        .clip_rounded(CARD_RADIUS)
        .fill(frost)
        .border(1.0, ink.alpha(if dark { 0.15 } else { 0.10 }))
        .child(content);

    let card = el()
        .key("hud-card")
        .hit()
        .absolute(SHADOW_MARGIN, SHADOW_MARGIN)
        .size(CARD_W, CARD_H)
        .radius(CARD_RADIUS)
        .continuous_corners()
        .box_shadow(Shadow::core_animation(0.0, 0.5, 1.5, BLACK.alpha(0.28)))
        .box_shadow(Shadow::core_animation(0.0, 10.0, 22.0, BLACK.alpha(0.32)))
        .system_material(SystemMaterial::Glass)
        .on_hover_change(on_card_hover)
        .child(frosted);

    el().key("hud-root").w_full().h_full().child(card)
}
