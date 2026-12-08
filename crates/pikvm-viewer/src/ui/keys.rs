//! The Keys menu: built-in combinations, saved shortcuts and macros, and its dialogs (Send combination…,
//! Record macro…, Manage…).

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::{Duration, Instant};

use adw::prelude::*;
use gtk::{gio, glib};
use kvmd_client::hid::combo::{
    BUILTIN_SHORTCUTS, MACRO_MAX_EVENTS, MacroRecorder, RecordOutcome, SavedMacro, SavedShortcut, combo_events,
    combo_label, ctrl_alt_f, resolve_code,
};
use kvmd_client::hid::event::InputEvent;
use kvmd_client::hid::keyboard::{KeyMapper, KeyPlatform};
use kvmd_client::hid::tracker::PressedTracker;
use tracing::debug;

use crate::profiles::Profile;
use crate::ui::viewer::Viewer;

/// Tooltip on a saved shortcut that names a key code this build doesn't know.
const UNAVAILABLE_TOOLTIP: &str = "Contains a key this version doesn't know";
/// Tooltip on a saved macro with more steps than a recording may hold.
const TOO_LONG_TOOLTIP: &str = "Too many events to play";
/// Shown in the Record macro dialog when a limit stops the recording.
const LIMIT_REACHED: &str = "Limit reached — recording stopped";

/// The `win.send-keys` target for `codes`: the codes joined with "+".
pub fn keys_target(codes: &[&str]) -> String {
    codes.join("+")
}

/// The key codes of a `win.send-keys` target; `None` if it is empty or names an unknown key.
pub fn parse_keys_target(s: &str) -> Option<Vec<&'static str>> {
    if s.is_empty() {
        return None;
    }
    s.split('+').map(resolve_code).collect()
}

fn send_keys_item(label: &str, codes: &[&str]) -> gio::MenuItem {
    let item = gio::MenuItem::new(Some(label), None);
    item.set_action_and_target_value(Some("win.send-keys"), Some(&keys_target(codes).to_variant()));
    item
}

/// The Keys menu for `profile`, in four sections: built-ins, saved shortcuts, saved macros, and the dialogs. Saved
/// entries that can't be sent (an unknown key, or a macro over the event limit) are shown disabled.
pub fn keys_menu(profile: &Profile) -> gio::Menu {
    let builtins = gio::Menu::new();
    for (label, codes) in BUILTIN_SHORTCUTS {
        builtins.append_item(&send_keys_item(label, codes));
    }
    let f_keys = gio::Menu::new();
    for n in 1..=12 {
        f_keys.append_item(&send_keys_item(&format!("Ctrl+Alt+F{n}"), &ctrl_alt_f(n)));
    }
    builtins.append_submenu(Some("Ctrl+Alt+F1…F12"), &f_keys);

    let saved = gio::Menu::new();
    for shortcut in &profile.shortcuts {
        let item = match shortcut.resolve() {
            Some(codes) => send_keys_item(&shortcut.name, &codes),
            None => {
                let item = gio::MenuItem::new(Some(&shortcut.name), Some("win.keys-unavailable"));
                item.set_attribute_value("tooltip", Some(&UNAVAILABLE_TOOLTIP.to_variant()));
                item
            }
        };
        saved.append_item(&item);
    }

    let macros = gio::Menu::new();
    for (i, saved) in profile.macros.iter().enumerate() {
        let item = match (playable_schedule(saved), u32::try_from(i)) {
            (Some(_), Ok(index)) => {
                let item = gio::MenuItem::new(Some(&saved.name), None);
                item.set_action_and_target_value(Some("win.play-macro"), Some(&index.to_variant()));
                item
            }
            _ => {
                let item = gio::MenuItem::new(Some(&saved.name), Some("win.keys-unavailable"));
                let tip = if saved.steps.len() > MACRO_MAX_EVENTS { TOO_LONG_TOOLTIP } else { UNAVAILABLE_TOOLTIP };
                item.set_attribute_value("tooltip", Some(&tip.to_variant()));
                item
            }
        };
        macros.append_item(&item);
    }

    let tools = gio::Menu::new();
    tools.append(Some("Send combination…"), Some("win.send-combo"));
    tools.append(Some("Record macro…"), Some("win.record-macro"));
    tools.append(Some("Manage…"), Some("win.manage-keys"));

    let menu = gio::Menu::new();
    for section in [&builtins, &saved, &macros, &tools] {
        menu.append_section(None, section);
    }
    menu
}

/// Local key events mapped to remote codes the way the session would map them, for the capture dialogs. A scratch
/// tracker filters auto-repeat and releases of keys pressed before the capture began.
#[derive(Default)]
struct KeyCapture {
    tracker: PressedTracker,
    held: Vec<&'static str>,
}

/// One captured key event. `alone` is true for a press made with no other key held.
struct CapturedKey {
    code: &'static str,
    pressed: bool,
    alone: bool,
}

impl KeyCapture {
    /// The remote key events for one local key event; `None` for a bare Esc (pressed with no other key held), which
    /// is not captured.
    fn key(&mut self, mapper: KeyMapper, keycode: u32, pressed: bool) -> Option<Vec<CapturedKey>> {
        let Some(events) = mapper.handle(&mut self.tracker, keycode, pressed, true) else {
            return Some(Vec::new());
        };
        let mut out = Vec::new();
        for ev in events {
            let InputEvent::Key { code, pressed } = ev else { continue };
            if pressed && code == "Escape" && self.held.is_empty() {
                self.tracker.key(code, false);
                return None;
            }
            let alone = pressed && self.held.is_empty();
            if pressed {
                self.held.push(code);
            } else {
                self.held.retain(|c| *c != code);
            }
            out.push(CapturedKey { code, pressed, alone });
        }
        Some(out)
    }

    fn all_released(&self) -> bool {
        self.held.is_empty()
    }
}

/// Captures one key combination from local key events: the remote codes of the presses, in order, until every key
/// is released. A press after a complete combination starts a new one.
#[derive(Default)]
pub struct ComboCapture {
    keys: KeyCapture,
    codes: Vec<&'static str>,
}

/// What a key event means to a capture dialog.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    /// Keep capturing.
    Continue,
    /// A bare Esc (no other key held): close the dialog like Cancel.
    Cancel,
}

impl ComboCapture {
    /// Feeds one local key event, mapped to remote codes the way the session would map it. A bare Esc is not
    /// recorded and asks for the dialog to close; Esc with another key held is captured like any key.
    pub fn key(&mut self, mapper: KeyMapper, keycode: u32, pressed: bool) -> CaptureOutcome {
        let Some(keys) = self.keys.key(mapper, keycode, pressed) else {
            return CaptureOutcome::Cancel;
        };
        for k in keys.into_iter().filter(|k| k.pressed) {
            if k.alone {
                self.codes.clear();
            }
            if !self.codes.contains(&k.code) {
                self.codes.push(k.code);
            }
        }
        CaptureOutcome::Continue
    }

    /// The captured codes once every key is released; `None` while keys are held or nothing has been pressed.
    pub fn codes(&self) -> Option<&[&'static str]> {
        (self.keys.all_released() && !self.codes.is_empty()).then_some(&self.codes[..])
    }

    /// The combination so far, as shown to the user.
    pub fn label(&self) -> Option<String> {
        (!self.codes.is_empty()).then(|| combo_label(&self.codes))
    }
}

/// Where a macro recording stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RecordState {
    Recording,
    /// Stopped by a bare Esc; the user can still Save or Cancel.
    Stopped,
    /// Stopped by the 5-minute or 2,000-event limit.
    LimitReached,
}

/// Records local key events, mapped like the session would map them, into a macro. A bare Esc ends the recording:
/// it cancels when nothing has been recorded, and otherwise stops capturing so the user can Save or Cancel. Esc
/// pressed with another key held is recorded.
pub struct MacroCapture {
    keys: KeyCapture,
    recorder: MacroRecorder,
    state: RecordState,
}

impl MacroCapture {
    pub fn new(start: Instant) -> Self {
        MacroCapture { keys: KeyCapture::default(), recorder: MacroRecorder::new(start), state: RecordState::Recording }
    }

    /// Feeds one local key event that happened at `at`. Ignored once the recording has stopped.
    pub fn key(&mut self, mapper: KeyMapper, keycode: u32, pressed: bool, at: Instant) -> CaptureOutcome {
        if self.state != RecordState::Recording {
            return CaptureOutcome::Continue;
        }
        let Some(keys) = self.keys.key(mapper, keycode, pressed) else {
            if self.recorder.is_empty() {
                return CaptureOutcome::Cancel;
            }
            self.state = RecordState::Stopped;
            return CaptureOutcome::Continue;
        };
        for k in keys {
            if self.recorder.push(k.code, k.pressed, at) == RecordOutcome::LimitReached {
                self.state = RecordState::LimitReached;
                break;
            }
        }
        self.tick(at);
        CaptureOutcome::Continue
    }

    /// Stops the recording once a limit is reached at `now`; returns true if this call stopped it.
    pub fn tick(&mut self, now: Instant) -> bool {
        if self.state == RecordState::Recording && self.recorder.limit_reached(now) {
            self.state = RecordState::LimitReached;
            return true;
        }
        false
    }

    pub fn state(&self) -> RecordState {
        self.state
    }

    /// Events recorded so far.
    pub fn len(&self) -> usize {
        self.recorder.len()
    }

    pub fn is_empty(&self) -> bool {
        self.recorder.is_empty()
    }

    /// The recorded macro under `name`.
    pub fn finish(self, name: String) -> SavedMacro {
        self.recorder.finish(name)
    }
}

/// Adds a recorded macro; a blank name falls back to "Macro <n>".
pub fn add_macro(profile: &mut Profile, name: &str, capture: MacroCapture) {
    let name = name.trim();
    let name = if name.is_empty() { default_macro_name(profile) } else { name.to_owned() };
    profile.macros.push(capture.finish(name));
}

fn default_macro_name(profile: &Profile) -> String {
    format!("Macro {}", profile.macros.len() + 1)
}

/// The playback schedule of `saved`, or `None` if it can't be played: it is empty, names an unknown key, or holds
/// more events than a recording may.
pub fn playable_schedule(saved: &SavedMacro) -> Option<Vec<(Duration, InputEvent)>> {
    if saved.steps.len() > MACRO_MAX_EVENTS {
        return None;
    }
    saved.schedule()
}

/// Plays a macro schedule one step at a time, remembering which keys it holds so a stop can release them.
pub struct MacroPlayer {
    steps: VecDeque<(Duration, InputEvent)>,
    held: Vec<&'static str>,
}

impl MacroPlayer {
    pub fn new(schedule: Vec<(Duration, InputEvent)>) -> Self {
        MacroPlayer { steps: schedule.into(), held: Vec::new() }
    }

    /// The wait before the next step, or `None` when playback is over.
    pub fn next_delay(&self) -> Option<Duration> {
        self.steps.front().map(|(d, _)| *d)
    }

    /// Ends playback: the releases for keys pressed by played steps and not yet released, latest first.
    pub fn stop(&mut self) -> Vec<InputEvent> {
        self.steps.clear();
        self.held.drain(..).rev().map(|code| InputEvent::Key { code, pressed: false }).collect()
    }
}

impl Iterator for MacroPlayer {
    type Item = (Duration, InputEvent);

    /// The next step, counted as played: its wait and the event to send.
    fn next(&mut self) -> Option<Self::Item> {
        let step = self.steps.pop_front()?;
        if let InputEvent::Key { code, pressed } = step.1 {
            if pressed {
                if !self.held.contains(&code) {
                    self.held.push(code);
                }
            } else {
                self.held.retain(|c| *c != code);
            }
        }
        Some(step)
    }
}

/// The macro playing in a viewer: at most one at a time.
#[derive(Default)]
pub struct Playback {
    /// The player and the saved entry it plays, whole, to recognise it after a profile edit.
    playing: Option<(MacroPlayer, SavedMacro)>,
}

impl Playback {
    /// Starts playing `saved`'s schedule. Returns the releases of the macro it replaces, to be sent before
    /// anything of the new one.
    pub fn start(&mut self, saved: &SavedMacro, schedule: Vec<(Duration, InputEvent)>) -> Vec<InputEvent> {
        let released = self.stop().unwrap_or_default();
        self.playing = Some((MacroPlayer::new(schedule), saved.clone()));
        released
    }

    /// Stops playback: the releases of the keys it held, or `None` if nothing was playing.
    pub fn stop(&mut self) -> Option<Vec<InputEvent>> {
        self.playing.take().map(|(mut player, _)| player.stop())
    }

    /// Stops playback if the playing macro is no longer among `macros` as it was started (an edit deleted or renamed
    /// it): its releases, or `None` if nothing stopped.
    pub fn stop_if_removed(&mut self, macros: &[SavedMacro]) -> Option<Vec<InputEvent>> {
        match &self.playing {
            Some((_, saved)) if !macros.contains(saved) => self.stop(),
            _ => None,
        }
    }

    pub fn is_playing(&self) -> bool {
        self.playing.is_some()
    }

    /// The wait before the next step; `None` when nothing plays or the macro has no steps left.
    pub fn next_delay(&self) -> Option<Duration> {
        self.playing.as_ref().and_then(|(p, _)| p.next_delay())
    }

    /// The next event to send.
    pub fn next_event(&mut self) -> Option<InputEvent> {
        self.playing.as_mut().and_then(|(p, _)| p.next()).map(|(_, ev)| ev)
    }
}

/// Adds a saved shortcut for `codes`; a blank name falls back to the combination's label.
pub fn add_shortcut(profile: &mut Profile, name: &str, codes: &[&str]) {
    let name = name.trim();
    let name = if name.is_empty() { combo_label(codes) } else { name.to_owned() };
    profile.shortcuts.push(SavedShortcut { name, keys: codes.iter().map(|c| (*c).to_owned()).collect() });
}

/// What opening a capture dialog sends first: everything held on the remote machine is released, since the keys
/// that follow go to the dialog.
pub fn release_before_capture(tracker: &mut PressedTracker) -> Vec<InputEvent> {
    tracker.release_all()
}

/// Installs the Keys menu's window actions and the menu itself.
pub(crate) fn install(viewer: &Rc<Viewer>) {
    let window = viewer.window().window().clone();

    let send_keys = gio::SimpleAction::new("send-keys", Some(glib::VariantTy::STRING));
    let weak = Rc::downgrade(viewer);
    send_keys.connect_activate(move |_, target| {
        let Some(v) = weak.upgrade() else { return };
        let Some(codes) = target.and_then(|t| t.str()).and_then(parse_keys_target) else { return };
        debug!("sending combination {}", combo_label(&codes));
        for ev in combo_events(&codes) {
            v.send(ev);
        }
    });
    window.add_action(&send_keys);

    let send_combo = gio::SimpleAction::new("send-combo", None);
    match KeyPlatform::current() {
        Some(platform) => {
            let weak = Rc::downgrade(viewer);
            send_combo.connect_activate(move |_, _| {
                if let Some(v) = weak.upgrade() {
                    open_send_combo(&v, platform);
                }
            });
        }
        None => send_combo.set_enabled(false),
    }
    window.add_action(&send_combo);

    // The target of saved entries that can't be sent; never enabled.
    let unavailable = gio::SimpleAction::new("keys-unavailable", None);
    unavailable.set_enabled(false);
    window.add_action(&unavailable);

    let play = gio::SimpleAction::new("play-macro", Some(glib::VariantTy::UINT32));
    let weak = Rc::downgrade(viewer);
    play.connect_activate(move |_, target| {
        let (Some(v), Some(index)) = (weak.upgrade(), target.and_then(|t| t.get::<u32>())) else { return };
        if let Ok(index) = usize::try_from(index) {
            v.play_macro(index);
        }
    });
    window.add_action(&play);
    let weak = Rc::downgrade(viewer);
    viewer.window().bar().on_stop(move || {
        if let Some(v) = weak.upgrade() {
            v.stop_macro();
        }
    });

    let record = gio::SimpleAction::new("record-macro", None);
    match KeyPlatform::current() {
        Some(platform) => {
            let weak = Rc::downgrade(viewer);
            record.connect_activate(move |_, _| {
                if let Some(v) = weak.upgrade() {
                    open_record_macro(&v, platform);
                }
            });
        }
        None => record.set_enabled(false),
    }
    window.add_action(&record);

    let manage = gio::SimpleAction::new("manage-keys", None);
    let weak = Rc::downgrade(viewer);
    manage.connect_activate(move |_, _| {
        if let Some(v) = weak.upgrade() {
            open_manage(&v);
        }
    });
    window.add_action(&manage);

    viewer.rebuild_keys_menu();
}

/// A dialog body: `content` above a right-aligned row of `buttons`, inside a header-bar toolbar view.
pub(crate) fn dialog_view(content: &[&gtk::Widget], buttons: &[&gtk::Button]) -> adw::ToolbarView {
    let row = gtk::Box::new(gtk::Orientation::Horizontal, 8);
    row.set_halign(gtk::Align::End);
    for b in buttons {
        row.append(*b);
    }
    let body = gtk::Box::new(gtk::Orientation::Vertical, 18);
    body.set_margin_top(12);
    body.set_margin_bottom(18);
    body.set_margin_start(18);
    body.set_margin_end(18);
    for w in content {
        body.append(*w);
    }
    body.append(&row);
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&body));
    view
}

pub(crate) fn close_on_click(button: &gtk::Button, dialog: &adw::Dialog) {
    let dialog = dialog.downgrade();
    button.connect_clicked(move |_| {
        if let Some(d) = dialog.upgrade() {
            d.close();
        }
    });
}

fn event_count(n: usize) -> String {
    if n == 1 { "1 event".to_owned() } else { format!("{n} events") }
}

/// The Record macro… dialog: records key presses and releases, with their timing, until Save, Cancel, a bare Esc
/// or a limit. Recorded keys never reach the remote machine.
fn open_record_macro(viewer: &Rc<Viewer>, platform: KeyPlatform) {
    let mapper = KeyMapper { platform, swap_cmd_ctrl: viewer.profile.borrow().swap_cmd_ctrl };
    let capture = Rc::new(RefCell::new(Some(MacroCapture::new(Instant::now()))));

    let count = gtk::Label::new(Some("Type the keys to record"));
    count.add_css_class("title-2");
    let state = gtk::Label::new(Some("Recording… Esc stops"));
    state.add_css_class("dim-label");
    state.set_wrap(true);
    let save = gtk::Button::with_label("Save");
    save.add_css_class("suggested-action");
    save.set_sensitive(false);
    let cancel = gtk::Button::with_label("Cancel");
    let view = dialog_view(&[count.upcast_ref(), state.upcast_ref()], &[&cancel, &save]);
    let dialog = adw::Dialog::builder().title("Record macro").content_width(360).child(&view).build();

    let refresh = {
        let (capture, count, state, save) = (capture.clone(), count.clone(), state.clone(), save.clone());
        move || {
            let c = capture.borrow();
            let Some(c) = c.as_ref() else { return };
            if !c.is_empty() {
                count.set_label(&event_count(c.len()));
            }
            save.set_sensitive(!c.is_empty());
            match c.state() {
                RecordState::Recording => {}
                RecordState::Stopped => state.set_label("Recording stopped"),
                RecordState::LimitReached => {
                    state.set_label(LIMIT_REACHED);
                    state.remove_css_class("dim-label");
                    state.add_css_class("error");
                }
            }
        }
    };

    // Capture phase on the dialog: while recording, every key goes to the recorder and none activates a button or
    // closes the dialog. Once stopped, keys work the dialog as usual (Esc closes it).
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let on_key = {
        let (capture, refresh, dialog) = (capture.clone(), refresh.clone(), dialog.downgrade());
        move |keycode: u32, pressed: bool| -> glib::Propagation {
            let outcome = {
                let mut c = capture.borrow_mut();
                let Some(c) = c.as_mut().filter(|c| c.state() == RecordState::Recording) else {
                    return glib::Propagation::Proceed;
                };
                c.key(mapper, keycode, pressed, Instant::now())
            };
            if outcome == CaptureOutcome::Cancel {
                if let Some(d) = dialog.upgrade() {
                    d.close();
                }
            } else {
                refresh();
            }
            glib::Propagation::Stop
        }
    };
    let on_press = on_key.clone();
    keys.connect_key_pressed(move |_, _, keycode, _| on_press(keycode, true));
    keys.connect_key_released(move |_, _, keycode, _| {
        on_key(keycode, false);
    });
    dialog.add_controller(keys);

    // The time limit can pass without a key event: check it every second while recording.
    let closed = Rc::new(Cell::new(false));
    {
        let (capture, closed) = (capture.clone(), closed.clone());
        glib::timeout_add_seconds_local(1, move || {
            if closed.get() {
                return glib::ControlFlow::Break;
            }
            let recording = {
                let mut c = capture.borrow_mut();
                let Some(c) = c.as_mut() else { return glib::ControlFlow::Break };
                c.tick(Instant::now());
                c.state() == RecordState::Recording
            };
            refresh();
            if recording { glib::ControlFlow::Continue } else { glib::ControlFlow::Break }
        });
    }
    dialog.connect_closed(move |_| closed.set(true));

    close_on_click(&cancel, &dialog);
    {
        let (weak, dialog) = (Rc::downgrade(viewer), dialog.downgrade());
        save.connect_clicked(move |_| {
            let Some(v) = weak.upgrade() else { return };
            let Some(recorded) = capture.borrow_mut().take().filter(|c| !c.is_empty()) else { return };
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
            glib::spawn_future_local(async move { save_macro(&v, recorded).await });
        });
    }
    viewer.window().track_bar_dialog(&dialog);
    dialog.present(Some(viewer.window().window()));
}

/// Asks for a name (default "Macro <n>") and saves the recording to the profile.
async fn save_macro(viewer: &Rc<Viewer>, recorded: MacroCapture) {
    let initial = default_macro_name(&viewer.profile.borrow());
    let Some(name) = ask_name(viewer, "Save macro", &initial, "Save").await else { return };
    debug!("saving a macro of {} events", recorded.len());
    viewer.edit_profile(|p| add_macro(p, &name, recorded));
    viewer.rebuild_keys_menu();
}

/// Which saved list a Manage… row belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedKind {
    Shortcut,
    Macro,
}

/// The name of the saved entry at `index`, if it is still named `expected`. A Manage… row names the entry it was
/// built for, so a row left over from before an edit can't act on whatever entry has since moved to its index.
fn saved_name_mut<'a>(
    profile: &'a mut Profile,
    kind: SavedKind,
    index: usize,
    expected: &str,
) -> Option<&'a mut String> {
    let name = match kind {
        SavedKind::Shortcut => profile.shortcuts.get_mut(index).map(|s| &mut s.name),
        SavedKind::Macro => profile.macros.get_mut(index).map(|m| &mut m.name),
    }?;
    (*name == expected).then_some(name)
}

/// Renames the saved entry at `index`, named `expected`, to `name`. A blank name, a missing entry or one with a
/// different name changes nothing.
pub fn rename_saved(profile: &mut Profile, kind: SavedKind, index: usize, expected: &str, name: &str) {
    let name = name.trim();
    if name.is_empty() {
        return;
    }
    if let Some(slot) = saved_name_mut(profile, kind, index, expected) {
        name.clone_into(slot);
    }
}

/// Deletes the saved entry at `index` if it is named `expected`.
pub fn delete_saved(profile: &mut Profile, kind: SavedKind, index: usize, expected: &str) {
    if saved_name_mut(profile, kind, index, expected).is_none() {
        return;
    }
    match kind {
        SavedKind::Shortcut => drop(profile.shortcuts.remove(index)),
        SavedKind::Macro => drop(profile.macros.remove(index)),
    }
}

/// The Manage… dialog's two lists.
struct ManageLists {
    shortcuts: gtk::ListBox,
    macros: gtk::ListBox,
}

/// The Manage… dialog: the saved combinations and macros, each with Rename and Delete.
fn open_manage(viewer: &Rc<Viewer>) {
    let page = adw::PreferencesPage::new();
    let list = |title: &str| {
        let list = gtk::ListBox::new();
        list.add_css_class("boxed-list");
        list.set_selection_mode(gtk::SelectionMode::None);
        let none = gtk::Label::new(Some("None saved"));
        none.add_css_class("dim-label");
        none.set_margin_top(12);
        none.set_margin_bottom(12);
        list.set_placeholder(Some(&none));
        let group = adw::PreferencesGroup::builder().title(title).build();
        group.add(&list);
        page.add(&group);
        list
    };
    let lists = Rc::new(ManageLists { shortcuts: list("Combinations"), macros: list("Macros") });
    let view = adw::ToolbarView::new();
    view.add_top_bar(&adw::HeaderBar::new());
    view.set_content(Some(&page));
    let dialog =
        adw::Dialog::builder().title("Manage keys").content_width(420).content_height(480).child(&view).build();
    fill_manage(viewer, &lists);
    // The lists' one strong owner, for as long as the dialog is open: the rows' handlers hold them weakly (the rows
    // belong to the lists), so they are refilled after every edit and freed when the dialog closes.
    let owner = RefCell::new(Some(lists));
    dialog.connect_closed(move |_| drop(owner.take()));
    viewer.window().track_bar_dialog(&dialog);
    dialog.present(Some(viewer.window().window()));
}

/// Fills the Manage… lists from the profile.
fn fill_manage(viewer: &Rc<Viewer>, lists: &Rc<ManageLists>) {
    let profile = viewer.profile();
    let shortcuts = profile.shortcuts.iter().map(|s| s.name.as_str());
    let macros = profile.macros.iter().map(|m| m.name.as_str());
    for (kind, list, names) in [
        (SavedKind::Shortcut, &lists.shortcuts, shortcuts.collect::<Vec<_>>()),
        (SavedKind::Macro, &lists.macros, macros.collect()),
    ] {
        list.remove_all();
        for (index, name) in names.into_iter().enumerate() {
            list.append(&manage_row(viewer, lists, kind, index, name));
        }
    }
}

fn manage_row(
    viewer: &Rc<Viewer>,
    lists: &Rc<ManageLists>,
    kind: SavedKind,
    index: usize,
    name: &str,
) -> adw::ActionRow {
    // Names are user text, not markup.
    let row = adw::ActionRow::builder().title(name).use_markup(false).build();
    let rename = gtk::Button::builder().label("Rename").valign(gtk::Align::Center).css_classes(["flat"]).build();
    let delete = gtk::Button::builder()
        .label("Delete")
        .valign(gtk::Align::Center)
        .css_classes(["flat", "destructive-action"])
        .build();
    row.add_suffix(&rename);
    row.add_suffix(&delete);
    {
        let (weak, lists, name) = (Rc::downgrade(viewer), Rc::downgrade(lists), name.to_owned());
        rename.connect_clicked(move |_| {
            let Some(v) = weak.upgrade() else { return };
            let (lists, current) = (lists.clone(), name.clone());
            // The lists are held weakly: the rows they own hold these handlers, so a strong reference would keep the
            // closed dialog's lists alive.
            glib::spawn_future_local(async move {
                let Some(new) = ask_name(&v, "Rename", &current, "Rename").await else { return };
                v.edit_profile(|p| rename_saved(p, kind, index, &current, &new));
                v.rebuild_keys_menu();
                if let Some(lists) = lists.upgrade() {
                    fill_manage(&v, &lists);
                }
            });
        });
    }
    {
        let (weak, lists, name) = (Rc::downgrade(viewer), Rc::downgrade(lists), name.to_owned());
        delete.connect_clicked(move |_| {
            let Some(v) = weak.upgrade() else { return };
            v.edit_profile(|p| delete_saved(p, kind, index, &name));
            v.rebuild_keys_menu();
            if let Some(lists) = lists.upgrade() {
                fill_manage(&v, &lists);
            }
        });
    }
    row
}

/// The Send combination… dialog: captures one combination from the local keyboard and sends it, optionally saving
/// it to the profile. Captured keys never reach the remote machine.
fn open_send_combo(viewer: &Rc<Viewer>, platform: KeyPlatform) {
    let released = release_before_capture(&mut viewer.tracker.borrow_mut());
    for ev in released {
        viewer.send(ev);
    }
    let mapper = KeyMapper { platform, swap_cmd_ctrl: viewer.profile.borrow().swap_cmd_ctrl };
    let capture = Rc::new(RefCell::new(ComboCapture::default()));

    let shown = gtk::Label::new(Some("Press a key combination"));
    shown.add_css_class("title-2");
    shown.set_wrap(true);
    let send = gtk::Button::with_label("Send");
    send.add_css_class("suggested-action");
    let save = gtk::Button::with_label("Send & save");
    let cancel = gtk::Button::with_label("Cancel");
    for b in [&send, &save] {
        b.set_sensitive(false);
    }
    let view = dialog_view(&[shown.upcast_ref()], &[&cancel, &save, &send]);
    let dialog = adw::Dialog::builder().title("Send combination").content_width(360).child(&view).build();

    // Capture phase on the dialog: every key goes to the capture, none activates a button or closes the dialog.
    let keys = gtk::EventControllerKey::new();
    keys.set_propagation_phase(gtk::PropagationPhase::Capture);
    let on_key = {
        let (capture, shown, send, save) = (capture.clone(), shown.clone(), send.clone(), save.clone());
        let dialog = dialog.downgrade();
        move |keycode: u32, pressed: bool| {
            let mut c = capture.borrow_mut();
            if c.key(mapper, keycode, pressed) == CaptureOutcome::Cancel {
                drop(c);
                if let Some(d) = dialog.upgrade() {
                    d.close();
                }
                return;
            }
            if let Some(label) = c.label() {
                shown.set_label(&label);
            }
            let complete = c.codes().is_some();
            send.set_sensitive(complete);
            save.set_sensitive(complete);
        }
    };
    let on_press = on_key.clone();
    keys.connect_key_pressed(move |_, _, keycode, _| {
        on_press(keycode, true);
        glib::Propagation::Stop
    });
    keys.connect_key_released(move |_, _, keycode, _| on_key(keycode, false));
    dialog.add_controller(keys);

    let captured = {
        let capture = capture.clone();
        move || capture.borrow().codes().map(<[_]>::to_vec)
    };
    close_on_click(&cancel, &dialog);
    {
        let (weak, dialog, captured) = (Rc::downgrade(viewer), dialog.downgrade(), captured.clone());
        send.connect_clicked(move |_| {
            let (Some(v), Some(codes)) = (weak.upgrade(), captured()) else { return };
            send_combo(&v, &codes);
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
        });
    }
    {
        let (weak, dialog) = (Rc::downgrade(viewer), dialog.downgrade());
        save.connect_clicked(move |_| {
            let (Some(v), Some(codes)) = (weak.upgrade(), captured()) else { return };
            send_combo(&v, &codes);
            if let Some(d) = dialog.upgrade() {
                d.close();
            }
            glib::spawn_future_local(async move { save_shortcut(&v, codes).await });
        });
    }
    viewer.window().track_bar_dialog(&dialog);
    dialog.present(Some(viewer.window().window()));
}

fn send_combo(viewer: &Viewer, codes: &[&'static str]) {
    debug!("sending combination {}", combo_label(codes));
    for ev in combo_events(codes) {
        viewer.send(ev);
    }
}

/// Asks for a name (default: the combination's label) and saves the shortcut to the profile.
async fn save_shortcut(viewer: &Rc<Viewer>, codes: Vec<&'static str>) {
    let Some(name) = ask_name(viewer, "Save combination", &combo_label(&codes), "Save").await else { return };
    viewer.edit_profile(|p| add_shortcut(p, &name, &codes));
    viewer.rebuild_keys_menu();
}

/// A name prompt: `heading`, a Name field holding `initial`, Cancel and `accept`. Counts as a bar dialog while open.
/// Returns the entered name, or `None` if cancelled.
async fn ask_name(viewer: &Viewer, heading: &str, initial: &str, accept: &str) -> Option<String> {
    let dialog = adw::AlertDialog::new(Some(heading), None);
    dialog.add_responses(&[("cancel", "Cancel"), ("ok", accept)]);
    dialog.set_response_appearance("ok", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("ok"));
    dialog.set_close_response("cancel");
    let name = adw::EntryRow::builder().title("Name").text(initial).activates_default(true).build();
    let group = adw::PreferencesGroup::new();
    group.add(&name);
    dialog.set_extra_child(Some(&group));
    viewer.window().track_bar_dialog(&dialog);
    let response = dialog.choose_future(Some(viewer.window().window())).await;
    (response == "ok").then(|| name.text().to_string())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gtk::glib;
    use kvmd_client::hid::combo::{MACRO_MAX_DURATION, MacroStep, SavedShortcut, combo_events};
    use kvmd_client::hid::keyboard::KeyPlatform;

    use super::*;
    use crate::profiles::{BarPosition, ProfileStore};
    use crate::ui::input::route_key;
    use crate::ui::viewer::BarUse;

    // Linux hardware keycodes (evdev + 8).
    const CTRL: u32 = 29 + 8;
    const ESC: u32 = 1 + 8;
    const ALT: u32 = 56 + 8;
    const F2: u32 = 60 + 8;
    const KEY_A: u32 = 30 + 8;
    const KEY_B: u32 = 48 + 8;
    const KEY_C: u32 = 46 + 8;
    const LEFT_META: u32 = 125 + 8;

    const LINUX: KeyMapper = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: false };

    fn key(code: &'static str, pressed: bool) -> InputEvent {
        InputEvent::Key { code, pressed }
    }

    fn profile() -> Profile {
        Profile {
            name: "work".into(),
            host: "kvm.example".into(),
            port: 443,
            user: "admin".into(),
            fingerprint: None,
            uses_2fa: false,
            swap_cmd_ctrl: false,
            stream: Default::default(),
            bar_pinned: false,
            bar_position: BarPosition::Top,
            shortcuts: vec![],
            macros: vec![],
        }
    }

    fn section(menu: &gio::Menu, i: i32) -> gio::MenuModel {
        menu.item_link(i, gio::MENU_LINK_SECTION).expect("section")
    }

    fn attr(model: &gio::MenuModel, i: i32, name: &str) -> Option<glib::Variant> {
        model.item_attribute_value(i, name, None)
    }

    fn action(model: &gio::MenuModel, i: i32) -> Option<String> {
        attr(model, i, gio::MENU_ATTRIBUTE_ACTION).and_then(|v| v.get::<String>())
    }

    fn target(model: &gio::MenuModel, i: i32) -> Option<String> {
        attr(model, i, gio::MENU_ATTRIBUTE_TARGET).and_then(|v| v.get::<String>())
    }

    fn label(model: &gio::MenuModel, i: i32) -> Option<String> {
        attr(model, i, gio::MENU_ATTRIBUTE_LABEL).and_then(|v| v.get::<String>())
    }

    fn sched(steps: &[(&'static str, bool)]) -> Vec<(Duration, InputEvent)> {
        steps.iter().map(|&(c, p)| (Duration::from_millis(30), key(c, p))).collect()
    }

    #[test]
    fn player_yields_schedule_in_order() {
        let s = sched(&[("KeyA", true), ("KeyA", false), ("KeyB", true), ("KeyB", false)]);
        let mut player = MacroPlayer::new(s.clone());
        assert_eq!(player.next_delay(), Some(Duration::from_millis(30)));
        let played: Vec<_> = player.by_ref().collect();
        assert_eq!(played, s);
        assert_eq!(player.next_delay(), None);
    }

    #[test]
    fn stopping_playback_releases_held_keys() {
        let s = sched(&[("ControlLeft", true), ("AltLeft", true), ("AltLeft", false), ("ControlLeft", false)]);
        let mut player = MacroPlayer::new(s);
        player.next();
        player.next();
        assert_eq!(player.stop(), vec![key("AltLeft", false), key("ControlLeft", false)]);
        assert_eq!(player.next(), None);
        assert_eq!(player.stop(), vec![]);
    }

    #[test]
    fn stopping_after_completion_releases_nothing() {
        let s = sched(&[("ControlLeft", true), ("AltLeft", true), ("AltLeft", false), ("ControlLeft", false)]);
        let mut player = MacroPlayer::new(s);
        assert_eq!(player.by_ref().count(), 4);
        assert_eq!(player.stop(), vec![]);
    }

    #[test]
    fn keys_target_round_trips() {
        let codes = ["ControlLeft", "AltLeft", "Delete"];
        let t = keys_target(&codes);
        assert_eq!(t, "ControlLeft+AltLeft+Delete");
        assert_eq!(parse_keys_target(&t), Some(codes.to_vec()));
        assert_eq!(parse_keys_target("PrintScreen"), Some(vec!["PrintScreen"]));
    }

    #[test]
    fn parse_rejects_unknown_codes() {
        assert_eq!(parse_keys_target("ControlLeft+Nope"), None);
        assert_eq!(parse_keys_target(""), None);
        assert_eq!(parse_keys_target("ControlLeft++Delete"), None);
    }

    #[test]
    fn ctrl_alt_del_target_parses_to_six_events() {
        let menu = keys_menu(&profile());
        let builtins = section(&menu, 0);
        assert_eq!(label(&builtins, 0).as_deref(), Some("Ctrl+Alt+Del"));
        assert_eq!(action(&builtins, 0).as_deref(), Some("win.send-keys"));
        let codes = parse_keys_target(&target(&builtins, 0).unwrap()).unwrap();
        assert_eq!(
            combo_events(&codes),
            vec![
                key("ControlLeft", true),
                key("AltLeft", true),
                key("Delete", true),
                key("Delete", false),
                key("AltLeft", false),
                key("ControlLeft", false),
            ]
        );
    }

    #[test]
    fn menu_lists_builtins_and_f_keys() {
        let menu = keys_menu(&profile());
        assert_eq!(menu.n_items(), 4);
        let builtins = section(&menu, 0);
        assert_eq!(builtins.n_items(), 7);
        for i in 0..6 {
            assert_eq!(action(&builtins, i).as_deref(), Some("win.send-keys"));
            assert!(parse_keys_target(&target(&builtins, i).unwrap()).is_some());
        }
        assert_eq!(label(&builtins, 6).as_deref(), Some("Ctrl+Alt+F1…F12"));
        let f_keys = builtins.item_link(6, gio::MENU_LINK_SUBMENU).expect("submenu");
        assert_eq!(f_keys.n_items(), 12);
        assert_eq!(label(&f_keys, 1).as_deref(), Some("Ctrl+Alt+F2"));
        assert_eq!(target(&f_keys, 11).as_deref(), Some("ControlLeft+AltLeft+F12"));
        assert_eq!(section(&menu, 1).n_items(), 0);
        assert_eq!(section(&menu, 2).n_items(), 0);
    }

    #[test]
    fn last_section_has_dialog_items() {
        let tools = section(&keys_menu(&profile()), 3);
        let items: Vec<_> =
            (0..tools.n_items()).map(|i| (label(&tools, i).unwrap(), action(&tools, i).unwrap())).collect();
        assert_eq!(
            items,
            vec![
                ("Send combination…".to_owned(), "win.send-combo".to_owned()),
                ("Record macro…".to_owned(), "win.record-macro".to_owned()),
                ("Manage…".to_owned(), "win.manage-keys".to_owned()),
            ]
        );
    }

    #[test]
    fn unresolved_shortcut_is_disabled() {
        let mut p = profile();
        p.shortcuts = vec![SavedShortcut { name: "Odd".into(), keys: vec!["ControlLeft".into(), "Bogus".into()] }];
        let saved = section(&keys_menu(&p), 1);
        assert_eq!(saved.n_items(), 1);
        assert_eq!(label(&saved, 0).as_deref(), Some("Odd"));
        assert_eq!(action(&saved, 0).as_deref(), Some("win.keys-unavailable"));
        assert_eq!(target(&saved, 0), None);
        assert_eq!(
            attr(&saved, 0, "tooltip").and_then(|v| v.get::<String>()).as_deref(),
            Some("Contains a key this version doesn't know")
        );
    }

    #[test]
    fn capture_records_presses_until_all_released() {
        let mut c = ComboCapture::default();
        assert_eq!(c.codes(), None);
        assert_eq!(c.label(), None);
        c.key(LINUX, CTRL, true);
        c.key(LINUX, ALT, true);
        c.key(LINUX, ALT, true); // auto-repeat
        c.key(LINUX, F2, true);
        assert_eq!(c.codes(), None, "not complete while keys are held");
        assert_eq!(c.label().as_deref(), Some("Ctrl + Alt + F2"));
        c.key(LINUX, F2, false);
        c.key(LINUX, CTRL, false);
        assert_eq!(c.codes(), None);
        c.key(LINUX, ALT, false);
        assert_eq!(c.codes(), Some(&["ControlLeft", "AltLeft", "F2"][..]));
        assert_eq!(c.label().as_deref(), Some("Ctrl + Alt + F2"));
        // A new press after a complete combination starts over.
        c.key(LINUX, KEY_A, true);
        assert_eq!(c.codes(), None);
        assert_eq!(c.label().as_deref(), Some("A"));
        c.key(LINUX, KEY_A, false);
        assert_eq!(c.codes(), Some(&["KeyA"][..]));
    }

    #[test]
    fn bare_esc_cancels_without_recording() {
        let mut session = PressedTracker::new();
        let mut c = ComboCapture::default();
        let (sent, _) = route_key(LINUX, &mut session, ESC, true, true, BarUse::default());
        assert!(sent.is_empty());
        assert_eq!(c.key(LINUX, ESC, true), CaptureOutcome::Cancel);
        assert_eq!(c.codes(), None);
        assert_eq!(c.label(), None);
        // Its release, if it arrives before the dialog is gone, records and sends nothing either.
        let (sent, _) = route_key(LINUX, &mut session, ESC, false, true, BarUse::default());
        assert!(sent.is_empty());
        assert_eq!(c.key(LINUX, ESC, false), CaptureOutcome::Continue);
        assert_eq!(c.codes(), None);
    }

    #[test]
    fn esc_with_another_key_held_is_captured() {
        let mut c = ComboCapture::default();
        for (keycode, pressed) in [(CTRL, true), (ESC, true), (ESC, false), (CTRL, false)] {
            assert_eq!(c.key(LINUX, keycode, pressed), CaptureOutcome::Continue);
        }
        assert_eq!(c.codes(), Some(&["ControlLeft", "Escape"][..]));
        assert_eq!(c.label().as_deref(), Some("Ctrl + Escape"));
    }

    #[test]
    fn capture_ignores_releases_of_keys_held_before_it_opened() {
        let mut c = ComboCapture::default();
        c.key(LINUX, CTRL, false);
        assert_eq!(c.label(), None);
        c.key(LINUX, KEY_A, true);
        c.key(LINUX, KEY_A, false);
        assert_eq!(c.codes(), Some(&["KeyA"][..]));
    }

    #[test]
    fn capture_stores_codes_after_the_mapper() {
        let swapped = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: true };
        let mut c = ComboCapture::default();
        c.key(swapped, LEFT_META, true);
        c.key(swapped, KEY_A, true);
        c.key(swapped, KEY_A, false);
        c.key(swapped, LEFT_META, false);
        assert_eq!(c.codes(), Some(&["ControlLeft", "KeyA"][..]));
    }

    #[test]
    fn capture_never_reaches_the_remote() {
        // The session's tracker holds Ctrl when the dialog opens.
        let mut session = PressedTracker::new();
        let (sent, _) = route_key(LINUX, &mut session, CTRL, true, false, BarUse::default());
        assert_eq!(sent, vec![key("ControlLeft", true)]);
        assert_eq!(release_before_capture(&mut session), vec![key("ControlLeft", false)]);
        // While the dialog is visible the window's controller forwards nothing; the dialog captures the keys.
        let mut c = ComboCapture::default();
        for (keycode, pressed) in [(CTRL, false), (ALT, true), (F2, true), (F2, false), (ALT, false)] {
            let (sent, prop) = route_key(LINUX, &mut session, keycode, pressed, true, BarUse::default());
            assert!(sent.is_empty(), "{keycode} {pressed} reached the remote");
            assert_eq!(prop, glib::Propagation::Proceed);
            c.key(LINUX, keycode, pressed);
        }
        assert_eq!(c.codes(), Some(&["AltLeft", "F2"][..]));
    }

    #[test]
    fn saved_shortcut_round_trips_and_appears_in_the_menu() {
        let d = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(d.path().join("profiles.toml"));
        let mut p = profile();
        add_shortcut(&mut p, "Console 2", &["ControlLeft", "AltLeft", "F2"]);
        add_shortcut(&mut p, "  ", &["MetaLeft", "KeyL"]);
        store.upsert(&p).unwrap();
        let loaded = store.get("work").unwrap().unwrap();
        assert_eq!(loaded, p);
        let saved = section(&keys_menu(&loaded), 1);
        assert_eq!(saved.n_items(), 2);
        assert_eq!(label(&saved, 0).as_deref(), Some("Console 2"));
        assert_eq!(action(&saved, 0).as_deref(), Some("win.send-keys"));
        assert_eq!(target(&saved, 0).as_deref(), Some("ControlLeft+AltLeft+F2"));
        // A blank name falls back to the label.
        assert_eq!(label(&saved, 1).as_deref(), Some("Super + L"));
        assert_eq!(target(&saved, 1).as_deref(), Some("MetaLeft+KeyL"));
    }

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    /// Records `keys` (hardware keycode, pressed) 100 ms apart through the dialog's capture.
    fn record(mapper: KeyMapper, keys: &[(u32, bool)]) -> (MacroCapture, Instant) {
        let start = Instant::now();
        let mut c = MacroCapture::new(start);
        let mut at = start;
        for &(keycode, pressed) in keys {
            at += ms(100);
            assert_eq!(c.key(mapper, keycode, pressed, at), CaptureOutcome::Continue);
        }
        (c, at)
    }

    fn typed_abc() -> Vec<(u32, bool)> {
        [KEY_A, KEY_B, KEY_C].iter().flat_map(|&k| [(k, true), (k, false)]).collect()
    }

    fn saved(name: &str, steps: &[(&str, bool)]) -> SavedMacro {
        SavedMacro {
            name: name.into(),
            steps: steps.iter().map(|&(c, p)| MacroStep { code: c.into(), pressed: p, delay_ms: 30 }).collect(),
        }
    }

    #[test]
    fn recorded_abc_saves_round_trips_and_is_listed() {
        let (c, _) = record(LINUX, &typed_abc());
        assert_eq!(c.len(), 6);
        assert_eq!(c.state(), RecordState::Recording);
        let mut p = profile();
        add_macro(&mut p, "abc", c);
        let (blank, _) = record(LINUX, &[(KEY_A, true), (KEY_A, false)]);
        add_macro(&mut p, "  ", blank);

        let d = tempfile::tempdir().unwrap();
        let store = ProfileStore::new(d.path().join("profiles.toml"));
        store.upsert(&p).unwrap();
        let loaded = store.get("work").unwrap().unwrap();
        assert_eq!(loaded, p);
        let m = &loaded.macros[0];
        let events: Vec<_> = m.schedule().unwrap().into_iter().map(|(_, ev)| ev).collect();
        assert_eq!(
            events,
            vec![
                key("KeyA", true),
                key("KeyA", false),
                key("KeyB", true),
                key("KeyB", false),
                key("KeyC", true),
                key("KeyC", false),
            ]
        );
        assert!(m.steps.iter().all(|s| s.delay_ms == 100));
        assert_eq!(loaded.macros[1].name, "Macro 2");

        let macros = section(&keys_menu(&loaded), 2);
        assert_eq!(macros.n_items(), 2);
        assert_eq!(label(&macros, 0).as_deref(), Some("abc"));
        assert_eq!(action(&macros, 0).as_deref(), Some("win.play-macro"));
        assert_eq!(attr(&macros, 0, gio::MENU_ATTRIBUTE_TARGET).and_then(|v| v.get::<u32>()), Some(0));
        assert_eq!(attr(&macros, 1, gio::MENU_ATTRIBUTE_TARGET).and_then(|v| v.get::<u32>()), Some(1));
    }

    #[test]
    fn recording_never_reaches_the_remote() {
        let mut session = PressedTracker::new();
        let mut c = MacroCapture::new(Instant::now());
        for (keycode, pressed) in typed_abc() {
            let (sent, _) = route_key(LINUX, &mut session, keycode, pressed, true, BarUse::default());
            assert!(sent.is_empty());
            c.key(LINUX, keycode, pressed, Instant::now());
        }
        assert_eq!(c.len(), 6);
    }

    #[test]
    fn recording_stores_codes_after_the_mapper() {
        let swapped = KeyMapper { platform: KeyPlatform::Linux, swap_cmd_ctrl: true };
        let (c, _) = record(swapped, &[(LEFT_META, true), (KEY_A, true), (KEY_A, false), (LEFT_META, false)]);
        let codes: Vec<_> = c.finish("m".into()).steps.into_iter().map(|s| (s.code, s.pressed)).collect();
        assert_eq!(
            codes,
            vec![
                ("ControlLeft".into(), true),
                ("KeyA".into(), true),
                ("KeyA".into(), false),
                ("ControlLeft".into(), false),
            ]
        );
    }

    #[test]
    fn bare_esc_cancels_an_empty_recording() {
        let mut c = MacroCapture::new(Instant::now());
        assert_eq!(c.key(LINUX, ESC, true, Instant::now()), CaptureOutcome::Cancel);
        assert!(c.is_empty());
    }

    #[test]
    fn bare_esc_stops_a_recording_without_being_recorded() {
        let (mut c, at) = record(LINUX, &typed_abc());
        assert_eq!(c.key(LINUX, ESC, true, at), CaptureOutcome::Continue);
        assert_eq!(c.state(), RecordState::Stopped);
        // Nothing more is recorded once stopped, not even Esc's release.
        c.key(LINUX, ESC, false, at);
        c.key(LINUX, KEY_A, true, at);
        assert_eq!(c.len(), 6);
    }

    #[test]
    fn esc_within_a_chord_is_recorded() {
        let (c, _) = record(LINUX, &[(CTRL, true), (ESC, true), (ESC, false), (CTRL, false)]);
        assert_eq!(c.state(), RecordState::Recording);
        let codes: Vec<_> = c.finish("m".into()).steps.into_iter().map(|s| s.code).collect();
        assert_eq!(codes, ["ControlLeft", "Escape", "Escape", "ControlLeft"]);
    }

    #[test]
    fn recording_stops_at_the_time_limit() {
        let start = Instant::now();
        let mut c = MacroCapture::new(start);
        c.key(LINUX, KEY_A, true, start + ms(10));
        assert!(!c.tick(start + Duration::from_secs(299)));
        assert!(c.tick(start + MACRO_MAX_DURATION));
        assert_eq!(c.state(), RecordState::LimitReached);
        assert!(!c.tick(start + MACRO_MAX_DURATION), "reported once");
        c.key(LINUX, KEY_A, false, start + MACRO_MAX_DURATION);
        assert_eq!(c.len(), 1);
    }

    #[test]
    fn recording_stops_at_the_event_limit() {
        let start = Instant::now();
        let mut c = MacroCapture::new(start);
        for i in 0..MACRO_MAX_EVENTS / 2 {
            assert_eq!(c.state(), RecordState::Recording, "event {i}");
            c.key(LINUX, KEY_A, true, start);
            c.key(LINUX, KEY_A, false, start);
        }
        assert_eq!(c.len(), MACRO_MAX_EVENTS);
        assert_eq!(c.state(), RecordState::LimitReached);
    }

    #[test]
    fn unplayable_macros_are_disabled() {
        let mut p = profile();
        let mut long = saved("Long", &[]);
        long.steps = (0..=MACRO_MAX_EVENTS)
            .map(|i| MacroStep { code: "KeyA".into(), pressed: i % 2 == 0, delay_ms: 30 })
            .collect();
        p.macros = vec![saved("Odd", &[("Bogus", true)]), long, saved("Empty", &[])];
        assert!(playable_schedule(&p.macros[1]).is_none());
        assert!(p.macros[1].schedule().is_some(), "only the limit makes it unplayable");
        let macros = section(&keys_menu(&p), 2);
        assert_eq!(macros.n_items(), 3);
        for i in 0..3 {
            assert_eq!(action(&macros, i).as_deref(), Some("win.keys-unavailable"));
            assert_eq!(target(&macros, i), None);
        }
        let tip = |i| attr(&macros, i, "tooltip").and_then(|v| v.get::<String>());
        assert_eq!(tip(0).as_deref(), Some(UNAVAILABLE_TOOLTIP));
        assert_eq!(tip(1).as_deref(), Some("Too many events to play"));
    }

    #[test]
    fn starting_a_second_macro_stops_the_first_releases_first() {
        let first = saved("first", &[("ControlLeft", true), ("KeyC", true), ("KeyC", false), ("ControlLeft", false)]);
        let second = saved("second", &[("KeyB", true), ("KeyB", false)]);
        let mut playback = Playback::default();
        assert!(!playback.is_playing());
        assert!(playback.start(&first, first.schedule().unwrap()).is_empty());
        assert_eq!(playback.next_event(), Some(key("ControlLeft", true)));
        assert_eq!(playback.next_event(), Some(key("KeyC", true)));
        // What `Viewer::play_macro` sends, in order: the first macro's releases, then the second's steps.
        let mut sent = playback.start(&second, second.schedule().unwrap());
        while playback.next_delay().is_some() {
            sent.extend(playback.next_event());
        }
        assert_eq!(sent, vec![key("KeyC", false), key("ControlLeft", false), key("KeyB", true), key("KeyB", false)]);
        assert_eq!(playback.stop(), Some(vec![]));
        assert_eq!(playback.stop(), None);
    }

    #[test]
    fn stopping_mid_play_releases_every_held_key() {
        let m = saved("m", &[("ShiftLeft", true), ("KeyA", true), ("ControlLeft", true), ("KeyA", false)]);
        let mut playback = Playback::default();
        playback.start(&m, m.schedule().unwrap());
        for _ in 0..4 {
            playback.next_event();
        }
        assert_eq!(playback.stop(), Some(vec![key("ControlLeft", false), key("ShiftLeft", false)]));
        assert!(!playback.is_playing());
        assert_eq!(playback.next_event(), None);
    }

    #[test]
    fn deleting_the_playing_macro_stops_it() {
        let a = saved("a", &[("KeyA", true), ("KeyA", false)]);
        let b = saved("b", &[("KeyB", true), ("KeyB", false)]);
        let mut p = profile();
        p.macros = vec![a.clone(), b.clone()];
        let mut playback = Playback::default();
        playback.start(&b, b.schedule().unwrap());
        playback.next_event();
        rename_saved(&mut p, SavedKind::Macro, 0, "a", "other");
        assert_eq!(playback.stop_if_removed(&p.macros), None, "another macro's rename keeps it playing");
        delete_saved(&mut p, SavedKind::Macro, 0, "other");
        assert_eq!(playback.stop_if_removed(&p.macros), None, "another macro's deletion keeps it playing");
        delete_saved(&mut p, SavedKind::Macro, 0, "b");
        assert_eq!(playback.stop_if_removed(&p.macros), Some(vec![key("KeyB", false)]));
        assert!(!playback.is_playing());
    }

    #[test]
    fn renaming_the_playing_macro_stops_it() {
        let a = saved("a", &[("KeyA", true), ("KeyA", false)]);
        let twin = saved("twin", &[("KeyA", true), ("KeyA", false)]);
        let mut p = profile();
        p.macros = vec![a.clone(), twin];
        let mut playback = Playback::default();
        playback.start(&a, a.schedule().unwrap());
        playback.next_event();
        rename_saved(&mut p, SavedKind::Macro, 0, "a", "renamed");
        // A different entry with the same steps doesn't count as the playing one.
        assert_eq!(playback.stop_if_removed(&p.macros), Some(vec![key("KeyA", false)]));
        assert!(!playback.is_playing());
    }

    #[test]
    fn rename_and_delete_saved_entries() {
        let mut p = profile();
        add_shortcut(&mut p, "One", &["KeyA"]);
        add_shortcut(&mut p, "Two", &["KeyB"]);
        p.macros = vec![saved("M", &[("KeyA", true)])];
        rename_saved(&mut p, SavedKind::Shortcut, 1, "Two", "  Second ");
        rename_saved(&mut p, SavedKind::Shortcut, 0, "One", "   ");
        rename_saved(&mut p, SavedKind::Macro, 0, "M", "Mac");
        rename_saved(&mut p, SavedKind::Macro, 5, "M", "nope");
        assert_eq!(p.shortcuts.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["One", "Second"]);
        assert_eq!(p.macros[0].name, "Mac");
        delete_saved(&mut p, SavedKind::Shortcut, 0, "One");
        delete_saved(&mut p, SavedKind::Macro, 3, "Mac");
        assert_eq!(p.shortcuts.len(), 1);
        assert_eq!(p.shortcuts[0].name, "Second");
        assert_eq!(p.macros.len(), 1);
        delete_saved(&mut p, SavedKind::Macro, 0, "Mac");
        assert!(p.macros.is_empty());
    }

    #[test]
    fn a_stale_row_never_acts_on_another_entry() {
        let mut p = profile();
        add_shortcut(&mut p, "One", &["KeyA"]);
        add_shortcut(&mut p, "Two", &["KeyB"]);
        add_shortcut(&mut p, "Three", &["KeyC"]);
        // The rows were built for One (0), Two (1) and Three (2); One is deleted, and Three moves to index 1.
        delete_saved(&mut p, SavedKind::Shortcut, 0, "One");
        // Rows still holding the old indices: Two's row (index 1) now points at Three, Three's (2) at nothing.
        delete_saved(&mut p, SavedKind::Shortcut, 1, "Two");
        rename_saved(&mut p, SavedKind::Shortcut, 1, "Two", "x");
        delete_saved(&mut p, SavedKind::Shortcut, 2, "Three");
        rename_saved(&mut p, SavedKind::Shortcut, 2, "Three", "x");
        assert_eq!(p.shortcuts.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Two", "Three"]);
        // A refilled row (Three, now index 1) acts as expected.
        delete_saved(&mut p, SavedKind::Shortcut, 1, "Three");
        assert_eq!(p.shortcuts.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(), ["Two"]);
    }
}
