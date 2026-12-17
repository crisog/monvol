//! Menu bar tray presentation, cached template speaker icons, and menu builder.

use std::sync::{Mutex, OnceLock};

use rune::{Shortcut, Tray, TrayEvent, TrayIcon, TrayItem, TraySpec};

use crate::macos::media_keys::MediaKeyStatus;

#[derive(Clone, Debug)]
pub struct AudioOutputMenuItem {
    pub device_id: u32,
    pub label: String,
    pub is_default: bool,
}

#[derive(Clone, Debug)]
pub struct TrayModel {
    pub header: String,
    pub tooltip: String,
    pub muted: bool,
    pub show_overlay_on_keys: bool,
    pub sync_all_monitors: bool,
    pub exclude_from_capture: bool,
    pub media_key_status: MediaKeyStatus,
    pub audio_outputs: Vec<AudioOutputMenuItem>,
}

struct TraySlot {
    tray: Option<Tray>,
    last_muted: Option<bool>,
}

/// Thread-safe handle around Rune's `Tray` that avoids redundant icon updates and caches template
/// RGBA rasters for the process lifetime.
pub struct TrayHandle {
    slot: Mutex<TraySlot>,
}

impl TrayHandle {
    pub fn empty() -> Self {
        Self {
            slot: Mutex::new(TraySlot {
                tray: None,
                last_muted: None,
            }),
        }
    }

    pub fn install(&self, on_event: impl Fn(TrayEvent) + Send + Sync + 'static) {
        let spec = TraySpec::new("dev.monvol.tray", "MonVol", cached_tray_icon(false))
            .tooltip("MonVol — Monitor Volume")
            .menu_on_primary_click(true)
            .menu(vec![TrayItem::action("show-hud", "Show Volume HUD")]);

        match Tray::new(spec, on_event) {
            Ok(tray) => {
                let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
                guard.tray = Some(tray);
                guard.last_muted = Some(false);
            }
            Err(err) => {
                eprintln!("monvol: menu bar tray unavailable: {err}");
            }
        }
    }

    pub fn apply(&self, model: &TrayModel) {
        let items = build_menu(model);
        let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
        let icon_changed = guard.last_muted != Some(model.muted);
        if let Some(tray) = guard.tray.as_ref() {
            tray.set_menu(items);
            tray.set_tooltip(&model.tooltip);
            if icon_changed {
                let _ = tray.set_icon(cached_tray_icon(model.muted));
                guard.last_muted = Some(model.muted);
            }
        }
    }

    pub fn clear(&self) {
        let retired = {
            let mut guard = self.slot.lock().unwrap_or_else(|e| e.into_inner());
            guard.last_muted = None;
            guard.tray.take()
        };
        drop(retired);
    }
}

fn with_shortcut(item: TrayItem, accel: &str) -> TrayItem {
    match accel.parse::<Shortcut>() {
        Ok(sc) => item.key_equivalent(sc),
        Err(_) => item,
    }
}

fn build_menu(m: &TrayModel) -> Vec<TrayItem> {
    let mut items = vec![
        TrayItem::action("header", &m.header).enabled(false),
        TrayItem::Separator,
        with_shortcut(
            TrayItem::action("show-hud", "Show Volume HUD"),
            "alt+shift+v",
        ),
        with_shortcut(TrayItem::action("vol-up", "Volume Up"), "alt+up"),
        with_shortcut(TrayItem::action("vol-down", "Volume Down"), "alt+down"),
        with_shortcut(TrayItem::action("mute", "Toggle Mute"), "alt+m"),
        TrayItem::Separator,
        TrayItem::check(
            "overlay-on-keys",
            "Show Overlay on Volume Keys",
            m.show_overlay_on_keys,
        ),
        TrayItem::check(
            "sync-all",
            "Sync All External Monitors",
            m.sync_all_monitors,
        ),
    ];

    if !m.audio_outputs.is_empty() {
        let output_items: Vec<TrayItem> = m
            .audio_outputs
            .iter()
            .map(|o| TrayItem::check(format!("out:{}", o.device_id), &o.label, o.is_default))
            .collect();
        items.push(TrayItem::submenu("Audio Output", output_items));
    }

    items.push(TrayItem::check(
        "capture-exclude",
        "Hide HUD in Screen Recordings",
        m.exclude_from_capture,
    ));

    match m.media_key_status {
        MediaKeyStatus::Active => {
            items.push(TrayItem::action("a11y", "Media Keys (F10–F12): Active").enabled(false));
        }
        MediaKeyStatus::NeedsAccessibility => {
            items.push(TrayItem::action(
                "open-a11y",
                "Enable F10–F12 Media Keys (Accessibility)…",
            ));
        }
    }

    items.push(TrayItem::Separator);
    items.push(TrayItem::action("refresh", "Refresh Monitors"));
    items.push(TrayItem::action("quit", "Quit MonVol"));
    items
}

fn cached_tray_icon(muted: bool) -> TrayIcon {
    static ACTIVE_ICON: OnceLock<TrayIcon> = OnceLock::new();
    static MUTED_ICON: OnceLock<TrayIcon> = OnceLock::new();
    if muted {
        MUTED_ICON.get_or_init(|| rasterize_tray_icon(true)).clone()
    } else {
        ACTIVE_ICON
            .get_or_init(|| rasterize_tray_icon(false))
            .clone()
    }
}

/// Renders a 44×44 (2× retina for 22 pt) macOS menu bar template speaker icon.
fn rasterize_tray_icon(muted: bool) -> TrayIcon {
    const SIZE: u32 = 44;
    let mut pixels = vec![0u8; (SIZE * SIZE * 4) as usize];

    for (idx, px) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let x = (idx as u32) % SIZE;
        let y = (idx as u32) / SIZE;
        let fx = x as f32 + 0.5;
        let fy = y as f32 + 0.5;
        let mut alpha = 0.0f32;

        if (7.0..=15.0).contains(&fx) && (16.5..=27.5).contains(&fy) {
            alpha = 1.0;
        }
        if (15.0..=23.0).contains(&fx) {
            let t = (fx - 15.0) / 8.0;
            let half_h = 5.5 + t * 6.5;
            let dy = (fy - 22.0).abs();
            alpha = alpha.max((half_h + 0.6 - dy).clamp(0.0, 1.0));
        }

        if muted {
            let dx = fx - 32.0;
            let dy = fy - 22.0;
            if dx.abs() <= 5.5 && dy.abs() <= 5.5 {
                let d1 = (dx - dy).abs() * std::f32::consts::FRAC_1_SQRT_2;
                let d2 = (dx + dy).abs() * std::f32::consts::FRAC_1_SQRT_2;
                alpha = alpha.max((1.7 - d1.min(d2)).clamp(0.0, 1.0));
            }
        } else {
            let dx = fx - 22.0;
            let dy = fy - 22.0;
            if dx > 2.0 && dy.abs() <= dx * 1.15 {
                let r = (dx * dx + dy * dy).sqrt();
                for ring_r in [7.0f32, 12.2f32] {
                    alpha = alpha.max((1.5 - (r - ring_r).abs()).clamp(0.0, 1.0));
                }
            }
        }

        let a = (alpha * 255.0).round() as u8;
        px.copy_from_slice(&[240, 240, 240, a]);
    }

    TrayIcon::rgba(SIZE, SIZE, pixels).template(true)
}
