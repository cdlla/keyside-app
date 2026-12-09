//! What the bar's speaker and microphone toggles show (spec section 5.7), and the state behind them: which leg is
//! current, whether a microphone change is on its way, and which faults still need handling. Pure; the GTK
//! wiring is `ui::viewer::audio`.

use kvmd_client::janus::{AvFeatures, AvRequest};
use kvmd_client::session::{LegId, SessionEvent, SessionStatus};
use kvmd_client::stream::StreamKind;

use crate::audio::PipelineFault;
use crate::ui::icons;

/// What the toggles are drawn from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioUi {
    /// Play sound is on for this session (the profile's setting, until a sound fault turns it off).
    pub play_audio: bool,
    /// The current leg is WebRTC and delivers frames.
    pub webrtc_live: bool,
    /// What the device has, from the current leg's offer.
    pub features: Option<AvFeatures>,
    /// What the current leg asked for and carries.
    pub sent: AvRequest,
    /// The sound is muted (per window, kept across legs).
    pub muted: bool,
    /// The permission prompt is open, or a microphone change is on its way.
    pub mic_busy: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ButtonLook {
    Hidden,
    Disabled { tooltip: &'static str },
    Toggle { active: bool, icon: &'static str, tooltip: &'static str },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AudioButtons {
    pub speaker: ButtonLook,
    pub mic: ButtonLook,
}

pub const NO_SOUND: &str = "This PiKVM sends no sound";
pub const MUTE: &str = "Mute sound";
pub const UNMUTE: &str = "Unmute sound";
pub const MIC_STARTING: &str = "Starting the microphone…";
pub const MIC_SEND: &str = "Send the microphone to the PiKVM";
pub const MIC_STOP: &str = "Stop sending the microphone";

/// The toggles' looks for `s` (the spec 5.7 table).
pub fn audio_buttons(s: &AudioUi) -> AudioButtons {
    if !s.webrtc_live {
        return AudioButtons { speaker: ButtonLook::Hidden, mic: ButtonLook::Hidden };
    }
    let speaker = match s.features {
        _ if !s.play_audio => ButtonLook::Hidden,
        Some(f) if !f.audio => ButtonLook::Disabled { tooltip: NO_SOUND },
        // Sound is off for this leg (after a fault, or waiting for the offer): nothing to mute.
        _ if !s.sent.audio => ButtonLook::Hidden,
        _ => ButtonLook::Toggle {
            active: s.muted,
            icon: if s.muted { icons::SPEAKER_MUTED } else { icons::SPEAKER },
            tooltip: if s.muted { UNMUTE } else { MUTE },
        },
    };
    let mic = match s.features {
        Some(f) if f.mic => {
            if s.mic_busy {
                ButtonLook::Disabled { tooltip: MIC_STARTING }
            } else {
                ButtonLook::Toggle {
                    active: s.sent.mic,
                    icon: icons::MIC,
                    tooltip: if s.sent.mic { MIC_STOP } else { MIC_SEND },
                }
            }
        }
        _ => ButtonLook::Hidden,
    };
    AudioButtons { speaker, mic }
}

/// What the viewer does about a pipeline fault.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FaultAction {
    /// Already handled (the same failure reported a second time), or about something already off.
    Ignore,
    /// Today's video handling: log it and ask for a keyframe.
    Video(String),
    /// Turn sound off for this session, mute the pipeline (not the button's state), and say "Couldn't play sound".
    SoundOff(String),
    /// Turn the microphone off and say "Couldn't use the microphone".
    MicOff(String),
}

/// The viewer's audio state across session events, toggles and faults.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AudioState {
    pub ui: AudioUi,
    /// The current leg (from the latest `StreamStarting`).
    pub leg: Option<LegId>,
    /// A `set_mic` was sent and the leg restart it causes hasn't started yet.
    mic_restart: bool,
    /// The microphone is on, or asked for: what a microphone fault would turn off.
    mic_on: bool,
    /// The leg the permission prompt was opened on, while it is open.
    asking: Option<LegId>,
    /// The current leg was asked for the microphone but its offer can't carry it (no audio section). Hidden for
    /// this leg; the viewer also turns the session's mic flag off (`on_event` returns true), so no later restart
    /// asks the device for it again.
    mic_unusable: bool,
    /// A Play sound click retried sound after a fault, and no click retried since. A sound fault while this is
    /// set means retrying doesn't help: the next click turns sound off instead.
    click_retried: bool,
    /// A sound fault came after the last click retry.
    faulted_after_retry: bool,
}

impl AudioState {
    /// A fresh state for a new session: nothing live, the given sound setting and mute.
    pub fn new(play_audio: bool, muted: bool) -> AudioState {
        AudioState { ui: AudioUi { play_audio, muted, ..AudioUi::default() }, ..AudioState::default() }
    }

    pub fn buttons(&self) -> AudioButtons {
        let mut b = audio_buttons(&self.ui);
        if self.mic_unusable {
            b.mic = ButtonLook::Hidden;
        }
        b
    }

    /// Follows a session event (spec 5.7, preflight A17). True when the session must be told `set_mic(false)`
    /// (then `mic_sent(false)`): the microphone was asked for but this leg's offer can't carry it.
    pub fn on_event(&mut self, ev: &SessionEvent) -> bool {
        let ui = &mut self.ui;
        match ev {
            SessionEvent::StreamStarting { kind, leg, mic } => {
                ui.webrtc_live = false;
                ui.sent = AvRequest::default();
                self.leg = Some(*leg);
                self.mic_unusable = false;
                // The session says whether this leg asks for the microphone: every restart path (a reset, a
                // retry, a reconnect, a stream switch, a `set_audio` or `set_mic` restart) follows it, so a leg
                // that starts with the mic off never looks like one that can't carry it.
                self.mic_on = *mic && *kind == StreamKind::WebRtc;
                if self.mic_restart && *kind == StreamKind::WebRtc {
                    // The restart our `set_mic` asked for: still busy until its offer.
                    self.mic_restart = false;
                } else {
                    self.mic_restart = false;
                    ui.mic_busy = false;
                }
            }
            SessionEvent::StreamActive(StreamKind::WebRtc) => ui.webrtc_live = true,
            SessionEvent::StreamActive(_) | SessionEvent::StreamFailed { .. } => {
                ui.webrtc_live = false;
                ui.mic_busy = false;
                self.mic_restart = false;
                // A retry or another kind starts with the microphone off.
                self.mic_on = false;
            }
            SessionEvent::WebRtcOffer { leg, features, sent, .. } if self.leg == Some(*leg) => {
                ui.features = Some(*features);
                ui.sent = *sent;
                ui.mic_busy = false;
                self.mic_restart = false;
                self.mic_unusable = self.mic_on && !sent.mic;
                self.mic_on = sent.mic;
                return self.mic_unusable;
            }
            SessionEvent::Status(status) if !matches!(status, SessionStatus::Live | SessionStatus::NoSignal) => {
                ui.webrtc_live = false;
            }
            _ => {}
        }
        false
    }

    /// System → Reconnect: if a sound fault turned sound off for this session while the profile still wants it
    /// (`wanted`), sound is back on. True when the session must be told `set_audio(true)`.
    pub fn rearm_sound(&mut self, wanted: bool) -> bool {
        if wanted && !self.ui.play_audio {
            self.ui.play_audio = true;
            return true;
        }
        false
    }

    /// Play sound was clicked in the menu, asking for `on` (the item was checked when `on` is false). True when the
    /// click is a retry instead: the item is checked because the profile still wants sound (`wanted`), but a sound
    /// fault turned it off for this session. Then sound comes back as on Reconnect (`rearm_sound`) and the
    /// profile is left alone. Only once per fault streak: when sound failed again after a retry click, the click
    /// unchecks the item and saves `play_audio = false`, so a machine that can't play sound can turn it off.
    pub fn play_audio_click_retries(&mut self, on: bool, wanted: bool) -> bool {
        if !on && wanted && !self.ui.play_audio && !(self.click_retried && self.faulted_after_retry) {
            self.click_retried = true;
            self.faulted_after_retry = false;
            return true;
        }
        self.click_retried = false;
        self.faulted_after_retry = false;
        false
    }

    /// Play sound was turned on or off in the menu.
    pub fn set_play_audio(&mut self, on: bool) {
        self.ui.play_audio = on;
    }

    pub fn set_muted(&mut self, on: bool) {
        self.ui.muted = on;
    }

    /// The viewer sent `set_mic(on)`: busy until the restarted leg's offer (or a failure, or another leg start).
    pub fn mic_sent(&mut self, on: bool) {
        self.ui.mic_busy = true;
        self.mic_restart = true;
        self.mic_on = on;
        self.asking = None;
    }

    /// The permission prompt opened on the current leg.
    pub fn mic_asking(&mut self) {
        self.ui.mic_busy = true;
        self.asking = self.leg;
    }

    /// The permission prompt answered. True when the microphone should start now: granted, and the leg it was
    /// asked on is still the current, live one. Otherwise the button is no longer busy because of the prompt.
    pub fn mic_answer(&mut self, granted: bool) -> bool {
        let asked_on = self.asking.take();
        if granted && asked_on.is_some() && asked_on == self.leg && self.ui.webrtc_live {
            return true;
        }
        if asked_on.is_some() && !self.mic_restart {
            self.ui.mic_busy = false;
        }
        false
    }

    /// Decides what to do about `f`. A sound or microphone failure can be reported twice (by the branch and by
    /// the bus): only the first turns it off and asks for a dialog.
    pub fn fault(&mut self, f: &PipelineFault) -> FaultAction {
        match f {
            PipelineFault::Video(t) => FaultAction::Video(t.clone()),
            PipelineFault::AudioOut(t) if self.ui.play_audio => {
                self.ui.play_audio = false;
                self.faulted_after_retry = self.click_retried;
                FaultAction::SoundOff(t.clone())
            }
            PipelineFault::Mic(t) if self.mic_on => {
                self.mic_on = false;
                FaultAction::MicOff(t.clone())
            }
            PipelineFault::AudioOut(_) | PipelineFault::Mic(_) => FaultAction::Ignore,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn live() -> AudioUi {
        AudioUi {
            play_audio: true,
            webrtc_live: true,
            features: Some(AvFeatures { audio: true, mic: true }),
            sent: AvRequest { audio: true, mic: false },
            muted: false,
            mic_busy: false,
        }
    }

    fn toggle(active: bool, icon: &'static str, tooltip: &'static str) -> ButtonLook {
        ButtonLook::Toggle { active, icon, tooltip }
    }

    #[test]
    fn nothing_shows_without_webrtc() {
        let s = AudioUi { webrtc_live: false, mic_busy: true, ..live() };
        assert_eq!(audio_buttons(&s), AudioButtons { speaker: ButtonLook::Hidden, mic: ButtonLook::Hidden });
        assert_eq!(audio_buttons(&AudioUi::default()).speaker, ButtonLook::Hidden);
    }

    #[test]
    fn speaker_hidden_when_sound_off() {
        let s = AudioUi { play_audio: false, sent: AvRequest::default(), ..live() };
        let b = audio_buttons(&s);
        assert_eq!(b.speaker, ButtonLook::Hidden);
        assert_eq!(b.mic, toggle(false, icons::MIC, MIC_SEND), "the mic follows its own rows");
    }

    #[test]
    fn speaker_hidden_when_not_sent() {
        let s = AudioUi { sent: AvRequest { audio: false, mic: false }, ..live() };
        assert_eq!(audio_buttons(&s).speaker, ButtonLook::Hidden);
    }

    #[test]
    fn speaker_insensitive_without_device_audio() {
        let s =
            AudioUi { features: Some(AvFeatures { audio: false, mic: false }), sent: AvRequest::default(), ..live() };
        let b = audio_buttons(&s);
        assert_eq!(b.speaker, ButtonLook::Disabled { tooltip: "This PiKVM sends no sound" });
        assert_eq!(b.mic, ButtonLook::Hidden);
    }

    #[test]
    fn speaker_toggles_mute() {
        let muted = audio_buttons(&AudioUi { muted: true, ..live() });
        assert_eq!(muted.speaker, toggle(true, icons::SPEAKER_MUTED, "Unmute sound"));
        let unmuted = audio_buttons(&live());
        assert_eq!(unmuted.speaker, toggle(false, icons::SPEAKER, "Mute sound"));
    }

    #[test]
    fn mic_hidden_without_feature() {
        assert_eq!(audio_buttons(&AudioUi { features: None, ..live() }).mic, ButtonLook::Hidden);
        let no_mic = AudioUi { features: Some(AvFeatures { audio: true, mic: false }), ..live() };
        assert_eq!(audio_buttons(&no_mic).mic, ButtonLook::Hidden);
    }

    #[test]
    fn mic_busy_is_insensitive() {
        let b = audio_buttons(&AudioUi { mic_busy: true, ..live() });
        assert_eq!(b.mic, ButtonLook::Disabled { tooltip: "Starting the microphone…" });
    }

    #[test]
    fn mic_active_follows_the_leg() {
        let on = audio_buttons(&AudioUi { sent: AvRequest { audio: true, mic: true }, ..live() });
        assert_eq!(on.mic, toggle(true, icons::MIC, "Stop sending the microphone"));
        let off = audio_buttons(&live());
        assert_eq!(off.mic, toggle(false, icons::MIC, "Send the microphone to the PiKVM"));
    }

    /// Leg `n` of `kind` starts, asking for the microphone when `mic` is set.
    fn starting(kind: StreamKind, n: u64, mic: bool) -> SessionEvent {
        SessionEvent::StreamStarting { kind, leg: LegId::for_test(n), mic }
    }

    fn offer(n: u64, mic: bool) -> SessionEvent {
        SessionEvent::WebRtcOffer {
            leg: LegId::for_test(n),
            sdp: String::new(),
            stun: None,
            features: AvFeatures { audio: true, mic: true },
            sent: AvRequest { audio: true, mic },
        }
    }

    /// A state with WebRTC leg `n` live, sound on, the microphone `mic`.
    fn live_state(n: u64, mic: bool) -> AudioState {
        let mut s = AudioState::new(true, false);
        s.on_event(&starting(StreamKind::WebRtc, n, mic));
        s.on_event(&offer(n, mic));
        s.on_event(&SessionEvent::StreamActive(StreamKind::WebRtc));
        s
    }

    #[test]
    fn events_follow_the_leg() {
        let mut s = live_state(1, false);
        assert!(s.ui.webrtc_live);
        assert_eq!(s.buttons().speaker, toggle(false, icons::SPEAKER, MUTE));
        // An offer for an old leg changes nothing.
        s.on_event(&starting(StreamKind::WebRtc, 2, false));
        assert!(!s.ui.webrtc_live);
        s.on_event(&offer(1, true));
        assert!(!s.ui.sent.mic);
        s.on_event(&offer(2, false));
        s.on_event(&SessionEvent::StreamActive(StreamKind::WebRtc));
        assert!(s.ui.webrtc_live);
        for status in [
            SessionStatus::Closed,
            SessionStatus::Failed("x".into()),
            SessionStatus::Reconnecting { attempt: 1, delay: std::time::Duration::from_secs(1) },
        ] {
            let mut t = s;
            t.on_event(&SessionEvent::Status(status));
            assert!(!t.ui.webrtc_live);
        }
        let mut t = s;
        t.on_event(&SessionEvent::Status(SessionStatus::Live));
        assert!(t.ui.webrtc_live);
        t.on_event(&SessionEvent::StreamActive(StreamKind::Mjpeg));
        assert!(!t.ui.webrtc_live);
    }

    #[test]
    fn mic_busy_lasts_until_the_restarted_legs_offer() {
        let mut s = live_state(1, false);
        s.mic_sent(true);
        assert_eq!(s.buttons().mic, ButtonLook::Disabled { tooltip: MIC_STARTING });
        s.on_event(&starting(StreamKind::WebRtc, 2, true));
        assert!(s.ui.mic_busy, "the restart we asked for keeps it busy");
        assert_eq!(s.buttons().mic, ButtonLook::Hidden, "hidden while the leg restarts (A17)");
        s.on_event(&offer(2, true));
        assert!(!s.ui.mic_busy);
        s.on_event(&SessionEvent::StreamActive(StreamKind::WebRtc));
        assert_eq!(s.buttons().mic, toggle(true, icons::MIC, MIC_STOP));
    }

    #[test]
    fn mic_busy_clears_on_other_leg_starts_and_failures() {
        let mut s = live_state(1, false);
        s.mic_asking();
        s.on_event(&starting(StreamKind::WebRtc, 2, false));
        assert!(!s.ui.mic_busy, "a leg start we didn't ask for");

        let mut s = live_state(1, false);
        s.mic_sent(true);
        s.on_event(&SessionEvent::StreamFailed { kind: StreamKind::WebRtc, reason: "x".into(), offer_auto: false });
        assert!(!s.ui.mic_busy);

        // A `set_mic` the session dropped (not WebRTC any more) doesn't keep it busy past the next start.
        let mut s = live_state(1, false);
        s.mic_sent(true);
        s.on_event(&starting(StreamKind::Mjpeg, 2, false));
        assert!(!s.ui.mic_busy);
        s.on_event(&SessionEvent::StreamActive(StreamKind::Mjpeg));
        assert!(!s.ui.mic_busy);
    }

    #[test]
    fn permission_answer_starts_only_on_the_same_live_leg() {
        let mut s = live_state(1, false);
        s.mic_asking();
        assert_eq!(s.buttons().mic, ButtonLook::Disabled { tooltip: MIC_STARTING });
        assert!(s.mic_answer(true));

        let mut s = live_state(1, false);
        s.mic_asking();
        assert!(!s.mic_answer(false));
        assert!(!s.ui.mic_busy, "refused: the button is back, off, with no dialog");
        assert_eq!(s.buttons().mic, toggle(false, icons::MIC, MIC_SEND));

        let mut s = live_state(1, false);
        s.mic_asking();
        s.on_event(&starting(StreamKind::WebRtc, 2, false));
        s.on_event(&offer(2, false));
        s.on_event(&SessionEvent::StreamActive(StreamKind::WebRtc));
        assert!(!s.mic_answer(true), "the leg it was asked on is gone");
        assert!(!s.ui.mic_busy);

        // A stray answer with no prompt open does nothing.
        let mut s = live_state(1, false);
        assert!(!s.mic_answer(true));
    }

    #[test]
    fn a_sound_fault_reported_twice_is_handled_once() {
        let mut s = live_state(1, false);
        let f = PipelineFault::AudioOut("no device".into());
        assert_eq!(s.fault(&f), FaultAction::SoundOff("no device".into()));
        assert!(!s.ui.play_audio);
        assert!(!s.ui.muted, "the user's mute is kept for when sound comes back");
        assert_eq!(s.fault(&f), FaultAction::Ignore);
        assert_eq!(s.buttons().speaker, ButtonLook::Hidden);
        // Play sound turned on again in the menu: a new failure is handled again.
        s.set_play_audio(true);
        assert_eq!(s.fault(&f), FaultAction::SoundOff("no device".into()));
    }

    #[test]
    fn a_mic_fault_reported_twice_is_handled_once() {
        let mut s = live_state(1, true);
        let f = PipelineFault::Mic("no input".into());
        assert_eq!(s.fault(&f), FaultAction::MicOff("no input".into()));
        assert_eq!(s.fault(&f), FaultAction::Ignore);
        // With the mic off, a late fault is ignored too.
        let mut s = live_state(1, false);
        assert_eq!(s.fault(&f), FaultAction::Ignore);
        // Asked for but its offer not seen yet: still the mic's fault.
        let mut s = live_state(1, false);
        s.mic_sent(true);
        assert_eq!(s.fault(&f), FaultAction::MicOff("no input".into()));
    }

    #[test]
    fn reconnect_rearms_sound_after_a_fault() {
        let mut s = live_state(1, false);
        s.set_muted(true);
        assert!(!s.rearm_sound(true), "sound is on: nothing to re-arm");
        let f = PipelineFault::AudioOut("no device".into());
        assert_eq!(s.fault(&f), FaultAction::SoundOff("no device".into()));
        assert!(!s.rearm_sound(false), "the profile turned it off: stays off");
        assert!(!s.ui.play_audio);
        assert!(s.rearm_sound(true));
        assert!(s.ui.play_audio && s.ui.muted, "back on, with the user's mute");
        assert!(!s.rearm_sound(true), "only once");
        // The next failure is handled again.
        assert_eq!(s.fault(&f), FaultAction::SoundOff("no device".into()));
    }

    #[test]
    fn mic_hidden_when_the_offer_cant_carry_it() {
        let mut s = live_state(1, false);
        s.mic_sent(true);
        s.on_event(&starting(StreamKind::WebRtc, 2, true));
        // The device has a mic, but this leg's offer came without an audio section, so `sent.mic` is false.
        s.on_event(&offer(2, false));
        s.on_event(&SessionEvent::StreamActive(StreamKind::WebRtc));
        assert!(!s.ui.mic_busy);
        assert_eq!(s.buttons().mic, ButtonLook::Hidden, "no click that the session would drop");
        // A leg started afresh offers it again.
        s.on_event(&starting(StreamKind::WebRtc, 3, false));
        s.on_event(&offer(3, false));
        s.on_event(&SessionEvent::StreamActive(StreamKind::WebRtc));
        assert_eq!(s.buttons().mic, toggle(false, icons::MIC, MIC_SEND));
    }

    #[test]
    fn mic_stays_usable_after_a_streamer_reset() {
        // Mic on in WebRTC, then System -> Reset video stream: the session starts the new leg with the mic off.
        let mut s = live_state(1, true);
        assert_eq!(s.buttons().mic, toggle(true, icons::MIC, MIC_STOP));
        assert!(!s.on_event(&starting(StreamKind::WebRtc, 2, false)));
        assert!(!s.on_event(&offer(2, false)), "nothing to turn off: the leg didn't ask for the mic");
        s.on_event(&SessionEvent::StreamActive(StreamKind::WebRtc));
        assert_eq!(s.buttons().mic, toggle(false, icons::MIC, MIC_SEND), "visible and off, not hidden");
        // A mic fault from the old leg is not this leg's.
        assert_eq!(s.fault(&PipelineFault::Mic("late".into())), FaultAction::Ignore);
        // The same for an audio-change restart that keeps the mic: it says so, and the mic stays on.
        let mut s = live_state(1, true);
        s.on_event(&starting(StreamKind::WebRtc, 2, true));
        s.on_event(&offer(2, true));
        s.on_event(&SessionEvent::StreamActive(StreamKind::WebRtc));
        assert_eq!(s.buttons().mic, toggle(true, icons::MIC, MIC_STOP));
    }

    #[test]
    fn mic_flag_is_released_when_the_offer_cant_carry_it() {
        let mut s = live_state(1, false);
        s.mic_sent(true);
        assert!(!s.on_event(&starting(StreamKind::WebRtc, 2, true)));
        assert!(s.on_event(&offer(2, false)), "the session must turn its mic flag off");
        s.mic_sent(false);
        s.on_event(&SessionEvent::StreamActive(StreamKind::WebRtc));
        assert_eq!(s.buttons().mic, ButtonLook::Hidden);
        // The restart that `set_mic(false)` causes: busy until its offer, which asks for nothing.
        s.on_event(&starting(StreamKind::WebRtc, 3, false));
        assert!(s.ui.mic_busy);
        assert!(!s.on_event(&offer(3, false)));
        s.on_event(&SessionEvent::StreamActive(StreamKind::WebRtc));
        assert_eq!(s.buttons().mic, toggle(false, icons::MIC, MIC_SEND));
        // Offers that carry the mic, or that weren't asked for it, need nothing.
        let mut s = live_state(1, false);
        s.mic_sent(true);
        s.on_event(&starting(StreamKind::WebRtc, 2, true));
        assert!(!s.on_event(&offer(2, true)));
        let mut s = live_state(1, false);
        assert!(!s.on_event(&offer(1, false)));
    }

    #[test]
    fn checked_play_sound_after_a_fault_retries() {
        let mut s = live_state(1, false);
        assert!(!s.play_audio_click_retries(false, true), "sound on: the click turns it off");
        assert!(!s.play_audio_click_retries(true, true));
        assert_eq!(s.fault(&PipelineFault::AudioOut("no device".into())), FaultAction::SoundOff("no device".into()));
        // The item is still checked (the profile keeps Play sound): the click asks for `false`, but retries.
        assert!(s.play_audio_click_retries(false, true));
        assert!(!s.play_audio_click_retries(false, false), "sound can't play here: unchecks as usual");
        assert!(s.rearm_sound(true));
        assert!(!s.play_audio_click_retries(false, true), "back on: the next click turns it off");
    }

    #[test]
    fn play_sound_unchecks_when_a_retry_failed_again() {
        let mut s = live_state(1, false);
        let f = PipelineFault::AudioOut("no device".into());
        assert_eq!(s.fault(&f), FaultAction::SoundOff("no device".into()));
        assert!(s.play_audio_click_retries(false, true), "first click after the fault retries");
        assert!(s.rearm_sound(true));
        assert_eq!(s.fault(&f), FaultAction::SoundOff("no device".into()));
        // Retrying didn't help: this click unchecks and saves off, as before the retry existed.
        assert!(!s.play_audio_click_retries(false, true));
        s.set_play_audio(false);
        assert!(!s.ui.play_audio);
        // Turned on again later and failing once more: one retry again.
        s.set_play_audio(true);
        assert!(!s.play_audio_click_retries(true, true));
        assert_eq!(s.fault(&f), FaultAction::SoundOff("no device".into()));
        assert!(s.play_audio_click_retries(false, true));
    }

    #[test]
    fn video_faults_pass_through() {
        let mut s = AudioState::new(false, false);
        let f = PipelineFault::Video("decode".into());
        assert_eq!(s.fault(&f), FaultAction::Video("decode".into()));
        assert_eq!(s.fault(&f), FaultAction::Video("decode".into()));
    }
}
