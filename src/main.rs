//! MonVol — Native macOS Liquid Glass volume HUD for external DisplayPort/HDMI monitors via DDC/CI.

#[cfg(target_os = "macos")]
mod controller;
mod hud;
#[cfg(target_os = "macos")]
mod macos;
mod prefs;
mod protocol;
#[cfg(target_os = "macos")]
mod tray;

#[cfg(target_os = "macos")]
use std::sync::{Arc, OnceLock};

use hud::{HUD_WINDOW_SIZE, HudState, SCENES, hud_view};
use rune::{App, AppSpec};

#[cfg(target_os = "macos")]
use {
    controller::Controller,
    hud::HudAction,
    macos::{
        audio,
        ddc::{self, DdcWorker},
        media_keys::{self, MediaKeyEvent},
    },
    prefs::{Prefs, default_prefs_path},
    rune::{
        Align, DisplayTarget, KeyPolicy, OverlayInput, OverlayLevel, OverlayOptions,
        OverlayPlacement, OverlaySpec, ScreenEdge, TrayEvent,
    },
};

#[cfg(target_os = "macos")]
const HUD_BOTTOM_MARGIN: f32 = 52.0;

fn is_headless_invocation() -> bool {
    std::env::args().skip(1).any(|a| {
        matches!(
            a.as_str(),
            "--snap"
                | "--tree"
                | "--script"
                | "--list-scenes"
                | "--list-windows"
                | "--trace"
                | "--strip"
                | "--video"
                | "--html"
                | "--desktop"
                | "--scene"
        )
    })
}

fn main() {
    if is_headless_invocation() {
        App::new(AppSpec::<HudState> {
            scenes: SCENES,
            ..AppSpec::new("MonVol", HUD_WINDOW_SIZE, HudState::default, hud_view)
        })
        .run();
        return;
    }

    #[cfg(target_os = "macos")]
    {
        if std::env::args().skip(1).any(|a| a == "--probe") {
            run_probe_cli();
            return;
        }
        run_macos_app();
    }

    #[cfg(not(target_os = "macos"))]
    {
        eprintln!(
            "monvol live mode supports macOS (Apple Silicon DDC/CI); build with --features tooling for headless preview."
        );
    }
}

#[cfg(target_os = "macos")]
fn run_probe_cli() {
    let displays = ddc::discover_displays();
    let outputs = audio::list_audio_outputs();
    println!(
        "accessibility_trusted={}",
        media_keys::is_accessibility_trusted()
    );
    println!("displays ({}):", displays.len());
    for d in &displays {
        match d.initial_volume {
            Some(v) => println!(
                "  dispext{} name={:?} serial={:?} cg_id={:?} volume={}/{}",
                d.bus_index, d.name, d.serial, d.cg_display_id, v.current, v.max
            ),
            None => println!(
                "  dispext{} name={:?} serial={:?} cg_id={:?} volume=unreadable",
                d.bus_index, d.name, d.serial, d.cg_display_id
            ),
        }
    }
    println!("audio_outputs ({}):", outputs.len());
    for o in &outputs {
        println!(
            "  id={} default={} coreaudio_vol={} ddc_buses={:?} name={:?} uid={:?}",
            o.id, o.is_default, o.has_coreaudio_volume, o.ddc_buses, o.name, o.uid
        );
    }
}

#[cfg(target_os = "macos")]
static CONTROLLER: OnceLock<Arc<Controller>> = OnceLock::new();

#[cfg(target_os = "macos")]
fn on_hotkey_up(_: &mut HudState, _: &mut rune::Tx) {
    if let Some(c) = CONTROLLER.get() {
        c.adjust_step(true, true);
    }
}

#[cfg(target_os = "macos")]
fn on_hotkey_down(_: &mut HudState, _: &mut rune::Tx) {
    if let Some(c) = CONTROLLER.get() {
        c.adjust_step(false, true);
    }
}

#[cfg(target_os = "macos")]
fn on_hotkey_mute(_: &mut HudState, _: &mut rune::Tx) {
    if let Some(c) = CONTROLLER.get() {
        c.toggle_mute(true);
    }
}

#[cfg(target_os = "macos")]
fn on_hotkey_show(_: &mut HudState, _: &mut rune::Tx) {
    if let Some(c) = CONTROLLER.get() {
        c.show_hud();
    }
}

#[cfg(target_os = "macos")]
fn run_macos_app() {
    let saved_prefs = default_prefs_path()
        .map(|p| Prefs::load_from(&p))
        .unwrap_or_default();

    let mut app = App::new(AppSpec::<HudState> {
        scenes: SCENES,
        ..AppSpec::new("MonVol", HUD_WINDOW_SIZE, HudState::default, hud_view)
    })
    .windowless()
    .accessory()
    .keep_running()
    .global_shortcut("alt+up", on_hotkey_up)
    .global_shortcut("alt+down", on_hotkey_down)
    .global_shortcut("alt+m", on_hotkey_mute)
    .global_shortcut("alt+shift+v", on_hotkey_show);

    let initial_hud = HudState::with_action(|action| {
        let Some(ctrl) = CONTROLLER.get() else { return };
        match action {
            HudAction::SetPercent(p) => ctrl.set_percent_from_hud(p),
            HudAction::ToggleMute => ctrl.toggle_mute(true),
            HudAction::HoverChanged(h) => ctrl.set_hover(h),
            HudAction::DragChanged(d) => ctrl.set_dragging(d),
        }
    });

    let overlay_options = OverlayOptions {
        display: DisplayTarget::Primary,
        placement: Some(OverlayPlacement::Edge {
            edge: ScreenEdge::Bottom,
            margin: HUD_BOTTOM_MARGIN,
            align: Align::Center,
            inset: 0.0,
        }),
        level: OverlayLevel::AboveStatus,
        input: OverlayInput::Regions,
        keys: KeyPolicy::None,
        prewarm: false,
        exclude_from_capture: saved_prefs.exclude_from_capture,
        ..Default::default()
    };

    let hud = app.overlay(
        OverlaySpec::new("MonVol HUD", HUD_WINDOW_SIZE, hud_view)
            .options(overlay_options)
            .srgb_blend(true)
            .release_gpu_when_hidden(),
        initial_hud,
    );

    let ddc_worker = DdcWorker::spawn(|displays, show_hud| {
        if let Some(ctrl) = CONTROLLER.get() {
            ctrl.apply_discovered_displays(displays, show_hud);
        }
    });

    let controller = Controller::new(saved_prefs, hud, app.handle(), ddc_worker);
    let _ = CONTROLLER.set(Arc::clone(&controller));

    let tray_ctrl = Arc::clone(&controller);
    controller.tray().install(move |event| match event {
        TrayEvent::Activate { .. } => tray_ctrl.show_hud(),
        TrayEvent::Menu(id) => match id.as_str() {
            "show-hud" => tray_ctrl.show_hud(),
            "vol-up" => tray_ctrl.adjust_step(true, true),
            "vol-down" => tray_ctrl.adjust_step(false, true),
            "mute" => tray_ctrl.toggle_mute(true),
            "overlay-on-keys" => tray_ctrl.toggle_overlay_on_keys(),
            "sync-all" => tray_ctrl.toggle_sync_all(),
            "capture-exclude" => tray_ctrl.toggle_capture_exclusion(),
            "open-a11y" => media_keys::open_accessibility_settings(),
            "refresh" => tray_ctrl.request_refresh(true, false),
            "quit" => tray_ctrl.quit(),
            other => {
                if let Some(id_str) = other.strip_prefix("out:")
                    && let Ok(dev_id) = id_str.parse::<u32>()
                {
                    tray_ctrl.select_audio_output(dev_id);
                }
            }
        },
        _ => {}
    });

    controller.request_refresh(true, true);

    let watch_ctrl = Arc::clone(&controller);
    audio::watch_audio_changes(move || {
        watch_ctrl.request_refresh(false, false);
    });

    let no_prompt = std::env::args().skip(1).any(|a| a == "--no-prompt");
    if !no_prompt && !media_keys::is_accessibility_trusted() {
        let _ = media_keys::request_accessibility_prompt();
    }

    let key_ctrl = Arc::clone(&controller);
    let status_ctrl = Arc::clone(&controller);
    media_keys::spawn_media_key_tap(
        controller.should_intercept_flag(),
        move |ev| match ev {
            MediaKeyEvent::VolumeUp => key_ctrl.adjust_step(true, false),
            MediaKeyEvent::VolumeDown => key_ctrl.adjust_step(false, false),
            MediaKeyEvent::Mute => key_ctrl.toggle_mute(false),
        },
        move |status| status_ctrl.set_media_key_status(status),
    );

    app.run();
    controller.tray().clear();
}
