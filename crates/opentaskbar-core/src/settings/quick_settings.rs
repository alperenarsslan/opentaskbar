//! Which quick toggles the Quick Settings chip offers, and in what order.

use super::DockSettings;

/// One toggle of the Quick Settings chip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QuickSettingsModule {
    Wifi,
    Ethernet,
    Bluetooth,
    NightLight,
    /// Bell with the unread count; opens the notification panel.
    Notifications,
}

impl QuickSettingsModule {
    /// Every module in default order.
    pub const ALL: [Self; 5] = [
        Self::Wifi,
        Self::Ethernet,
        Self::Bluetooth,
        Self::NightLight,
        Self::Notifications,
    ];

    /// Stable identifier stored in the settings file.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Wifi => "Wifi",
            Self::Ethernet => "Ethernet",
            Self::Bluetooth => "Bluetooth",
            Self::NightLight => "NightLight",
            Self::Notifications => "Notifications",
        }
    }

    /// Locale key of the module's name.
    #[must_use]
    pub const fn label_key(self) -> &'static str {
        match self {
            Self::Wifi => "WiFi",
            Self::Ethernet => "Ethernet",
            Self::Bluetooth => "Bluetooth",
            Self::NightLight => "NightLight",
            Self::Notifications => "NotificationsTitle",
        }
    }

    /// Segoe Fluent/MDL2 glyph of the module.
    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Wifi => "\u{E701}",
            Self::Ethernet => "\u{E839}",
            Self::Bluetooth => "\u{E702}",
            Self::NightLight => "\u{E708}",
            Self::Notifications => "\u{EA8F}",
        }
    }

    fn from_id(id: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|module| module.id().eq_ignore_ascii_case(id))
    }
}

impl DockSettings {
    pub const QUICK_SETTINGS_ORDER_SETTING: &str = "QuickSettingsOrder";
    /// Holds the disabled modules, so one added by a later version starts out enabled.
    pub const QUICK_SETTINGS_HIDDEN_SETTING: &str = "QuickSettingsHidden";
    /// Whether clicking the Wi-Fi or Bluetooth icon switches the radio.
    pub const QUICK_SETTINGS_RADIO_CLICK_SETTING: &str = "QuickSettingsRadioClickToggles";

    /// `true` (the default): clicking the Wi-Fi or Bluetooth icon switches the radio.
    /// `false`: the click opens its network or device list instead, so a stray click
    /// never drops the connection.
    #[must_use]
    pub fn quick_settings_radio_click_toggles(&self) -> bool {
        self.extra_bool(Self::QUICK_SETTINGS_RADIO_CLICK_SETTING, true)
    }

    pub fn set_quick_settings_radio_click_toggles(&mut self, toggles: bool) {
        self.set_extra_bool(Self::QUICK_SETTINGS_RADIO_CLICK_SETTING, toggles);
    }

    /// Every module in the user's order. Unknown ids are skipped and missing modules follow
    /// in default order.
    #[must_use]
    pub fn quick_settings_order(&self) -> Vec<QuickSettingsModule> {
        let mut order: Vec<_> = self
            .extra_string_list(Self::QUICK_SETTINGS_ORDER_SETTING)
            .iter()
            .filter_map(|id| QuickSettingsModule::from_id(id))
            .collect();
        for module in QuickSettingsModule::ALL {
            if !order.contains(&module) {
                order.push(module);
            }
        }
        order
    }

    #[must_use]
    pub fn quick_settings_module_enabled(&self, module: QuickSettingsModule) -> bool {
        !self
            .extra_string_list(Self::QUICK_SETTINGS_HIDDEN_SETTING)
            .iter()
            .any(|id| id.eq_ignore_ascii_case(module.id()))
    }

    pub fn set_quick_settings_module_enabled(
        &mut self,
        module: QuickSettingsModule,
        enabled: bool,
    ) {
        let mut hidden = self.extra_string_list(Self::QUICK_SETTINGS_HIDDEN_SETTING);
        hidden.retain(|id| !id.eq_ignore_ascii_case(module.id()));
        if !enabled {
            hidden.push(module.id().to_owned());
        }
        self.set_extra_string_list(Self::QUICK_SETTINGS_HIDDEN_SETTING, hidden);
    }

    /// Swaps `module` with the one before (`earlier`) or after it; a no-op at either end.
    pub fn move_quick_settings_module(&mut self, module: QuickSettingsModule, earlier: bool) {
        let mut order = self.quick_settings_order();
        let Some(from) = order.iter().position(|entry| *entry == module) else {
            return;
        };
        let to = if earlier {
            from.checked_sub(1)
        } else {
            Some(from + 1).filter(|to| *to < order.len())
        };
        let Some(to) = to else {
            return;
        };
        order.swap(from, to);
        self.set_extra_string_list(
            Self::QUICK_SETTINGS_ORDER_SETTING,
            order.iter().map(|entry| entry.id().to_owned()).collect(),
        );
    }

    /// Modules the chip shows right now: Ethernet only while a cable is connected, and then
    /// in place of Wi-Fi.
    #[must_use]
    pub fn visible_quick_settings_modules(
        &self,
        ethernet_connected: bool,
    ) -> Vec<QuickSettingsModule> {
        let ethernet =
            ethernet_connected && self.quick_settings_module_enabled(QuickSettingsModule::Ethernet);
        let mut modules = self.quick_settings_order();
        modules.retain(|module| {
            self.quick_settings_module_enabled(*module)
                && match module {
                    QuickSettingsModule::Wifi => !ethernet,
                    QuickSettingsModule::Ethernet => ethernet,
                    QuickSettingsModule::Bluetooth
                    | QuickSettingsModule::NightLight
                    | QuickSettingsModule::Notifications => true,
                }
        });
        modules
    }
}

#[cfg(test)]
mod tests {
    use super::QuickSettingsModule::{Bluetooth, Ethernet, NightLight, Notifications, Wifi};
    use super::*;

    #[test]
    fn ethernet_takes_the_place_of_wifi_while_a_cable_is_connected() {
        let mut settings = DockSettings::default();
        assert_eq!(
            settings.visible_quick_settings_modules(false),
            [Wifi, Bluetooth, NightLight, Notifications]
        );
        assert_eq!(
            settings.visible_quick_settings_modules(true),
            [Ethernet, Bluetooth, NightLight, Notifications]
        );
        // Without the Ethernet module the cable changes nothing.
        settings.set_quick_settings_module_enabled(Ethernet, false);
        assert_eq!(
            settings.visible_quick_settings_modules(true),
            [Wifi, Bluetooth, NightLight, Notifications]
        );
    }

    #[test]
    fn order_and_visibility_survive_a_settings_round_trip() {
        let mut settings = DockSettings::default();
        settings.move_quick_settings_module(NightLight, true);
        settings.move_quick_settings_module(Wifi, true);
        settings.set_quick_settings_module_enabled(Bluetooth, false);
        let json = serde_json::to_string(&settings).expect("serialize");
        let mut loaded: DockSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(
            loaded.quick_settings_order(),
            [Wifi, Ethernet, NightLight, Bluetooth, Notifications]
        );
        assert_eq!(
            loaded.visible_quick_settings_modules(false),
            [Wifi, NightLight, Notifications]
        );
        for module in QuickSettingsModule::ALL {
            loaded.set_quick_settings_module_enabled(module, false);
        }
        assert_eq!(loaded.visible_quick_settings_modules(true), []);
    }

    #[test]
    fn radio_clicks_toggle_until_turned_off_and_the_choice_is_saved() {
        let mut settings = DockSettings::default();
        assert!(settings.quick_settings_radio_click_toggles());
        settings.set_quick_settings_radio_click_toggles(false);
        let json = serde_json::to_string(&settings).expect("serialize");
        let loaded: DockSettings = serde_json::from_str(&json).expect("deserialize");
        assert!(!loaded.quick_settings_radio_click_toggles());
    }

    #[test]
    fn unknown_and_missing_modules_keep_the_stored_order_usable() {
        let mut settings = DockSettings::default();
        settings.extra.insert(
            DockSettings::QUICK_SETTINGS_ORDER_SETTING.to_owned(),
            serde_json::json!(["nightlight", "FromTheFuture", 7, "NightLight"]),
        );
        assert_eq!(
            settings.quick_settings_order(),
            [NightLight, Wifi, Ethernet, Bluetooth, Notifications]
        );
    }
}
