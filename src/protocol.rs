//! Pure DDC/CI framing, bus-index parsing, and volume/mute state machine.
//!
//! Kept OS-independent so all protocol math and state transitions are deterministic and directly
//! testable without touching display hardware.

pub const DDC_CHIP_ADDR: u32 = 0x37;
pub const DDC_HOST_ADDR: u32 = 0x51;
pub const VCP_AUDIO_VOLUME: u8 = 0x62;

pub const DEFAULT_STEP: u8 = 6;
pub const DEFAULT_UNMUTE_VOLUME: u8 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VcpReply {
    pub vcp: u8,
    pub current: u16,
    pub max: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecodeError {
    TooShort,
    BadHeader,
    UnsupportedOrError(u8),
    VcpMismatch { expected: u8, got: u8 },
    BadChecksum { expected: u8, got: u8 },
}

/// Encodes a DDC/CI `Get VCP Feature` (`0x01`) request payload (excluding chip/host address bytes).
pub fn encode_get_vcp(vcp: u8) -> [u8; 4] {
    let mut req = [0x82, 0x01, vcp, 0];
    req[3] = ((DDC_CHIP_ADDR as u8) << 1) ^ (DDC_HOST_ADDR as u8) ^ req[0] ^ req[1] ^ req[2];
    req
}

/// Encodes a DDC/CI `Set VCP Feature` (`0x03`) request payload (excluding chip/host address bytes).
pub fn encode_set_vcp(vcp: u8, value: u16) -> [u8; 6] {
    let hi = (value >> 8) as u8;
    let lo = (value & 0xFF) as u8;
    let mut req = [0x84, 0x03, vcp, hi, lo, 0];
    req[5] = ((DDC_CHIP_ADDR as u8) << 1)
        ^ (DDC_HOST_ADDR as u8)
        ^ req[0]
        ^ req[1]
        ^ req[2]
        ^ req[3]
        ^ req[4];
    req
}

/// Validates and decodes a DDC/CI `Get VCP Feature Reply` (`0x02`) frame.
pub fn decode_vcp_reply(raw: &[u8], expected_vcp: u8) -> Result<VcpReply, DecodeError> {
    if raw.len() < 11 {
        return Err(DecodeError::TooShort);
    }
    if raw[0] != 0x6E || raw[1] != 0x88 || raw[2] != 0x02 {
        return Err(DecodeError::BadHeader);
    }
    if raw[3] != 0x00 {
        return Err(DecodeError::UnsupportedOrError(raw[3]));
    }
    if raw[4] != expected_vcp {
        return Err(DecodeError::VcpMismatch {
            expected: expected_vcp,
            got: raw[4],
        });
    }
    let mut expected_chk = 0x50u8;
    for &b in &raw[..10] {
        expected_chk ^= b;
    }
    if raw[10] != expected_chk {
        return Err(DecodeError::BadChecksum {
            expected: expected_chk,
            got: raw[10],
        });
    }
    let max = u16::from_be_bytes([raw[6], raw[7]]);
    let current = u16::from_be_bytes([raw[8], raw[9]]);
    Ok(VcpReply {
        vcp: raw[4],
        current,
        max,
    })
}

/// Converts a raw VCP reading `(current, max)` into a clamped `0..=100` percentage.
pub fn vcp_to_percent(current: u16, max: u16) -> u8 {
    if max == 0 {
        return 0;
    }
    let clamped = current.min(max) as u32;
    let pct = (clamped * 100 + (max as u32 / 2)) / (max as u32);
    pct.min(100) as u8
}

/// Converts a `0..=100` percentage into a raw VCP value scaled to `0..=max`.
pub fn percent_to_vcp(percent: u8, max: u16) -> u16 {
    if max == 0 {
        return 0;
    }
    let pct = percent.min(100) as u32;
    let raw = (pct * (max as u32) + 50) / 100;
    raw.min(max as u32) as u16
}

/// Extracts the external display bus index from names like:
/// - `dispext0:dcpav-service-epic:0` -> `Some(0)`
/// - `dispext1,t604x` -> `Some(1)`
/// - `DCPAVAudioDriver(iop-dcpext1-nub)` -> `Some(1)`
///
/// Returns `None` for built-in panels (`disp0,t604x`) or unrelated strings.
pub fn parse_external_bus_index(name: &str) -> Option<u32> {
    for prefix in ["dispext", "dcpext"] {
        if let Some(pos) = name.find(prefix) {
            let digits: String = name[pos + prefix.len()..]
                .chars()
                .take_while(|c| c.is_ascii_digit())
                .collect();
            if !digits.is_empty() {
                return digits.parse::<u32>().ok();
            }
        }
    }
    None
}

/// Software-managed volume and mute state backed by VCP `0x62`.
///
/// Mute writes `0` to `VCP 0x62` while retaining `saved_volume`, avoiding inverted/flaky `VCP 0x8D`
/// firmware behavior across Dell monitors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VolumeState {
    volume: u8,
    muted: bool,
    saved_volume: u8,
    max_vcp: u16,
}

impl VolumeState {
    pub fn from_hardware(current_vcp: u16, max_vcp: u16) -> Self {
        let max_vcp = if max_vcp == 0 { 100 } else { max_vcp };
        let pct = vcp_to_percent(current_vcp, max_vcp);
        Self {
            volume: pct,
            muted: pct == 0,
            saved_volume: if pct > 0 { pct } else { DEFAULT_UNMUTE_VOLUME },
            max_vcp,
        }
    }

    pub fn effective_percent(self) -> u8 {
        if self.muted { 0 } else { self.volume }
    }

    pub fn is_muted(self) -> bool {
        self.muted
    }

    pub fn target_vcp_value(self) -> u16 {
        percent_to_vcp(self.effective_percent(), self.max_vcp)
    }

    pub fn step_up(&mut self, step: u8) -> bool {
        let before = (self.effective_percent(), self.muted);
        let base = if self.muted { 0 } else { self.volume };
        let next = base.saturating_add(step).min(100);
        self.volume = next;
        self.muted = next == 0;
        if next > 0 {
            self.saved_volume = next;
        }
        before != (self.effective_percent(), self.muted)
    }

    pub fn step_down(&mut self, step: u8) -> bool {
        let before = (self.effective_percent(), self.muted);
        if self.muted {
            return false;
        }
        let next = self.volume.saturating_sub(step);
        if next == 0 {
            if self.volume > 0 {
                self.saved_volume = self.volume;
            }
            self.volume = 0;
            self.muted = true;
        } else {
            self.volume = next;
            self.saved_volume = next;
            self.muted = false;
        }
        before != (self.effective_percent(), self.muted)
    }

    pub fn toggle_mute(&mut self) -> bool {
        if self.muted {
            let restore = if self.saved_volume > 0 {
                self.saved_volume
            } else {
                DEFAULT_UNMUTE_VOLUME
            };
            self.volume = restore.min(100);
            self.muted = false;
        } else {
            if self.volume > 0 {
                self.saved_volume = self.volume;
            }
            self.muted = true;
        }
        true
    }

    pub fn set_percent(&mut self, percent: u8) -> bool {
        let clamped = percent.min(100);
        let before = (self.effective_percent(), self.muted);
        if clamped == 0 {
            if !self.muted && self.volume > 0 {
                self.saved_volume = self.volume;
            }
            self.volume = 0;
            self.muted = true;
        } else {
            self.volume = clamped;
            self.saved_volume = clamped;
            self.muted = false;
        }
        before != (self.effective_percent(), self.muted)
    }
    pub fn sync_from(&mut self, leader: VolumeState) -> bool {
        let before = (self.effective_percent(), self.muted);
        self.volume = leader.volume;
        self.muted = leader.muted;
        self.saved_volume = leader.saved_volume;
        before != (self.effective_percent(), self.muted)
    }
}

/// Decides whether macOS hardware volume keys should be intercepted by MonVol.
///
/// Only intercepts when the active default audio output has no native CoreAudio volume control
/// and maps to at least one live DDC/CI external display bus (directly or via Multi-Output).
pub fn should_intercept_media_keys(has_coreaudio_volume: bool, mapped_ddc_buses: &[u32]) -> bool {
    !has_coreaudio_volume && !mapped_ddc_buses.is_empty()
}

/// Resolves which DDC/CI display buses should receive a volume/mute update.
pub fn resolve_target_buses(
    sync_all: bool,
    all_ddc_buses: &[u32],
    active_output_buses: &[u32],
    allow_fallback: bool,
) -> Vec<u32> {
    if all_ddc_buses.is_empty() {
        return Vec::new();
    }
    if sync_all {
        if !active_output_buses.is_empty() || allow_fallback {
            return all_ddc_buses.to_vec();
        }
        return Vec::new();
    }
    let active: Vec<u32> = active_output_buses
        .iter()
        .copied()
        .filter(|b| all_ddc_buses.contains(b))
        .collect();
    if !active.is_empty() {
        active
    } else if allow_fallback {
        vec![all_ddc_buses[0]]
    } else {
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_get_and_set_vcp_frames_with_valid_checksums() {
        // 0x6E ^ 0x51 ^ 0x82 ^ 0x01 ^ 0x62 = 0xDE
        assert_eq!(encode_get_vcp(VCP_AUDIO_VOLUME), [0x82, 0x01, 0x62, 0xDE]);
        // 0x6E ^ 0x51 ^ 0x84 ^ 0x03 ^ 0x62 ^ 0x00 ^ 0x2D = 0xF7
        assert_eq!(
            encode_set_vcp(VCP_AUDIO_VOLUME, 45),
            [0x84, 0x03, 0x62, 0x00, 0x2D, 0xF7]
        );
    }

    #[test]
    fn decodes_real_dell_s2725qc_vcp_reply_and_rejects_corrupted_frames() {
        let real_frame = [
            0x6E, 0x88, 0x02, 0x00, 0x62, 0x00, 0x00, 0x64, 0x00, 0x2C, 0x9E,
        ];
        assert_eq!(
            decode_vcp_reply(&real_frame, VCP_AUDIO_VOLUME),
            Ok(VcpReply {
                vcp: 0x62,
                current: 44,
                max: 100
            })
        );

        assert_eq!(
            decode_vcp_reply(&real_frame[..10], VCP_AUDIO_VOLUME),
            Err(DecodeError::TooShort)
        );

        let mut bad_chk = real_frame;
        bad_chk[10] ^= 0x01;
        assert_eq!(
            decode_vcp_reply(&bad_chk, VCP_AUDIO_VOLUME),
            Err(DecodeError::BadChecksum {
                expected: 0x9E,
                got: 0x9F
            })
        );

        let mut unsupported = real_frame;
        unsupported[3] = 0x01;
        assert_eq!(
            decode_vcp_reply(&unsupported, VCP_AUDIO_VOLUME),
            Err(DecodeError::UnsupportedOrError(0x01))
        );

        const VCP_BRIGHTNESS: u8 = 0x10;
        assert_eq!(
            decode_vcp_reply(&real_frame, VCP_BRIGHTNESS),
            Err(DecodeError::VcpMismatch {
                expected: 0x10,
                got: 0x62
            })
        );
    }

    #[test]
    fn percent_and_vcp_scaling_handles_non_100_max_and_zero_max() {
        assert_eq!(vcp_to_percent(0, 0), 0);
        assert_eq!(percent_to_vcp(50, 0), 0);
        assert_eq!(vcp_to_percent(25, 50), 50);
        assert_eq!(percent_to_vcp(50, 50), 25);
        assert_eq!(vcp_to_percent(150, 100), 100);
        assert_eq!(percent_to_vcp(120, 100), 100);
    }

    #[test]
    fn volume_state_clamps_steps_and_preserves_pre_mute_level() {
        let mut s = VolumeState::from_hardware(44, 100);
        assert!(!s.is_muted());
        assert_eq!(s.effective_percent(), 44);

        // Mute saves 44 and targets 0.
        assert!(s.toggle_mute());
        assert!(s.is_muted());
        assert_eq!(s.effective_percent(), 0);
        assert_eq!(s.target_vcp_value(), 0);

        // Unmute restores 44.
        assert!(s.toggle_mute());
        assert!(!s.is_muted());
        assert_eq!(s.effective_percent(), 44);
        assert_eq!(s.target_vcp_value(), 44);

        // Step up from muted unmutes cleanly to step value.
        s.toggle_mute();
        assert!(s.step_up(6));
        assert!(!s.is_muted());
        assert_eq!(s.effective_percent(), 6);

        // Step down past 0 enters muted without underflow and preserves prior positive volume.
        assert!(s.step_down(10));
        assert!(s.is_muted());
        assert_eq!(s.effective_percent(), 0);
        assert!(!s.step_down(6));

        // Unmuting from initial 0 restores safe default instead of staying at 0.
        let mut zero = VolumeState::from_hardware(0, 100);
        assert!(zero.is_muted());
        zero.toggle_mute();
        assert!(!zero.is_muted());
        assert_eq!(zero.effective_percent(), DEFAULT_UNMUTE_VOLUME);

        // Clamps at 100.
        assert!(zero.set_percent(98));
        assert!(zero.step_up(6));
        assert_eq!(zero.effective_percent(), 100);
        assert!(!zero.step_up(6));
    }

    #[test]
    fn parses_external_display_bus_indices_and_ignores_builtin() {
        assert_eq!(
            parse_external_bus_index("dispext0:dcpav-service-epic:0"),
            Some(0)
        );
        assert_eq!(parse_external_bus_index("dispext1,t604x"), Some(1));
        assert_eq!(
            parse_external_bus_index("DCPAVAudioDriver(iop-dcpext1-nub)"),
            Some(1)
        );
        assert_eq!(
            parse_external_bus_index("dispext12:dcpav-service-epic:0"),
            Some(12)
        );
        assert_eq!(parse_external_bus_index("disp0,t604x"), None);
        assert_eq!(parse_external_bus_index("BuiltInSpeakerDevice"), None);
    }

    #[test]
    fn only_intercepts_media_keys_for_non_coreaudio_mapped_displays() {
        assert!(should_intercept_media_keys(false, &[0]));
        assert!(should_intercept_media_keys(false, &[0, 1]));
        assert!(!should_intercept_media_keys(true, &[0]));
        assert!(!should_intercept_media_keys(false, &[]));
        assert!(!should_intercept_media_keys(true, &[]));
    }

    #[test]
    fn resolves_target_buses_for_lockstep_sync_and_single_monitor_modes() {
        let all = [0, 1];
        // Lockstep sync with active DDC output targets all connected DDC displays.
        assert_eq!(resolve_target_buses(true, &all, &[0], false), vec![0, 1]);
        // Lockstep sync with non-DDC output (e.g., MacBook Speakers) stays passive on media keys,
        // but falls back to all monitors on explicit hotkeys/HUD actions.
        assert_eq!(
            resolve_target_buses(true, &all, &[], false),
            Vec::<u32>::new()
        );
        assert_eq!(resolve_target_buses(true, &all, &[], true), vec![0, 1]);
        // Single-monitor mode targets only the active output's bus(es), including Multi-Output.
        assert_eq!(resolve_target_buses(false, &all, &[1], false), vec![1]);
        assert_eq!(
            resolve_target_buses(false, &all, &[0, 1], false),
            vec![0, 1]
        );
        assert_eq!(resolve_target_buses(false, &all, &[], true), vec![0]);
        assert_eq!(
            resolve_target_buses(false, &all, &[], false),
            Vec::<u32>::new()
        );
    }

    #[test]
    fn sync_from_converges_diverged_monitor_even_at_boundary() {
        let mut leader = VolumeState::from_hardware(100, 100);
        let mut follower = VolumeState::from_hardware(44, 100);
        // Leader is already clamped at 100, so step_up returns false, but sync_from still detects
        // follower divergence and pulls follower up to 100.
        assert!(!leader.step_up(6));
        assert!(follower.sync_from(leader));
        assert_eq!(follower.effective_percent(), 100);
        assert_eq!(follower.target_vcp_value(), 100);
        // Second sync is a no-op.
        assert!(!follower.sync_from(leader));

        // Muting leader mutes follower and preserves the same restore target.
        leader.toggle_mute();
        assert!(follower.sync_from(leader));
        assert!(follower.is_muted());
        assert_eq!(follower.target_vcp_value(), 0);
    }
}
