//! Sound and microphone wiring: session events and faults into `AudioState`, the bar's toggles, the Play sound
//! menu item, the macOS permission and the dialogs. The decisions are in `ui::audio_ui` (pure).

use std::cell::Cell;
use std::rc::Rc;

use adw::prelude::*;
use gtk::gio;
use kvmd_client::session::SessionEvent;
use tracing::{debug, error, info, warn};

use super::{UiMsg, Viewer};
use crate::audio::PipelineFault;
use crate::mic_access::{self, MicStep, SETTINGS_URI, mic_step};
use crate::ui::audio_ui::{AudioState, FaultAction};
// Also why the microphone can't start on such a machine (preflight A19).
use crate::ui::window::NEEDS_OPUS;

/// Spec section 6 copy.
const ACCESS_OFF: &str = "Microphone access is off";
const ACCESS_DENIED: &str = concat!(
    env!("KEYSIDE_APP_NAME"),
    " isn't allowed to use the microphone. Turn it on in System Settings → Privacy & Security → Microphone, then try again."
);
const ACCESS_RESTRICTED: &str = "Microphone use is restricted on this Mac.";
const MIC_FAULT: &str = "Couldn't use the microphone";
const SOUND_FAULT: &str = "Couldn't play sound";
const SOUND_OFF_UNTIL_RECONNECT: &str = "Sound is off until you reconnect.";

/// The viewer's audio state; only touched on the main thread.
pub(crate) struct AudioCtl {
    state: Cell<AudioState>,
}

impl AudioCtl {
    pub(crate) fn new(play_audio: bool) -> AudioCtl {
        AudioCtl { state: Cell::new(AudioState::new(play_audio, false)) }
    }

    fn get(&self) -> AudioState {
        self.state.get()
    }

    fn update<R>(&self, f: impl FnOnce(&mut AudioState) -> R) -> R {
        let mut s = self.state.get();
        let r = f(&mut s);
        self.state.set(s);
        r
    }
}

impl Viewer {
    /// Whether this session should ask for sound: the profile's Play sound, if this machine can play it.
    pub(super) fn session_audio(&self) -> bool {
        self.profile.borrow().play_audio && self.audio_ok
    }

    /// A new session (or none): nothing live, the profile's sound setting, the window's mute kept.
    pub(super) fn reset_audio(&self) {
        let play_audio = self.session_audio();
        self.audio.update(|s| *s = AudioState::new(play_audio, s.ui.muted));
        self.apply_mute();
        self.refresh_audio();
    }

    /// System → Reconnect: sound that a fault turned off for this session comes back if the profile still wants
    /// it ("Sound is off until you reconnect"). Call before the session reconnects.
    pub(super) fn rearm_sound(&self) {
        let wanted = self.session_audio();
        if self.audio.update(|s| s.rearm_sound(wanted)) {
            info!("sound on");
            self.apply_mute();
            if let Some(s) = self.session.borrow().as_ref() {
                s.set_audio(true);
            }
            self.refresh_audio();
        }
    }

    /// Follows the session events that change the toggles.
    pub(super) fn on_audio_event(&self, ev: &SessionEvent) {
        if self.audio.update(|s| s.on_event(ev)) {
            // Asked for, but this leg's offer can't carry it: off in the session too, so a later restart (Play
            // sound, a sound fault, Reconnect) doesn't ask the device for it again.
            info!("mic off: the offer can't carry it");
            if let Some(s) = self.session.borrow().as_ref() {
                s.set_mic(false);
            }
            self.audio.update(|s| s.mic_sent(false));
        }
        self.refresh_audio();
    }

    pub(super) fn refresh_audio(&self) {
        self.win.bar().set_audio_buttons(&self.audio.get().buttons());
    }

    /// The pipeline follows the window's mute (a sound fault mutes it until sound is turned on again).
    fn apply_mute(&self) {
        if let Some(p) = &self.pipeline {
            p.set_muted(self.audio.get().ui.muted);
        }
    }

    /// System → Play sound (WebRTC): saved in the profile, applied to the running session. While a sound fault
    /// has sound off for this session the item stays checked, and clicking it retries instead.
    pub(super) fn toggle_play_audio(&self, on: bool) {
        let wanted = self.session_audio();
        if self.audio.update(|s| s.play_audio_click_retries(on, wanted)) {
            self.win.set_play_audio_state(true);
            self.rearm_sound();
            return;
        }
        info!("{}", if on { "sound on" } else { "sound off" });
        self.edit_profile(|p| p.play_audio = on);
        self.win.set_play_audio_state(on);
        self.audio.update(|s| s.set_play_audio(on));
        if on {
            self.apply_mute();
        }
        if let Some(s) = self.session.borrow().as_ref() {
            s.set_audio(on);
        }
        self.refresh_audio();
    }

    /// The bar's speaker: mutes or unmutes now, with no restart.
    pub(super) fn toggle_mute(&self, on: bool) {
        debug!("mute {on}");
        self.audio.update(|s| s.set_muted(on));
        self.apply_mute();
        self.refresh_audio();
    }

    /// The bar's microphone toggle.
    pub(super) fn toggle_mic(&self, on: bool) {
        let state = self.audio.get();
        if !state.ui.webrtc_live || state.ui.mic_busy {
            // The leg went away (or a change is on its way) between the button showing and the click.
            debug!("mic toggle ignored");
        } else if !on {
            info!("mic off");
            if let Some(s) = self.session.borrow().as_ref() {
                s.set_mic(false);
            }
            self.audio.update(|s| s.mic_sent(false));
        } else if !self.audio_ok {
            self.show_audio_dialog(MIC_FAULT, NEEDS_OPUS.to_owned());
        } else {
            match mic_step(mic_access::status()) {
                MicStep::Start => {
                    info!("mic on");
                    if let Some(s) = self.session.borrow().as_ref() {
                        s.set_mic(true);
                    }
                    self.audio.update(|s| s.mic_sent(true));
                }
                MicStep::Ask => {
                    self.audio.update(AudioState::mic_asking);
                    let (tx, generation) = (self.tx.clone(), self.generation.get());
                    // The answer comes on an arbitrary thread: only hand it to the main loop there.
                    mic_access::request(move |granted| {
                        let _ = tx.send_blocking(UiMsg::MicAnswer(generation, granted));
                    });
                }
                MicStep::Explain { settings } => {
                    info!("mic denied");
                    self.explain_mic_access(settings);
                }
            }
        }
        self.refresh_audio();
    }

    /// The system permission prompt answered (on the main loop). A refusal shows nothing more (spec decision 13).
    pub(super) fn mic_answered(&self, generation: u64, granted: bool) {
        if generation != self.generation.get() {
            return;
        }
        if self.audio.update(|s| s.mic_answer(granted)) {
            info!("mic on");
            if let Some(s) = self.session.borrow().as_ref() {
                s.set_mic(true);
            }
            self.audio.update(|s| s.mic_sent(true));
        } else if !granted {
            info!("mic denied");
        }
        self.refresh_audio();
    }

    /// A pipeline fault, on the main loop. Sound and microphone faults are handled once even when reported twice.
    pub(super) fn on_fault(&self, f: PipelineFault) {
        match self.audio.update(|s| s.fault(&f)) {
            FaultAction::Ignore => debug!("fault already handled: {f:?}"),
            FaultAction::Video(text) => {
                error!("pipeline error: {text}");
                if let Some(s) = self.session.borrow().as_ref() {
                    s.request_keyframe();
                }
            }
            FaultAction::SoundOff(text) => {
                warn!("sound fault: {text}");
                info!("sound off");
                // For this session only: the profile keeps Play sound.
                if let Some(s) = self.session.borrow().as_ref() {
                    s.set_audio(false);
                }
                if let Some(p) = &self.pipeline {
                    p.set_muted(true);
                }
                self.show_audio_dialog(SOUND_FAULT, format!("{text}\n\n{SOUND_OFF_UNTIL_RECONNECT}"));
            }
            FaultAction::MicOff(text) => {
                warn!("microphone fault: {text}");
                info!("mic off");
                if let Some(s) = self.session.borrow().as_ref() {
                    s.set_mic(false);
                }
                self.audio.update(|s| s.mic_sent(false));
                self.show_audio_dialog(MIC_FAULT, text);
            }
        }
        self.refresh_audio();
    }

    /// An OK-only alert from the bar.
    fn show_audio_dialog(&self, heading: &str, body: String) {
        let dialog = adw::AlertDialog::new(Some(heading), Some(&body));
        dialog.add_response("ok", "OK");
        dialog.set_default_response(Some("ok"));
        dialog.set_close_response("ok");
        self.win.track_bar_dialog(&dialog);
        dialog.present(Some(self.win.window()));
    }

    /// Microphone access is denied (with a way to System Settings) or restricted.
    fn explain_mic_access(&self, settings: bool) {
        if !settings {
            let dialog = adw::AlertDialog::new(Some(ACCESS_OFF), Some(ACCESS_RESTRICTED));
            dialog.add_response("ok", "OK");
            dialog.set_close_response("ok");
            self.win.track_bar_dialog(&dialog);
            dialog.present(Some(self.win.window()));
            return;
        }
        let dialog = adw::AlertDialog::new(Some(ACCESS_OFF), Some(ACCESS_DENIED));
        dialog.add_responses(&[("cancel", "Cancel"), ("settings", "Open Settings")]);
        dialog.set_response_appearance("settings", adw::ResponseAppearance::Suggested);
        dialog.set_default_response(Some("settings"));
        dialog.set_close_response("cancel");
        let window = self.win.window().downgrade();
        dialog.connect_response(Some("settings"), move |_, _| {
            let window = window.upgrade();
            gtk::UriLauncher::new(SETTINGS_URI).launch(window.as_ref(), gio::Cancellable::NONE, |r| {
                if let Err(e) = r {
                    warn!("opening System Settings: {e}");
                }
            });
        });
        self.win.track_bar_dialog(&dialog);
        dialog.present(Some(self.win.window()));
    }
}

/// Connects the menu item and the bar's toggles to `viewer`.
pub(super) fn install(viewer: &Rc<Viewer>) {
    let weak = Rc::downgrade(viewer);
    viewer.win.on_play_audio_toggled(move |on| {
        if let Some(v) = weak.upgrade() {
            v.toggle_play_audio(on);
        }
    });
    let weak = Rc::downgrade(viewer);
    viewer.win.bar().on_mute_toggled(move |on| {
        if let Some(v) = weak.upgrade() {
            v.toggle_mute(on);
        }
    });
    let weak = Rc::downgrade(viewer);
    viewer.win.bar().on_mic_toggled(move |on| {
        if let Some(v) = weak.upgrade() {
            v.toggle_mic(on);
        }
    });
}
