//! An AppImage points its own program at the libraries it brings along. Other
//! programs, such as `mysqld` or `gcloud`, would inherit that and break.

use std::{
    ffi::{OsStr, OsString},
    process::Command,
};

/// Lets a program see the system as if it had not been started by an AppImage.
pub fn clean(command: &mut Command) {
    let Some(folder) = std::env::var_os("APPDIR").filter(|f| !f.is_empty()) else {
        return;
    };
    for (name, value) in std::env::vars_os() {
        match without(&value, &folder) {
            Some(rest) if rest.is_empty() => command.env_remove(name),
            Some(rest) => command.env(name, rest),
            None => continue,
        };
    }
}

/// What remains of a list of places without those inside `folder`. `None`
/// means that there is nothing to change.
fn without(value: &OsStr, folder: &OsStr) -> Option<OsString> {
    let (value, folder) = (value.to_str()?, folder.to_str()?);
    if !value.contains(folder) {
        return None;
    }
    let kept: Vec<&str> = value
        .split(':')
        .filter(|place| !place.is_empty() && !place.starts_with(folder))
        .collect();
    Some(kept.join(":").into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leaves_only_places_of_the_system() {
        let rest = |v: &str| without(v.as_ref(), "/tmp/.mount_a".as_ref());
        let path = "/tmp/.mount_a/usr/bin/:/home/me/bin:/usr/bin";
        assert_eq!(rest(path), Some("/home/me/bin:/usr/bin".into()));
        assert_eq!(rest("/tmp/.mount_a/usr/lib/:"), Some("".into()));
        assert_eq!(rest("/usr/bin"), None);
    }
}
