//! Microphone permission. macOS asks AVFoundation (TCC); other platforms
//! have no per-app prompt, so access is always granted there.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicAccess {
    Granted,
    Denied,
    Restricted,
    NotDetermined,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MicStep {
    Start,
    Ask,
    Explain { settings: bool },
}

/// Where System Settings shows the microphone privacy list.
pub const SETTINGS_URI: &str = "x-apple.systempreferences:com.apple.preference.security?Privacy_Microphone";

/// What the viewer does for a given permission state.
pub fn mic_step(a: MicAccess) -> MicStep {
    match a {
        MicAccess::Granted => MicStep::Start,
        MicAccess::NotDetermined => MicStep::Ask,
        MicAccess::Denied => MicStep::Explain { settings: true },
        MicAccess::Restricted => MicStep::Explain { settings: false },
    }
}

/// The current microphone permission, without asking.
#[cfg(target_os = "macos")]
pub fn status() -> MicAccess {
    mac::status()
}

/// Shows the system prompt; `done` runs once, on an arbitrary queue, with
/// the answer. The caller marshals it to the main loop.
#[cfg(target_os = "macos")]
pub fn request(done: impl FnOnce(bool) + Send + 'static) {
    mac::request(done)
}

#[cfg(not(target_os = "macos"))]
pub fn status() -> MicAccess {
    MicAccess::Granted
}

#[cfg(not(target_os = "macos"))]
pub fn request(done: impl FnOnce(bool) + Send + 'static) {
    done(true)
}

#[cfg(target_os = "macos")]
mod mac {
    use super::MicAccess;
    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2::{class, msg_send};
    use objc2_foundation::NSString;
    use std::sync::Mutex;

    #[link(name = "AVFoundation", kind = "framework")]
    unsafe extern "C" {
        static AVMediaTypeAudio: &'static NSString;
    }

    pub(super) fn status() -> MicAccess {
        // SAFETY: AVMediaTypeAudio is an immutable NSString constant exported
        // by AVFoundation (linked above); the class method takes an
        // AVMediaType (NSString *) and returns AVAuthorizationStatus (NSInteger).
        let code: isize =
            unsafe { msg_send![class!(AVCaptureDevice), authorizationStatusForMediaType: AVMediaTypeAudio] };
        match code {
            0 => MicAccess::NotDetermined,
            1 => MicAccess::Restricted,
            3 => MicAccess::Granted,
            _ => MicAccess::Denied,
        }
    }

    pub(super) fn request(done: impl FnOnce(bool) + Send + 'static) {
        let done = Mutex::new(Some(done));
        let block = RcBlock::new(move |granted: Bool| {
            let f = done.lock().ok().and_then(|mut slot| slot.take());
            if let Some(f) = f {
                f(granted.as_bool());
            }
        });
        // SAFETY: AVMediaTypeAudio is a valid NSString constant; the selector
        // takes an AVMediaType and a `void (^)(BOOL)` block and returns void.
        // AVFoundation copies the block, so it outlives this call.
        let _: () = unsafe {
            msg_send![
                class!(AVCaptureDevice),
                requestAccessForMediaType: AVMediaTypeAudio,
                completionHandler: &*block
            ]
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mic_step_covers_every_status() {
        assert_eq!(mic_step(MicAccess::Granted), MicStep::Start);
        assert_eq!(mic_step(MicAccess::NotDetermined), MicStep::Ask);
        assert_eq!(mic_step(MicAccess::Denied), MicStep::Explain { settings: true });
        assert_eq!(mic_step(MicAccess::Restricted), MicStep::Explain { settings: false });
    }
}
