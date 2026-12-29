//! Windows startup approval. Task Manager and Settings can disable a Run entry
//! without deleting it, so the Run key alone cannot tell whether the app really
//! starts at login.
use std::borrow::Cow;
use winreg::{
    enums::{RegType, HKEY_CURRENT_USER, KEY_READ, KEY_SET_VALUE},
    RegKey, RegValue,
};
const PATH: &str = r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
fn open(access: u32) -> std::io::Result<RegKey> {
    RegKey::predef(HKEY_CURRENT_USER).open_subkey_with_flags(PATH, access)
}
fn normalize(name: &str) -> String {
    name.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}
// Touch only this app's own entry; other startup values keep their state.
fn find(key: &RegKey, name: &str) -> Option<(String, Vec<u8>)> {
    let want = normalize(name);
    if want.is_empty() {
        return None;
    }
    for (entry, _) in key.enum_values().flatten() {
        if !normalize(&entry).starts_with(&want) {
            continue;
        }
        if let Ok(value) = key.get_raw_value(&entry) {
            return Some((entry, value.bytes.into_owned()));
        }
    }
    None
}
// 0x02 and 0x03 mark an entry that Windows will skip at login.
pub fn blocked(name: &str) -> bool {
    open(KEY_READ)
        .ok()
        .and_then(|k| find(&k, name))
        .is_some_and(|(_, bytes)| matches!(bytes.first().copied(), Some(2 | 3)))
}
// 0x06 is the marker Task Manager writes for an allowed entry.
pub fn allow(name: &str) {
    let Ok(key) = open(KEY_READ | KEY_SET_VALUE) else {
        return;
    };
    let Some((entry, _)) = find(&key, name) else {
        return;
    };
    let value = RegValue {
        bytes: Cow::Owned(vec![6, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
        vtype: RegType::REG_BINARY,
    };
    let _ = key.set_raw_value(&entry, &value);
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn app_name_matches_both_separators() {
        assert_eq!(normalize("CapySwitch Plus"), normalize("capyswitch-plus"));
        assert!(normalize("CapySwitch Plus").starts_with(&normalize("capyswitch-plus")));
        assert!(normalize("-").is_empty());
    }
}
