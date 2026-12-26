//! Saved WLAN profiles: the document of a new one, and what may happen to those
//! already on this PC. No system calls.

use windows_sys::Win32::NetworkManagement::WiFi::*;

use super::connect::WifiPassword;
use super::wlan::ssid_bytes;

/// Security pair of a personal network as named by the WLAN profile schema.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ProfileSecurity {
    authentication: &'static str,
    encryption: &'static str,
}

impl ProfileSecurity {
    /// Tried in this order for a hidden network, whose security is unknown.
    pub(super) const HIDDEN: [Self; 2] = [
        Self {
            authentication: "WPA2PSK",
            encryption: "AES",
        },
        Self {
            authentication: "WPA3SAE",
            encryption: "AES",
        },
    ];

    /// `None` for security a passphrase (or no credential) cannot satisfy.
    pub(super) const fn from_dot11(
        auth: DOT11_AUTH_ALGORITHM,
        cipher: DOT11_CIPHER_ALGORITHM,
    ) -> Option<Self> {
        let authentication = match auth {
            DOT11_AUTH_ALGO_WPA_PSK => "WPAPSK",
            DOT11_AUTH_ALGO_RSNA_PSK => "WPA2PSK",
            DOT11_AUTH_ALGO_WPA3_SAE => "WPA3SAE",
            DOT11_AUTH_ALGO_OWE => "OWE",
            _ => return None,
        };
        Some(Self {
            authentication,
            encryption: if cipher == DOT11_CIPHER_ALGO_TKIP {
                "TKIP"
            } else {
                "AES"
            },
        })
    }

    pub(super) const fn needs_key(self) -> bool {
        !matches!(self.authentication.as_bytes(), b"OWE")
    }

    /// Schema key type for `password`, or `None` when no such key can exist.
    fn key_type(self, password: &str) -> Option<&'static str> {
        // A NUL would end the document early, and no escape exists for the others.
        if !password.chars().all(is_xml_char) {
            return None;
        }
        if self.authentication == "WPA3SAE" {
            return (!password.is_empty()).then_some("passPhrase");
        }
        if password.len() == 64 && password.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Some("networkKey");
        }
        (8..=63).contains(&password.len()).then_some("passPhrase")
    }
}

/// NUL-terminated WLAN profile document. It can hold a passphrase, so it is
/// wiped when dropped and never printed.
pub(super) struct ProfileXml(Vec<u16>);

impl Drop for ProfileXml {
    fn drop(&mut self) {
        for unit in &mut self.0 {
            // SAFETY: a valid, aligned element; volatile keeps the wipe from being elided.
            unsafe { std::ptr::from_mut(unit).write_volatile(0) };
        }
    }
}

impl ProfileXml {
    /// The document with its closing NUL.
    pub(super) fn units(&self) -> &[u16] {
        &self.0
    }

    /// `None` when `password` cannot be a key for this security type.
    pub(super) fn new(
        ssid: &DOT11_SSID,
        security: ProfileSecurity,
        password: &WifiPassword,
        hidden: bool,
    ) -> Option<Self> {
        let ssid = ssid_bytes(ssid);
        let mut name = String::new();
        push_xml_escaped(&display_name(ssid), |ch| name.push(ch));
        let hex = hex(ssid);
        let ProfileSecurity {
            authentication,
            encryption,
        } = security;
        let head = format!(
            "<?xml version=\"1.0\"?>\
             <WLANProfile xmlns=\"http://www.microsoft.com/networking/WLAN/profile/v1\">\
             <name>{name}</name>\
             <SSIDConfig><SSID><hex>{hex}</hex></SSID>\
             <nonBroadcast>{hidden}</nonBroadcast></SSIDConfig>\
             <connectionType>ESS</connectionType><connectionMode>auto</connectionMode>\
             <MSM><security><authEncryption>\
             <authentication>{authentication}</authentication>\
             <encryption>{encryption}</encryption><useOneX>false</useOneX>\
             </authEncryption>"
        );
        let (key_head, key_tail) = if security.needs_key() {
            let key_type = security.key_type(password.as_str())?;
            (
                format!(
                    "<sharedKey><keyType>{key_type}</keyType>\
                     <protected>false</protected><keyMaterial>"
                ),
                "</keyMaterial></sharedKey>",
            )
        } else {
            (String::new(), "")
        };
        let tail = "</security></MSM></WLANProfile>\0";
        // Reserved up front: growing would leave copies of the key behind. An
        // escaped character takes at most six units.
        let key_units = password.as_str().len() * 6;
        let mut units = Vec::with_capacity(
            head.len() + key_head.len() + key_units + key_tail.len() + tail.len(),
        );
        units.extend(head.encode_utf16());
        units.extend(key_head.encode_utf16());
        if security.needs_key() {
            push_xml_escaped(password.as_str(), |ch| {
                units.extend_from_slice(ch.encode_utf16(&mut [0; 2]));
            });
        }
        units.extend(key_tail.encode_utf16());
        units.extend(tail.encode_utf16());
        Some(Self(units))
    }
}

/// Characters that XML 1.0 can carry, without the control characters it allows.
/// Neither a name nor a key can be typed with those.
fn is_xml_char(ch: char) -> bool {
    !ch.is_control() && !matches!(ch, '\u{FFFE}' | '\u{FFFF}')
}

fn push_xml_escaped(text: &str, mut push: impl FnMut(char)) {
    for ch in text.chars() {
        let entity = match ch {
            '&' => "&amp;",
            '<' => "&lt;",
            '>' => "&gt;",
            '"' => "&quot;",
            '\'' => "&apos;",
            _ => {
                push(ch);
                continue;
            }
        };
        entity.chars().for_each(&mut push);
    }
}

fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789ABCDEF";
    bytes
        .iter()
        .flat_map(|byte| [byte >> 4, byte & 15])
        .map(|digit| char::from(DIGITS[usize::from(digit)]))
        .collect()
}

/// Name a profile for `ssid` gets: the network's own name, or its bytes in hex
/// when XML cannot carry that name.
fn display_name(ssid: &[u8]) -> String {
    let name = String::from_utf8_lossy(ssid);
    if name.chars().all(is_xml_char) {
        name.into_owned()
    } else {
        hex(ssid)
    }
}

/// [`display_name`] with a closing NUL.
pub(super) fn profile_name(ssid: &[u8]) -> Vec<u16> {
    display_name(ssid).encode_utf16().chain(Some(0)).collect()
}

/// What is saved under one profile name.
#[derive(PartialEq, Eq)]
pub(super) enum Stored {
    Nothing,
    /// The document with its closing NUL; a key in it is encrypted.
    Profile {
        xml: Vec<u16>,
        flags: u32,
    },
    /// It could not be read, so nothing may be concluded from it.
    Unknown,
}

/// Flags and overwrite permission for saving a proven profile for `ssid`. Only a
/// profile for this very network is replaced, because its key is outdated. For
/// any other one the service refuses the name.
pub(super) fn save_mode(stored: &Stored, ssid: &[u8]) -> (u32, bool) {
    match stored {
        Stored::Profile { xml, flags }
            if flags & WLAN_PROFILE_GROUP_POLICY == 0 && is_only_for(xml, ssid) =>
        {
            (flags & WLAN_PROFILE_USER, true)
        }
        _ => (0, false),
    }
}

/// Whether `ssid` is the one network of this profile document.
fn is_only_for(xml: &[u16], ssid: &[u8]) -> bool {
    let xml = String::from_utf16_lossy(xml);
    let mut networks = xml.split("<hex>").skip(1);
    networks
        .next()
        .and_then(|rest| rest.split_once("</hex>"))
        .is_some_and(|(listed, _)| listed.trim().eq_ignore_ascii_case(&hex(ssid)))
        && networks.next().is_none()
}

/// How to take back what a failed join did to the saved profile.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum Undo<'a> {
    Nothing,
    Delete,
    PutBack { xml: &'a [u16], flags: u32 },
}

pub(super) fn undo<'a>(before: &'a Stored, after: &Stored) -> Undo<'a> {
    // Policy profiles are read-only and come and go on their own.
    let is_policy = |flags: &u32| flags & WLAN_PROFILE_GROUP_POLICY != 0;
    match (before, after) {
        (Stored::Nothing, Stored::Profile { flags, .. }) if !is_policy(flags) => Undo::Delete,
        (Stored::Profile { xml, flags }, Stored::Nothing | Stored::Profile { .. })
            if before != after && !is_policy(flags) =>
        {
            Undo::PutBack {
                xml,
                flags: flags & WLAN_PROFILE_USER,
            }
        }
        _ => Undo::Nothing,
    }
}

#[cfg(test)]
mod tests {
    use super::super::wlan::ssid_from_name;
    use super::*;

    fn xml_text(xml: &ProfileXml) -> String {
        String::from_utf16(&xml.0).unwrap()
    }

    #[test]
    fn profile_document_escapes_the_name_and_the_key() {
        let ssid = ssid_from_name("A&B").unwrap();
        let password = WifiPassword::from("p<a>\"s's&1".to_owned());
        let xml = ProfileXml::new(&ssid, ProfileSecurity::HIDDEN[0], &password, true).unwrap();
        let text = xml_text(&xml);
        assert!(text.contains("<name>A&amp;B</name>"));
        assert!(text.contains("<hex>412642</hex>"));
        assert!(text.contains("<nonBroadcast>true</nonBroadcast>"));
        assert!(text.contains("<authentication>WPA2PSK</authentication>"));
        assert!(text.contains("<keyType>passPhrase</keyType>"));
        assert!(
            text.contains("<keyMaterial>p&lt;a&gt;&quot;s&apos;s&amp;1</keyMaterial>"),
            "escaped key"
        );
        assert!(text.ends_with("</WLANProfile>\0"));
        assert_eq!(text.matches('\0').count(), 1);
    }

    #[test]
    fn keys_that_cannot_exist_are_rejected_before_joining() {
        let [wpa2, wpa3] = ProfileSecurity::HIDDEN;
        assert_eq!(wpa2.key_type("short"), None);
        assert_eq!(wpa2.key_type("12345678"), Some("passPhrase"));
        assert_eq!(wpa2.key_type(&"a".repeat(63)), Some("passPhrase"));
        assert_eq!(wpa2.key_type(&"a".repeat(64)), Some("networkKey"));
        assert_eq!(wpa2.key_type(&"z".repeat(64)), None);
        assert_eq!(wpa3.key_type("short"), Some("passPhrase"));
        assert_eq!(wpa3.key_type(""), None);
    }

    #[test]
    fn key_that_xml_cannot_carry_is_rejected() {
        let ssid = ssid_from_name("Home").unwrap();
        for security in ProfileSecurity::HIDDEN {
            for key in [
                "pass\0word",
                "pass\u{1}word",
                "pass\nword",
                "pass\u{FFFF}word",
            ] {
                let password = WifiPassword::from(key.to_owned());
                assert!(ProfileXml::new(&ssid, security, &password, false).is_none());
            }
            let password = WifiPassword::from("pass word ş😀".to_owned());
            assert!(ProfileXml::new(&ssid, security, &password, false).is_some());
        }
    }

    #[test]
    fn name_that_xml_cannot_carry_is_replaced_by_its_bytes() {
        let ssid = ssid_from_name("A\0<\u{7}").unwrap();
        let password = WifiPassword::from("example-key".to_owned());
        let xml = ProfileXml::new(&ssid, ProfileSecurity::HIDDEN[0], &password, false).unwrap();
        let text = xml_text(&xml);
        assert!(text.contains("<name>41003C07</name>"));
        assert!(text.contains("<hex>41003C07</hex>"));
        assert_eq!(text.matches('\0').count(), 1);
        assert_eq!(
            profile_name(b"Home"),
            "Home\0".encode_utf16().collect::<Vec<_>>()
        );
        assert_eq!(
            profile_name(b"\0"),
            "00\0".encode_utf16().collect::<Vec<_>>()
        );
    }

    fn stored(xml: &str, flags: u32) -> Stored {
        Stored::Profile {
            xml: xml.encode_utf16().chain(Some(0)).collect(),
            flags,
        }
    }

    #[test]
    fn only_the_outdated_profile_of_the_same_network_is_replaced() {
        const HOME: &str = "<name>Home</name><SSID><hex>486f6D65</hex><name>Home</name></SSID>";
        const OTHER: &str = "<name>Home</name><SSID><hex>4F66</hex></SSID>";
        const BOTH: &str = "<name>Home</name><SSID><hex>486F6D65</hex></SSID>\
                            <SSID><hex>4F66</hex></SSID>";
        const NO_HEX: &str = "<name>Home</name><SSID><name>Home</name></SSID>";
        let create_only = (0, false);
        assert_eq!(save_mode(&stored(HOME, 0), b"Home"), (0, true));
        assert_eq!(
            save_mode(&stored(HOME, WLAN_PROFILE_USER), b"Home"),
            (WLAN_PROFILE_USER, true)
        );
        for kept in [
            stored(HOME, WLAN_PROFILE_GROUP_POLICY),
            stored(OTHER, 0),
            stored(BOTH, 0),
            stored(NO_HEX, 0),
            Stored::Nothing,
            Stored::Unknown,
        ] {
            assert_eq!(save_mode(&kept, b"Home"), create_only);
        }
    }

    #[test]
    fn own_document_is_recognised_as_the_same_network() {
        let ssid = ssid_from_name("Ağ & 1").unwrap();
        let password = WifiPassword::from("example-key".to_owned());
        let xml = ProfileXml::new(&ssid, ProfileSecurity::HIDDEN[0], &password, false).unwrap();
        assert!(is_only_for(xml.units(), ssid_bytes(&ssid)));
        assert!(!is_only_for(xml.units(), b"1"));
    }

    #[test]
    fn failed_join_leaves_the_saved_profiles_as_they_were() {
        let old = stored("old", WLAN_PROFILE_USER);
        let new = stored("new", 0);
        let policy = stored("policy", WLAN_PROFILE_GROUP_POLICY);
        let old_text: Vec<u16> = "old\0".encode_utf16().collect();
        let put_back = Undo::PutBack {
            xml: &old_text,
            flags: WLAN_PROFILE_USER,
        };
        assert_eq!(undo(&Stored::Nothing, &new), Undo::Delete);
        assert_eq!(undo(&old, &new), put_back);
        assert_eq!(undo(&old, &Stored::Nothing), put_back);
        for (before, after) in [
            (&old, &stored("old", WLAN_PROFILE_USER)),
            (&Stored::Nothing, &Stored::Nothing),
            (&Stored::Nothing, &policy),
            (&policy, &new),
            // Without knowing both states, the profile is not touched.
            (&Stored::Unknown, &new),
            (&old, &Stored::Unknown),
        ] {
            assert_eq!(undo(before, after), Undo::Nothing);
        }
    }

    #[test]
    fn enhanced_open_profile_carries_no_key() {
        let security =
            ProfileSecurity::from_dot11(DOT11_AUTH_ALGO_OWE, DOT11_CIPHER_ALGO_CCMP).unwrap();
        let ssid = ssid_from_name("Cafe").unwrap();
        let xml = ProfileXml::new(&ssid, security, &WifiPassword::default(), false).unwrap();
        let text = xml_text(&xml);
        assert!(text.contains("<authentication>OWE</authentication>"));
        assert!(!text.contains("sharedKey"));
    }

    #[test]
    fn enterprise_security_has_no_passphrase_profile() {
        for auth in [
            DOT11_AUTH_ALGO_WPA,
            DOT11_AUTH_ALGO_RSNA,
            DOT11_AUTH_ALGO_WPA3_ENT,
            DOT11_AUTH_ALGO_WPA3_ENT_192,
            DOT11_AUTH_ALGO_80211_SHARED_KEY,
        ] {
            assert_eq!(
                ProfileSecurity::from_dot11(auth, DOT11_CIPHER_ALGO_CCMP),
                None
            );
        }
    }
}
