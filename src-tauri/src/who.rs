//! Asks who is sitting at the computer, with what the system has for that:
//! Touch ID, Windows Hello or the password. Another
//! program can press a button on the screen, but it cannot pass this.

use dbguard_core::{Error, Result};

#[cfg(target_os = "macos")]
mod system {
    use std::{sync::mpsc, time::Duration};

    use block2::RcBlock;
    use objc2::runtime::Bool;
    use objc2_foundation::{NSError, NSString};
    use objc2_local_authentication::{LAContext, LAPolicy};

    /// Touch ID, an Apple Watch, or the password.
    const POLICY: LAPolicy = LAPolicy::DeviceOwnerAuthentication;

    pub fn available() -> bool {
        // SAFETY: plain calls on an object that only this thread uses.
        unsafe { LAContext::new().canEvaluatePolicy_error(POLICY).is_ok() }
    }

    /// Waits for the answer, so this must not run on the main thread.
    pub fn ask(reason: &str) -> bool {
        let (send, answer) = mpsc::channel();
        let reply = RcBlock::new(move |yes: Bool, _: *mut NSError| {
            let _ = send.send(yes.as_bool()); // nobody waits after the time limit
        });
        // SAFETY: the system copies the block, and `context` lives until the
        // answer is here. Letting go of it earlier closes the question.
        unsafe {
            let context = LAContext::new();
            context.evaluatePolicy_localizedReason_reply(
                POLICY,
                &NSString::from_str(reason),
                &reply,
            );
            let yes = answer.recv_timeout(Duration::from_secs(120));
            yes.unwrap_or(false)
        }
    }
}

/// Polkit shows the desktop's own window for the password.
#[cfg(target_os = "linux")]
mod system {
    use std::{path::Path, process::Command};

    const ACTION: &str = "app.dbguard.desktop.confirm";
    /// Comes with the installed packages. The AppImage has no place for it.
    const POLICY: &str = "/usr/share/polkit-1/actions/app.dbguard.desktop.policy";

    fn found(program: &str) -> bool {
        Path::new("/usr/bin").join(program).exists()
    }

    pub fn available() -> bool {
        found("pkexec") || (Path::new(POLICY).exists() && found("pkcheck"))
    }

    /// Number, start and user of this process, so that no other one can take
    /// its place while the question is open.
    fn this_process() -> Option<String> {
        use std::os::unix::fs::MetadataExt;
        let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
        // The name in brackets may hold spaces, so count from behind it.
        let start = stat.rsplit_once(')')?.1.split_whitespace().nth(19)?;
        let user = std::fs::metadata("/proc/self").ok()?.uid();
        Some(format!("{},{start},{user}", std::process::id()))
    }

    /// Waits for the answer, so this must not run on the main thread.
    pub fn ask(_: &str) -> bool {
        let mut question = if Path::new(POLICY).exists() && found("pkcheck") {
            let Some(process) = this_process() else {
                return false;
            };
            let mut check = Command::new("/usr/bin/pkcheck");
            check
                .args(["--action-id", ACTION, "--allow-user-interaction"])
                .args(["--process", &process]);
            check
        } else {
            // Asks for an administrator and then does nothing.
            let mut nothing = Command::new("/usr/bin/pkexec");
            nothing.args(["--disable-internal-agent", "/usr/bin/true"]);
            nothing
        };
        dbguard_core::outside::clean(&mut question);
        question.output().is_ok_and(|o| o.status.success())
    }
}

/// Windows Hello: face, finger or PIN.
#[cfg(windows)]
mod system {
    use windows::{
        Security::Credentials::UI::{
            UserConsentVerificationResult, UserConsentVerifier, UserConsentVerifierAvailability,
        },
        Win32::{
            System::WinRT::IUserConsentVerifierInterop,
            UI::WindowsAndMessaging::GetForegroundWindow,
        },
        core::{HSTRING, factory},
    };
    use windows_future::IAsyncOperation;

    pub fn available() -> bool {
        UserConsentVerifier::CheckAvailabilityAsync()
            .and_then(|answer| answer.join())
            .is_ok_and(|a| a == UserConsentVerifierAvailability::Available)
    }

    /// Waits for the answer, so this must not run on the main thread.
    pub fn ask(reason: &str) -> bool {
        let question = HSTRING::from(format!("DBGuard is trying to {reason}"));
        let answer = || -> windows::core::Result<UserConsentVerificationResult> {
            let verifier = factory::<UserConsentVerifier, IUserConsentVerifierInterop>()?;
            // SAFETY: plain calls. The window is ours, because its button was
            // just pressed, and the question only appears in front of it.
            let answer: IAsyncOperation<UserConsentVerificationResult> = unsafe {
                verifier.RequestVerificationForWindowAsync(GetForegroundWindow(), &question)?
            };
            answer.join()
        };
        answer().is_ok_and(|a| a == UserConsentVerificationResult::Verified)
    }
}

/// Whether to ask now. If the user wants the question and it cannot be asked,
/// the answer is no: a check that fails must never count as passed.
pub fn must_ask(wanted: bool, available: bool) -> Result<bool> {
    match (wanted, available) {
        (true, false) => Err(Error::Blocked(
            if cfg!(target_os = "macos") {
                "DBGuard has to ask who you are first, but this Mac cannot do that right now. Set \
                 a login password in System Settings, or open the lid if Touch ID is behind it, \
                 and try again. Nothing was changed."
            } else if cfg!(windows) {
                "DBGuard has to ask who you are first, and needs Windows Hello for that. Set it up \
                 in the Windows settings under Accounts, Sign-in options. A PIN is enough. Nothing \
                 was changed."
            } else {
                "DBGuard has to ask who you are first, and needs polkit for that. Most desktops \
                 have it. Install it and try again. Nothing was changed."
            }
            .into(),
        )),
        (wanted, _) => Ok(wanted),
    }
}

/// False on a computer without a password, where there is nothing to ask for.
pub fn available() -> bool {
    system::available()
}

/// macOS shows this as "DBGuard is trying to `reason`".
pub async fn ask(reason: String) -> Result<()> {
    let yes = tauri::async_runtime::spawn_blocking(move || system::ask(&reason))
        .await
        .unwrap_or(false);
    match yes {
        true => Ok(()),
        false => Err(Error::Blocked(
            "You did not confirm that it is you, so nothing was changed.".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::must_ask;

    #[test]
    fn a_question_that_cannot_be_asked_is_a_no() {
        assert!(must_ask(true, true).unwrap());
        assert!(must_ask(true, false).is_err());
        assert!(!must_ask(false, true).unwrap());
        assert!(!must_ask(false, false).unwrap());
    }
}
