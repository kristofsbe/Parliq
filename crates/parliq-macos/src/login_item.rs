//! Open at login (13 §3.3.4 Settings › General, ADR-106): `SMAppService.mainAppService`
//! registers the running agent's own bundle as a login item. Nothing is stored by Parliq:
//! the OS keeps the registration, and the user can switch it off in System Settings ›
//! General › Login Items too, so every read asks the OS.
//!
//! The registration names the bundle that called it, so the normal (`Parliq.app`) and
//! development (`Parliq Dev.app`) agents each have their own entry.

use objc2::rc::autoreleasepool;
use objc2_service_management::{SMAppService, SMAppServiceStatus};
use parliq_platform::{Autostart, AutostartState};

/// `SMAppService.mainAppService` for the running agent. **Thread:** any: the calls are
/// requests to the ServiceManagement daemon and hold no main-thread object.
#[derive(Clone, Copy, Debug, Default)]
pub struct LoginItem;

/// `NotFound` is what macOS 27 answers for a main app that was never registered (seen on
/// mini-m4 before the first `register`), so it reads as off; a real failure to find the
/// bundle surfaces as `register`'s error instead.
fn state_of(s: SMAppServiceStatus) -> AutostartState {
    match s {
        SMAppServiceStatus::Enabled => AutostartState::Enabled,
        SMAppServiceStatus::RequiresApproval => AutostartState::RequiresApproval,
        _ => AutostartState::Off,
    }
}

impl Autostart for LoginItem {
    fn state(&self) -> AutostartState {
        autoreleasepool(|_| {
            // SAFETY: class methods with no arguments; the service object is retained for
            // the duration of the call.
            let s = unsafe { SMAppService::mainAppService().status() };
            state_of(s)
        })
    }

    fn set_enabled(&self, on: bool) -> Result<AutostartState, String> {
        autoreleasepool(|_| {
            // SAFETY: as above; register/unregister report failure through the NSError.
            let service = unsafe { SMAppService::mainAppService() };
            let result = if on {
                unsafe { service.registerAndReturnError() }
            } else {
                unsafe { service.unregisterAndReturnError() }
            };
            let after = state_of(unsafe { service.status() });
            match result {
                Ok(()) => Ok(after),
                // Unregistering what isn't registered is "off" already, not a failure.
                Err(_) if !on && after == AutostartState::Off => Ok(after),
                Err(e) => Err(format!("{} (code {})", e.localizedDescription(), e.code())),
            }
        })
    }
}
