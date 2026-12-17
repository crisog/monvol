//! Application controller coordinating displays, audio routing, HUD visibility, and tray updates.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use rune::{AppHandle, DisplayTarget, NativeDisplayId, OverlayHandle};

use crate::hud::HudState;
use crate::macos::audio::{self, AudioOutput};
use crate::macos::ddc::{DdcWorker, DisplayInfo};
use crate::macos::media_keys::{self, MediaKeyStatus};
use crate::prefs::{Prefs, default_prefs_path};
use crate::protocol::{
    DEFAULT_STEP, VolumeState, resolve_target_buses, should_intercept_media_keys,
};
use crate::tray::{AudioOutputMenuItem, TrayHandle, TrayModel};

const HUD_IDLE_HIDE_DELAY: Duration = Duration::from_millis(1650);
const HUD_FADE_IN: Duration = Duration::from_millis(140);
const HUD_FADE_OUT: Duration = Duration::from_millis(200);

struct DisplayEntry {
    info: DisplayInfo,
    volume: VolumeState,
}

struct VisibilityState {
    visible: bool,
    hovered: bool,
    dragging: bool,
    last_activity: Instant,
    shutdown: bool,
}

struct HudSnapshot {
    monitor_name: String,
    serial_badge: String,
    volume: VolumeState,
    controllable: bool,
    status_hint: String,
    display_target: DisplayTarget,
}

struct State {
    displays: BTreeMap<u32, DisplayEntry>,
    audio_outputs: Vec<AudioOutput>,
    active_output_buses: Vec<u32>,
    prefs: Prefs,
    media_key_status: MediaKeyStatus,
    duplicate_names: bool,
}

impl State {
    fn all_ddc_buses(&self) -> Vec<u32> {
        self.displays.keys().copied().collect()
    }

    fn target_buses(&self, allow_fallback: bool) -> Vec<u32> {
        let all = self.all_ddc_buses();
        resolve_target_buses(
            self.prefs.sync_all_monitors,
            &all,
            &self.active_output_buses,
            allow_fallback,
        )
    }

    fn leader_bus(&self, targets: &[u32]) -> Option<u32> {
        self.active_output_buses
            .iter()
            .copied()
            .find(|b| targets.contains(b))
            .or_else(|| targets.first().copied())
    }

    /// Mutates the leader display and converges every follower bus in lockstep.
    fn mutate_targets(
        &mut self,
        allow_fallback: bool,
        mutate_leader: impl FnOnce(&mut VolumeState) -> bool,
    ) -> (Vec<u32>, Vec<(u32, u16)>) {
        let targets = self.target_buses(allow_fallback);
        let mut writes = Vec::with_capacity(targets.len());

        if let Some(leader_bus) = self.leader_bus(&targets)
            && let Some((leader_vol, leader_changed)) =
                self.displays.get_mut(&leader_bus).map(|entry| {
                    let changed = mutate_leader(&mut entry.volume);
                    (entry.volume, changed)
                })
        {
            if leader_changed {
                writes.push((leader_bus, leader_vol.target_vcp_value()));
            }
            for &bus in &targets {
                if bus == leader_bus {
                    continue;
                }
                if let Some(entry) = self.displays.get_mut(&bus) {
                    let synced = entry.volume.sync_from(leader_vol);
                    if synced || leader_changed {
                        writes.push((bus, entry.volume.target_vcp_value()));
                    }
                }
            }
        }

        (targets, writes)
    }

    fn hud_snapshot(&self, targets: &[u32]) -> HudSnapshot {
        if let Some(leader_bus) = self.leader_bus(targets)
            && let Some(entry) = self.displays.get(&leader_bus)
        {
            let synced_multi = targets.len() > 1;
            let all_same_name = synced_multi
                && targets.iter().all(|b| {
                    self.displays
                        .get(b)
                        .is_some_and(|e| e.info.name == entry.info.name)
                });
            let monitor_name = if synced_multi && !all_same_name {
                "All Monitors".to_owned()
            } else {
                entry.info.name.clone()
            };
            let serial_badge = if synced_multi {
                format!("{} synced", targets.len())
            } else if self.duplicate_names {
                entry.info.serial.clone()
            } else {
                String::new()
            };
            let display_target = if synced_multi {
                DisplayTarget::UnderPointer
            } else if let Some(cg_id) = entry.info.cg_display_id {
                DisplayTarget::Native(NativeDisplayId::MacOS(cg_id))
            } else {
                DisplayTarget::Primary
            };

            return HudSnapshot {
                monitor_name,
                serial_badge,
                volume: entry.volume,
                controllable: true,
                status_hint: String::new(),
                display_target,
            };
        }

        let default_name = self
            .audio_outputs
            .iter()
            .find(|o| o.is_default)
            .map(|o| o.name.clone())
            .unwrap_or_else(|| "System Audio".into());

        HudSnapshot {
            monitor_name: default_name,
            serial_badge: String::new(),
            volume: VolumeState::from_hardware(0, 100),
            controllable: false,
            status_hint: "Using macOS native volume".into(),
            display_target: DisplayTarget::UnderPointer,
        }
    }

    fn tray_model(&self) -> TrayModel {
        let targets = self.target_buses(false);
        let (header, tooltip, muted) = if let Some(leader_bus) = self.leader_bus(&targets)
            && let Some(entry) = self.displays.get(&leader_bus)
        {
            let pct = entry.volume.effective_percent();
            let is_muted = entry.volume.is_muted();
            let badge = if targets.len() > 1 {
                format!(" ({} synced)", targets.len())
            } else if self.duplicate_names && !entry.info.serial.is_empty() {
                format!(" ({})", entry.info.serial)
            } else {
                String::new()
            };
            let level = if is_muted {
                "Muted".to_owned()
            } else {
                format!("{pct}%")
            };
            let hdr = format!("{}{} · {}", entry.info.name, badge, level);
            let tip = format!("MonVol — {hdr}");
            (hdr, tip, is_muted)
        } else {
            let def = self
                .audio_outputs
                .iter()
                .find(|o| o.is_default)
                .map(|o| o.name.as_str())
                .unwrap_or("No DDC monitor");
            (
                format!("{def} (macOS native volume)"),
                format!("MonVol — {def} (native volume)"),
                false,
            )
        };

        let audio_outputs = self
            .audio_outputs
            .iter()
            .map(|out| {
                let mut label = out.name.clone();
                if out.ddc_buses.len() == 1
                    && let Some(entry) = self.displays.get(&out.ddc_buses[0])
                    && self.duplicate_names
                    && !entry.info.serial.is_empty()
                {
                    label = format!("{} ({})", out.name, entry.info.serial);
                } else if out.ddc_buses.len() > 1 {
                    label = format!("{} ({} displays)", out.name, out.ddc_buses.len());
                }
                AudioOutputMenuItem {
                    device_id: out.id,
                    label,
                    is_default: out.is_default,
                }
            })
            .collect();

        TrayModel {
            header,
            tooltip,
            muted,
            show_overlay_on_keys: self.prefs.show_overlay_on_keys,
            sync_all_monitors: self.prefs.sync_all_monitors,
            exclude_from_capture: self.prefs.exclude_from_capture,
            media_key_status: self.media_key_status,
            audio_outputs,
        }
    }
}

pub struct Controller {
    state: Mutex<State>,
    visibility: Arc<(Mutex<VisibilityState>, Condvar)>,
    should_intercept: Arc<AtomicBool>,
    ddc_worker: DdcWorker,
    hud: OverlayHandle<HudState>,
    tray: TrayHandle,
    app_handle: AppHandle<HudState>,
}

impl Controller {
    pub fn new(
        saved_prefs: Prefs,
        hud: OverlayHandle<HudState>,
        app_handle: AppHandle<HudState>,
        ddc_worker: DdcWorker,
    ) -> Arc<Self> {
        let visibility = Arc::new((
            Mutex::new(VisibilityState {
                visible: false,
                hovered: false,
                dragging: false,
                last_activity: Instant::now(),
                shutdown: false,
            }),
            Condvar::new(),
        ));

        spawn_auto_hide_thread(Arc::clone(&visibility), hud.clone());

        Arc::new(Self {
            state: Mutex::new(State {
                displays: BTreeMap::new(),
                audio_outputs: Vec::new(),
                active_output_buses: Vec::new(),
                prefs: saved_prefs,
                media_key_status: if media_keys::is_accessibility_trusted() {
                    MediaKeyStatus::Active
                } else {
                    MediaKeyStatus::NeedsAccessibility
                },
                duplicate_names: false,
            }),
            visibility,
            should_intercept: Arc::new(AtomicBool::new(false)),
            ddc_worker,
            hud,
            tray: TrayHandle::empty(),
            app_handle,
        })
    }

    pub fn should_intercept_flag(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.should_intercept)
    }

    pub fn tray(&self) -> &TrayHandle {
        &self.tray
    }

    pub fn request_refresh(&self, immediate: bool, show_hud: bool) {
        self.ddc_worker.request_refresh(immediate, show_hud);
    }

    /// Applies freshly probed DDC display state from the serialized `DdcWorker` thread.
    pub fn apply_discovered_displays(
        &self,
        discovered: Vec<DisplayInfo>,
        show_hud_requested: bool,
    ) {
        let outputs = audio::list_audio_outputs();

        let (intercept, snapshot, tray_model, show_hud, retired_displays) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let mut next_displays = BTreeMap::new();
            for info in discovered {
                let volume = if let Some(prev) = st.displays.get(&info.bus_index) {
                    match info.initial_volume {
                        Some(hw) if hw.current != prev.volume.target_vcp_value() => {
                            VolumeState::from_hardware(hw.current, hw.max)
                        }
                        _ => prev.volume,
                    }
                } else {
                    match info.initial_volume {
                        Some(hw) => VolumeState::from_hardware(hw.current, hw.max),
                        None => VolumeState::from_hardware(50, 100),
                    }
                };
                next_displays.insert(info.bus_index, DisplayEntry { info, volume });
            }

            let mut name_counts: BTreeMap<&str, usize> = BTreeMap::new();
            for entry in next_displays.values() {
                *name_counts.entry(entry.info.name.as_str()).or_insert(0) += 1;
            }
            st.duplicate_names = name_counts.values().any(|&c| c > 1);
            let retired = std::mem::replace(&mut st.displays, next_displays);
            st.audio_outputs = outputs;

            let default_out = st.audio_outputs.iter().find(|o| o.is_default);
            let mapped_buses: Vec<u32> = default_out
                .map(|o| {
                    o.ddc_buses
                        .iter()
                        .copied()
                        .filter(|bus| st.displays.contains_key(bus))
                        .collect()
                })
                .unwrap_or_default();
            let has_ca_vol = default_out.is_none_or(|o| o.has_coreaudio_volume);
            let intercept = should_intercept_media_keys(has_ca_vol, &mapped_buses);
            st.active_output_buses = if intercept { mapped_buses } else { Vec::new() };

            let targets = st.target_buses(false);
            let snap = st.hud_snapshot(&targets);
            let tray = st.tray_model();
            let show = show_hud_requested && st.prefs.show_overlay_on_keys;
            (intercept, snap, tray, show, retired)
        };
        drop(retired_displays);

        self.should_intercept.store(intercept, Ordering::Release);
        self.apply_hud_snapshot(snapshot, show_hud);
        self.tray.apply(&tray_model);
    }

    pub fn adjust_step(&self, delta_up: bool, allow_fallback: bool) {
        self.apply_volume_op(allow_fallback, true, |v| {
            if delta_up {
                v.step_up(DEFAULT_STEP)
            } else {
                v.step_down(DEFAULT_STEP)
            }
        });
    }

    pub fn toggle_mute(&self, allow_fallback: bool) {
        self.apply_volume_op(allow_fallback, true, VolumeState::toggle_mute);
    }

    pub fn set_percent_from_hud(&self, percent: u8) {
        // HUD already updated its own slider state optimistically on drag; only push DDC + tray.
        self.apply_volume_op(true, false, |v| v.set_percent(percent));
        self.touch_visibility(true);
    }

    fn apply_volume_op(
        &self,
        allow_fallback: bool,
        push_hud: bool,
        mutate_leader: impl FnOnce(&mut VolumeState) -> bool,
    ) {
        let (writes, snap, show_overlay, tray_model) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let (targets, writes) = st.mutate_targets(allow_fallback, mutate_leader);
            let snap = push_hud.then(|| st.hud_snapshot(&targets));
            let tray = st.tray_model();
            (writes, snap, st.prefs.show_overlay_on_keys, tray)
        };

        for (bus_idx, raw) in writes {
            self.ddc_worker.enqueue_volume(bus_idx, raw);
        }
        if let Some(snap) = snap {
            self.apply_hud_snapshot(snap, show_overlay || self.is_hud_visible());
        }
        self.tray.apply(&tray_model);
    }

    pub fn show_hud(&self) {
        let snap = {
            let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let targets = st.target_buses(false);
            st.hud_snapshot(&targets)
        };
        self.apply_hud_snapshot(snap, true);
    }

    pub fn toggle_sync_all(&self) {
        let (writes, snap, show_overlay, tray_model, prefs) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.prefs.sync_all_monitors = !st.prefs.sync_all_monitors;
            let targets = st.target_buses(false);
            let mut writes = Vec::new();
            if st.prefs.sync_all_monitors
                && targets.len() > 1
                && let Some(leader_bus) = st.leader_bus(&targets)
                && let Some(leader_vol) = st.displays.get(&leader_bus).map(|e| e.volume)
            {
                for &bus in &targets {
                    if bus == leader_bus {
                        continue;
                    }
                    if let Some(entry) = st.displays.get_mut(&bus)
                        && entry.volume.sync_from(leader_vol)
                    {
                        writes.push((bus, entry.volume.target_vcp_value()));
                    }
                }
            }
            let snap = st.hud_snapshot(&targets);
            let tray = st.tray_model();
            (writes, snap, st.prefs.show_overlay_on_keys, tray, st.prefs)
        };

        save_prefs_unlocked(prefs);
        for (bus_idx, raw) in writes {
            self.ddc_worker.enqueue_volume(bus_idx, raw);
        }
        self.apply_hud_snapshot(snap, show_overlay || self.is_hud_visible());
        self.tray.apply(&tray_model);
    }

    pub fn toggle_overlay_on_keys(&self) {
        let (enabled, snap, tray_model, prefs) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.prefs.show_overlay_on_keys = !st.prefs.show_overlay_on_keys;
            let targets = st.target_buses(false);
            let snap = st.hud_snapshot(&targets);
            let tray = st.tray_model();
            (st.prefs.show_overlay_on_keys, snap, tray, st.prefs)
        };

        save_prefs_unlocked(prefs);
        if enabled {
            self.apply_hud_snapshot(snap, true);
        } else {
            self.hide_hud_now();
        }
        self.tray.apply(&tray_model);
    }

    pub fn toggle_capture_exclusion(&self) {
        let (exclude, tray_model, prefs) = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.prefs.exclude_from_capture = !st.prefs.exclude_from_capture;
            let tray = st.tray_model();
            (st.prefs.exclude_from_capture, tray, st.prefs)
        };

        save_prefs_unlocked(prefs);
        self.hud.set_exclude_from_capture(exclude);
        self.tray.apply(&tray_model);
    }

    pub fn set_media_key_status(&self, status: MediaKeyStatus) {
        let tray_model = {
            let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
            st.media_key_status = status;
            st.tray_model()
        };
        self.tray.apply(&tray_model);
    }

    pub fn select_audio_output(&self, device_id: u32) {
        if let Err(status) = audio::set_default_audio_output(device_id) {
            eprintln!("monvol: failed to switch audio output to {device_id} (status={status})");
            return;
        }
        self.ddc_worker.request_refresh(true, true);
    }

    pub fn set_hover(&self, hovered: bool) {
        let (lock, cv) = &*self.visibility;
        let mut vis = lock.lock().unwrap_or_else(|e| e.into_inner());
        vis.hovered = hovered;
        vis.last_activity = Instant::now();
        cv.notify_one();
    }

    pub fn set_dragging(&self, dragging: bool) {
        let (lock, cv) = &*self.visibility;
        let mut vis = lock.lock().unwrap_or_else(|e| e.into_inner());
        vis.dragging = dragging;
        vis.last_activity = Instant::now();
        cv.notify_one();
    }

    pub fn quit(&self) {
        {
            let (lock, cv) = &*self.visibility;
            let mut vis = lock.lock().unwrap_or_else(|e| e.into_inner());
            vis.shutdown = true;
            cv.notify_one();
        }
        self.ddc_worker.shutdown();
        self.app_handle.quit();
    }

    fn is_hud_visible(&self) -> bool {
        let (lock, _) = &*self.visibility;
        lock.lock().unwrap_or_else(|e| e.into_inner()).visible
    }

    fn hide_hud_now(&self) {
        let was_visible = {
            let (lock, cv) = &*self.visibility;
            let mut vis = lock.lock().unwrap_or_else(|e| e.into_inner());
            let prev = vis.visible;
            vis.visible = false;
            cv.notify_one();
            prev
        };
        if was_visible {
            self.hud.fade_out(HUD_FADE_OUT);
        }
    }

    fn touch_visibility(&self, show_if_hidden: bool) {
        let should_fade_in = {
            let (lock, cv) = &*self.visibility;
            let mut vis = lock.lock().unwrap_or_else(|e| e.into_inner());
            vis.last_activity = Instant::now();
            let was_hidden = !vis.visible;
            if show_if_hidden && was_hidden {
                vis.visible = true;
            }
            cv.notify_one();
            show_if_hidden && was_hidden
        };
        if should_fade_in {
            self.hud.fade_in(HUD_FADE_IN);
        }
    }

    fn apply_hud_snapshot(&self, snap: HudSnapshot, show: bool) {
        self.hud.set_display(snap.display_target);
        self.hud.update(move |s, _| {
            s.monitor_name = snap.monitor_name;
            s.serial_badge = snap.serial_badge;
            s.volume = snap.volume;
            s.controllable = snap.controllable;
            s.status_hint = snap.status_hint;
        });
        if show {
            self.touch_visibility(true);
        }
    }
}

fn save_prefs_unlocked(prefs: Prefs) {
    if let Some(path) = default_prefs_path()
        && let Err(err) = prefs.save_to(&path)
    {
        eprintln!("monvol: failed to save prefs to {}: {err}", path.display());
    }
}

fn spawn_auto_hide_thread(
    visibility: Arc<(Mutex<VisibilityState>, Condvar)>,
    hud: OverlayHandle<HudState>,
) {
    thread::Builder::new()
        .name("monvol-hud-autohide".into())
        .spawn(move || {
            let (lock, cv) = &*visibility;
            let mut guard = lock.lock().unwrap_or_else(|e| e.into_inner());
            loop {
                if guard.shutdown {
                    return;
                }
                if !guard.visible || guard.hovered || guard.dragging {
                    guard = cv.wait(guard).unwrap_or_else(|e| e.into_inner());
                    continue;
                }
                let elapsed = guard.last_activity.elapsed();
                if elapsed >= HUD_IDLE_HIDE_DELAY {
                    guard.visible = false;
                    drop(guard);
                    hud.fade_out(HUD_FADE_OUT);
                    guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                } else {
                    let remaining = HUD_IDLE_HIDE_DELAY - elapsed;
                    let (g, _) = cv
                        .wait_timeout(guard, remaining)
                        .unwrap_or_else(|e| e.into_inner());
                    guard = g;
                }
            }
        })
        .expect("failed to spawn HUD auto-hide thread");
}
