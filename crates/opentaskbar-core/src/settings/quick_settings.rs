//! Which buttons the Quick Settings chip offers, and in what order.

use super::{Deserialize, DockSettings, Serialize};

/// One button of the Quick Settings chip. A radio keeps its picker arrow beside it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum QuickSettingsModule {
    #[serde(rename = "WiFi")]
    Wifi,
    Ethernet,
    Bluetooth,
    NightLight,
    /// Bell with the unread count; opens the notification panel.
    Notifications,
    /// Opens the full panel. Always shown, because nothing else opens it.
    Panel,
}

/// The Quick Settings buttons from left to right.
pub type QuickSettingsOrder = [QuickSettingsModule; 6];

impl QuickSettingsModule {
    /// Every button in default order.
    pub const ALL: QuickSettingsOrder = [
        Self::Wifi,
        Self::Ethernet,
        Self::Bluetooth,
        Self::NightLight,
        Self::Notifications,
        Self::Panel,
    ];

    /// Stable identifier, the same one the stored order uses.
    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::Wifi => "WiFi",
            Self::Ethernet => "Ethernet",
            Self::Bluetooth => "Bluetooth",
            Self::NightLight => "NightLight",
            Self::Notifications => "Notifications",
            Self::Panel => "Panel",
        }
    }

    /// Locale key of the button's name.
    #[must_use]
    pub const fn label_key(self) -> &'static str {
        match self {
            Self::Wifi => "WiFi",
            Self::Ethernet => "Ethernet",
            Self::Bluetooth => "Bluetooth",
            Self::NightLight => "NightLight",
            Self::Notifications => "NotificationsTitle",
            Self::Panel => "QuickSettingsPanel",
        }
    }

    /// Segoe Fluent/MDL2 glyph of the button.
    #[must_use]
    pub const fn glyph(self) -> &'static str {
        match self {
            Self::Wifi => "\u{E701}",
            Self::Ethernet => "\u{E839}",
            Self::Bluetooth => "\u{E702}",
            Self::NightLight => "\u{E708}",
            Self::Notifications => "\u{EA8F}",
            Self::Panel => "\u{E76C}",
        }
    }

    /// Whether the user may take the button off the chip.
    #[must_use]
    pub const fn can_be_hidden(self) -> bool {
        !matches!(self, Self::Panel)
    }

    /// Completes a stored order so no button can be lost: repeats are dropped, and a missing
    /// button goes behind the one it follows by default, or to the end when there is none.
    pub(super) fn complete_order(stored: &[Self]) -> QuickSettingsOrder {
        let mut order: Vec<Self> = Vec::with_capacity(Self::ALL.len());
        for module in stored {
            if !order.contains(module) {
                order.push(*module);
            }
        }
        let mut before = None;
        for module in Self::ALL {
            if !order.contains(&module) {
                let at = order.iter().position(|entry| Some(*entry) == before);
                order.insert(at.map_or(order.len(), |at| at + 1), module);
            }
            before = Some(module);
        }
        std::array::from_fn(|index| order[index])
    }
}

impl DockSettings {
    /// Holds the hidden buttons, so one added by a later version starts out visible.
    pub const QUICK_SETTINGS_HIDDEN_SETTING: &str = "QuickSettingsHidden";
    /// Whether clicking the Wi-Fi or Bluetooth icon switches the radio.
    pub const QUICK_SETTINGS_RADIO_CLICK_SETTING: &str = "QuickSettingsRadioClickToggles";

    /// `true` (the default): clicking the Wi-Fi or Bluetooth icon switches the radio.
    /// `false`: the click opens its network or device list, so a stray click never drops
    /// the connection.
    #[must_use]
    pub fn quick_settings_radio_click_toggles(&self) -> bool {
        self.extra_bool(Self::QUICK_SETTINGS_RADIO_CLICK_SETTING, true)
    }

    pub fn set_quick_settings_radio_click_toggles(&mut self, toggles: bool) {
        self.set_extra_bool(Self::QUICK_SETTINGS_RADIO_CLICK_SETTING, toggles);
    }

    #[must_use]
    pub fn quick_settings_module_enabled(&self, module: QuickSettingsModule) -> bool {
        !module.can_be_hidden()
            || !self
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
        if let Some(from) = order.iter().position(|entry| *entry == module) {
            let to = if earlier {
                from.saturating_sub(1)
            } else {
                (from + 1).min(order.len() - 1)
            };
            order.swap(from, to);
            self.set_quick_settings_order(order);
        }
    }

    /// Buttons the chip shows right now: Ethernet only while a cable is connected, and then
    /// in place of Wi-Fi.
    #[must_use]
    pub fn visible_quick_settings_modules(
        &self,
        ethernet_connected: bool,
    ) -> Vec<QuickSettingsModule> {
        let ethernet =
            ethernet_connected && self.quick_settings_module_enabled(QuickSettingsModule::Ethernet);
        self.quick_settings_order()
            .into_iter()
            .filter(|module| match module {
                QuickSettingsModule::Wifi if ethernet => false,
                QuickSettingsModule::Ethernet => ethernet,
                _ => self.quick_settings_module_enabled(*module),
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::QuickSettingsModule::{Bluetooth, Ethernet, NightLight, Panel, Wifi};
    use super::*;

    /// The shown buttons, without the ones other tests cover.
    fn shown(settings: &DockSettings, ethernet: bool) -> Vec<QuickSettingsModule> {
        let mut modules = settings.visible_quick_settings_modules(ethernet);
        modules.retain(|module| *module != QuickSettingsModule::Notifications);
        modules
    }

    #[test]
    fn ethernet_takes_the_place_of_wifi_while_a_cable_is_connected() {
        let mut settings = DockSettings::default();
        assert_eq!(
            shown(&settings, false),
            [Wifi, Bluetooth, NightLight, Panel]
        );
        assert_eq!(
            shown(&settings, true),
            [Ethernet, Bluetooth, NightLight, Panel]
        );
        // Without the Ethernet button the cable changes nothing.
        settings.set_quick_settings_module_enabled(Ethernet, false);
        assert_eq!(shown(&settings, true), [Wifi, Bluetooth, NightLight, Panel]);
    }

    #[test]
    fn order_and_visibility_survive_a_settings_round_trip() {
        let mut settings = DockSettings::default();
        settings.move_quick_settings_module(NightLight, true);
        settings.set_quick_settings_module_enabled(Bluetooth, false);
        let json = serde_json::to_string(&settings).expect("serialize");
        let mut loaded: DockSettings = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(
            loaded.quick_settings_order(),
            settings.quick_settings_order()
        );
        assert_eq!(shown(&loaded, false), [Wifi, NightLight, Panel]);
        for module in QuickSettingsModule::ALL {
            loaded.set_quick_settings_module_enabled(module, false);
        }
        // The only way to the full panel cannot be hidden.
        assert_eq!(loaded.visible_quick_settings_modules(true), [Panel]);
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
    fn a_button_moves_one_step_and_stops_at_the_ends() {
        let mut settings = DockSettings::default();
        settings.move_quick_settings_module(Wifi, true);
        settings.move_quick_settings_module(Panel, false);
        assert_eq!(settings, DockSettings::default());
        settings.move_quick_settings_module(Wifi, false);
        assert_eq!(settings.quick_settings_order()[..2], [Ethernet, Wifi]);
        settings.move_quick_settings_module(Wifi, true);
        assert_eq!(settings, DockSettings::default());
    }
}
