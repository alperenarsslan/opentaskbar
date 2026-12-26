//! Deterministic, isolated fixture seeders used ONLY by Preview Studio
//! (`OpenTaskBar.exe --preview`) and its offscreen renderer.
//!
//! Nothing in the live dock, Dynamic Island, or background telemetry workers
//! calls this module. No OS power requests, network requests, or disk writes
//! are performed when seeding a preview runtime.

use std::sync::{Arc, Mutex};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use opentaskbar_core::i18n as loc;
use opentaskbar_core::settings::DockSettings;
use opentaskbar_widgets::media_ambient::sample_preview_artwork;
use opentaskbar_widgets::telemetry::{
    self, AnalyticsDailyPoint, AnalyticsSnapshot, BluetoothBatteryDevice, BluetoothDeviceKind,
    KickChannelStatus, PrayerCache, PrayerDay, TimelineStatus, TwitchChannelStatus,
    WeatherHourlyPoint, WeatherKind,
};

use crate::{WidgetRuntime, awake};

/// Returns a cloned `DockSettings` suitable for isolated previews with Prayer,
/// Weather, Twitch, and Kick configured when the user has not set them up yet.
#[must_use]
pub fn preview_studio_settings(source: &DockSettings) -> DockSettings {
    let mut settings = source.clone();
    if settings.weather_city.trim().is_empty() {
        "Ankara".clone_into(&mut settings.weather_city);
    }
    if settings.prayer_country.trim().is_empty() {
        "TR".clone_into(&mut settings.prayer_country);
    }
    if settings.prayer_city.trim().is_empty() {
        "Ankara".clone_into(&mut settings.prayer_city);
    }
    if settings.prayer_method.is_none() {
        settings.prayer_method = Some(13);
    }
    if !settings.is_widget_enabled("prayer") {
        settings.set_widget_enabled("prayer", true);
    }
    settings
}

/// Deterministic clear-sky Ankara weather cache with hourly and 3-day forecast.
#[must_use]
pub fn sample_weather_cache(settings: &DockSettings) -> telemetry::WeatherCache {
    let city = if settings.weather_city.trim().is_empty() {
        "Ankara".to_owned()
    } else {
        settings.weather_city.clone()
    };
    telemetry::WeatherCache {
        requested_city: city.clone(),
        city,
        temp_c: "22°C".to_owned(),
        temp_c_val: Some(22.0),
        condition: loc::t(loc::Key::WeatherClear).to_owned(),
        is_rain: false,
        kind: WeatherKind::Clear,
        feels_like: "21°C".to_owned(),
        feels_like_c_val: Some(21.0),
        humidity: "44%".to_owned(),
        wind: "12 km/h".to_owned(),
        wind_kmh_val: Some(12.0),
        today_range: "24° / 14°".to_owned(),
        today_hi_c: Some(24.0),
        today_lo_c: Some(14.0),
        forecast_days: vec![
            (
                "Yar".to_owned(),
                loc::t(loc::Key::WeatherClear).to_owned(),
                "25° / 15°".to_owned(),
            ),
            (
                "Pzt".to_owned(),
                loc::t(loc::Key::WeatherCloudy).to_owned(),
                "20° / 12°".to_owned(),
            ),
            (
                "Sal".to_owned(),
                loc::t(loc::Key::WeatherRain).to_owned(),
                "17° / 10°".to_owned(),
            ),
        ],
        forecast_hi_lo_c: vec![
            (Some(25.0), Some(15.0)),
            (Some(20.0), Some(12.0)),
            (Some(17.0), Some(10.0)),
        ],
        forecast_kinds: vec![WeatherKind::Clear, WeatherKind::Cloudy, WeatherKind::Rain],
        hourly: vec![
            WeatherHourlyPoint {
                hour_label: "15:00".to_owned(),
                temp_c: 22.0,
                kind: WeatherKind::Clear,
                precip_prob: Some(0),
            },
            WeatherHourlyPoint {
                hour_label: "16:00".to_owned(),
                temp_c: 23.0,
                kind: WeatherKind::Clear,
                precip_prob: Some(5),
            },
            WeatherHourlyPoint {
                hour_label: "17:00".to_owned(),
                temp_c: 21.0,
                kind: WeatherKind::Cloudy,
                precip_prob: Some(10),
            },
            WeatherHourlyPoint {
                hour_label: "18:00".to_owned(),
                temp_c: 19.0,
                kind: WeatherKind::Cloudy,
                precip_prob: Some(15),
            },
            WeatherHourlyPoint {
                hour_label: "19:00".to_owned(),
                temp_c: 17.0,
                kind: WeatherKind::Cloudy,
                precip_prob: Some(20),
            },
            WeatherHourlyPoint {
                hour_label: "20:00".to_owned(),
                temp_c: 15.0,
                kind: WeatherKind::Clear,
                precip_prob: Some(5),
            },
        ],
        utc_offset_secs: Some(3 * 3600),
        fetch_failed: false,
        wmo_code: Some(0),
        last_fetch: Some(Instant::now()),
        loading: false,
        geocoded_place: None,
    }
}

/// Builds a valid two-day `PrayerCache` anchored to the current UTC date so
/// prayer period resolution and countdowns always succeed in Preview Studio.
#[must_use]
pub fn sample_prayer_cache(settings: &DockSettings) -> PrayerCache {
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0_i64, |d| d.as_secs() as i64);
    let offset_min: i16 = 180;
    let local_days = (now_secs + i64::from(offset_min) * 60).div_euclid(86_400);
    let make_day = |day_offset: i64| -> PrayerDay {
        let day = local_days + day_offset;
        let (y, m, d) = opentaskbar_core::civil_from_days(day);
        let date_str = format!("{y:04}-{m:02}-{d:02}");
        let base_utc_min = day * 1440 - i64::from(offset_min);
        PrayerDay {
            d: date_str,
            u: [
                base_utc_min + 6 * 60 + 25,  // Fajr
                base_utc_min + 7 * 60 + 52,  // Sunrise
                base_utc_min + 12 * 60 + 56, // Dhuhr
                base_utc_min + 15 * 60 + 24, // Asr
                base_utc_min + 17 * 60 + 46, // Maghrib
                base_utc_min + 19 * 60 + 8,  // Isha
            ],
            o: [offset_min; 6],
        }
    };
    let (cc, city) = settings.prayer_location().unwrap_or(("TR", "Ankara"));
    let key = telemetry::PrayerRefreshKey::new(cc, city, settings.prayer_method_id());
    PrayerCache {
        v: telemetry::PRAYER_CACHE_VERSION,
        cc: key.country,
        city: key.city,
        m: key.method,
        tz: "Europe/Istanbul".to_owned(),
        days: [make_day(0), make_day(1)],
    }
}

/// Seeds an isolated `WidgetRuntime` with deterministic fixtures for every
/// atmosphere- and telemetry-backed widget so Preview Studio displays complete
/// surfaces without polling hardware, network, or OS power APIs.
pub fn seed_preview_studio_runtime(runtime: &mut WidgetRuntime, settings: &DockSettings) {
    let now = Instant::now();

    // System stats
    runtime.cpu_pct = 24;
    runtime.ram_pct = 50;
    runtime.gpu_pct = 37;
    runtime.gpu_temp_c = Some(68);
    runtime.gpu_samples = 2;
    "4g 12s 34d".clone_into(&mut runtime.stats_uptime);

    // Weather
    if let Ok(mut weather) = runtime.weather.lock() {
        *weather = sample_weather_cache(settings);
    }

    // Prayer
    if let Ok(mut prayer) = runtime.prayer.lock() {
        prayer.cache = Some(sample_prayer_cache(settings));
    }

    // Media (uses the bundled deterministic preview artwork)
    if let Ok(mut media) = runtime.media_session.lock() {
        "Midnight Drive".clone_into(&mut media.title);
        loc::t(loc::Key::WidgetPreviewSampleData).clone_into(&mut media.artist);
        media.playing = true;
        media.position_secs = 84;
        media.duration_secs = 222;
        media.position_secs_f64 = 84.0;
        media.duration_secs_f64 = 222.0;
        media.can_seek = true;
        media.timeline_status = TimelineStatus::Ready;
        media.cover_pixels = Some(sample_preview_artwork());
        media.artwork_revision = 1;
        media.fetched_at = Some(now);
    }

    // Keep Awake (in-memory session only: never calls SetThreadExecutionState)
    let awake_session = Arc::new(Mutex::new(awake::AwakeSession::default()));
    if let Ok(mut session) = awake_session.lock() {
        session.start(90, now);
    }
    runtime.awake = awake::AwakeController::with_shared_session(awake_session);

    // Focus, Stopwatch, Countdown, Audio
    runtime.focus.with_mut(|focus| {
        focus.running = true;
        focus.remaining_secs = 18 * 60 + 45;
        focus.sessions_completed = 1;
    });
    runtime.focus_running = true;
    runtime.focus_remaining_secs = 18 * 60 + 45;
    runtime.focus_completed = 1;

    runtime.stopwatch_running = true;
    runtime.stopwatch_secs = 154;
    runtime.stopwatch_cs = 56;
    runtime.stopwatch_laps = vec![(48, 20), (102, 40), (154, 56)];

    runtime.countdown_running = true;
    runtime.countdown_total_secs = 900;
    runtime.countdown_remaining_secs = 558;

    runtime.audio_vol = 64;
    runtime.audio_muted = false;

    // Wireless battery
    if let Ok(mut bt) = runtime.bt_battery.lock() {
        bt.devices = vec![
            BluetoothBatteryDevice {
                id: "preview-mouse".to_owned(),
                name: loc::t("WirelessBatterySampleMouse").to_owned(),
                percent: 84,
                kind: BluetoothDeviceKind::Mouse,
                source_label: "HID++".to_owned(),
                charging: false,
                stale: false,
                connected: true,
                sampled_at: Some(now),
                secondary_level: None,
            },
            BluetoothBatteryDevice {
                id: "preview-bt".to_owned(),
                name: loc::t("WirelessBatterySampleEarbuds").to_owned(),
                percent: 76,
                kind: BluetoothDeviceKind::Headphones,
                source_label: "BLE GATT".to_owned(),
                charging: true,
                stale: false,
                connected: true,
                sampled_at: Some(now),
                secondary_level: None,
            },
            BluetoothBatteryDevice {
                id: "preview-keyboard".to_owned(),
                name: loc::t("WirelessBatterySampleKeyboard").to_owned(),
                percent: 16,
                kind: BluetoothDeviceKind::Keyboard,
                source_label: "BLE GATT".to_owned(),
                charging: false,
                stale: false,
                connected: true,
                sampled_at: Some(now),
                secondary_level: None,
            },
        ];
        bt.last_fetch = Some(now);
        bt.revision = 1;
    }

    // Twitch & Kick live streams
    if let Ok(mut twitch) = runtime.twitch.lock() {
        twitch.channels = vec![
            TwitchChannelStatus {
                login: "denizplays".to_owned(),
                display_name: "DenizPlays".to_owned(),
                is_live: true,
                title: "Gece Yayını".to_owned(),
                game_name: "Rust".to_owned(),
                viewers: 2_418,
                viewers_unknown: false,
                followers: Some(48_240),
                started_at_unix: None,
            },
            TwitchChannelStatus {
                login: "atolye".to_owned(),
                display_name: "Atölye".to_owned(),
                is_live: false,
                title: String::new(),
                game_name: String::new(),
                viewers: 0,
                viewers_unknown: false,
                followers: Some(12_100),
                started_at_unix: None,
            },
        ];
        twitch.last_fetch = Some(now);
    }
    if let Ok(mut kick) = runtime.kick.lock() {
        kick.channels = vec![KickChannelStatus {
            slug: "eceatolye".to_owned(),
            display_name: "EceAtölye".to_owned(),
            is_live: true,
            title: "Canlı Tasarım".to_owned(),
            category_name: "Just Chatting".to_owned(),
            viewers: 384,
            viewers_unknown: false,
            followers: Some(12_680),
            started_at_unix: None,
        }];
        kick.last_fetch = Some(now);
    }

    // Developer analytics (Plausible, DataFast, Dub)
    if let Ok(mut analytics) = runtime.analytics.lock() {
        let make_daily = |values: &[u64]| -> Vec<AnalyticsDailyPoint> {
            values
                .iter()
                .enumerate()
                .map(|(idx, &count)| AnalyticsDailyPoint {
                    date: format!("2026-12-{:02}", 20 + idx),
                    count,
                })
                .collect()
        };
        analytics.providers.insert(
            "dev_plausible",
            AnalyticsSnapshot {
                primary_count: Some(8_240),
                secondary_count: Some(14_620),
                trend_pct: Some(16.4),
                secondary_trend_pct: Some(11.2),
                daily: make_daily(&[980, 1_120, 1_040, 1_260, 1_180, 1_310, 1_350]),
                sources: vec![
                    ("GitHub".to_owned(), 3_420),
                    ("Direct".to_owned(), 2_890),
                    ("X".to_owned(), 1_120),
                ],
                last_fetched: Some(now),
                ..Default::default()
            },
        );
        analytics.providers.insert(
            "dev_datafast",
            AnalyticsSnapshot {
                primary_count: Some(4_080),
                secondary_count: Some(192),
                trend_pct: Some(32.1),
                secondary_trend_pct: Some(18.5),
                daily: make_daily(&[420, 510, 490, 620, 640, 690, 710]),
                sources: vec![
                    ("Google".to_owned(), 1_840),
                    ("GitHub".to_owned(), 1_210),
                    ("Direct".to_owned(), 640),
                ],
                last_fetched: Some(now),
                ..Default::default()
            },
        );
        analytics.providers.insert(
            "dev_dub",
            AnalyticsSnapshot {
                primary_count: Some(3_920),
                secondary_count: Some(84),
                trend_pct: Some(9.2),
                secondary_trend_pct: Some(4.0),
                daily: make_daily(&[480, 520, 540, 590, 560, 610, 620]),
                sources: vec![
                    ("otb.dev/dl".to_owned(), 1_960),
                    ("otb.dev/docs".to_owned(), 1_120),
                    ("otb.dev/gh".to_owned(), 840),
                ],
                last_fetched: Some(now),
                ..Default::default()
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sample_prayer_cache_builds_two_valid_days() {
        let settings = preview_studio_settings(&DockSettings::default());
        let cache = sample_prayer_cache(&settings);
        assert!(cache.is_valid());
        assert!(cache.days[0].is_valid());
        assert!(cache.days[1].is_valid());
        assert_eq!(cache.cc, "TR");
        assert_eq!(cache.city, "Ankara");

        let mut istanbul_settings = settings;
        "İstanbul".clone_into(&mut istanbul_settings.prayer_city);
        let mut runtime = WidgetRuntime::default();
        seed_preview_studio_runtime(&mut runtime, &istanbul_settings);
        assert!(
            runtime.prayer_cache(&istanbul_settings).is_some(),
            "prayer_cache fingerprint mismatch for İstanbul"
        );
        assert!(
            runtime.prayer_moment(&istanbul_settings).is_some(),
            "prayer_moment failed for İstanbul"
        );
    }

    #[test]
    fn seed_preview_studio_runtime_populates_atmosphere_and_live_widgets() {
        let settings = preview_studio_settings(&DockSettings::default());
        let mut runtime = WidgetRuntime::default();
        seed_preview_studio_runtime(&mut runtime, &settings);

        assert_eq!(runtime.cpu_pct, 24);
        assert_eq!(runtime.ram_pct, 50);
        assert_eq!(runtime.gpu_pct, 37);
        assert!(
            runtime
                .weather
                .lock()
                .expect("weather")
                .temp_c_val
                .is_some()
        );
        assert!(runtime.prayer.lock().expect("prayer").cache.is_some());
        assert!(
            runtime
                .media_session
                .lock()
                .expect("media")
                .cover_pixels
                .is_some()
        );
        assert_ne!(
            runtime.awake.snapshot(&settings, Instant::now()).mood,
            awake::CaffeineMood::Off
        );
        assert!(runtime.twitch.lock().expect("twitch").live_count() > 0);
        assert!(runtime.kick.lock().expect("kick").live_count() > 0);
        let analytics = runtime.analytics.lock().expect("analytics");
        assert!(analytics.providers.contains_key("dev_plausible"));
        assert!(analytics.providers.contains_key("dev_datafast"));
        assert!(analytics.providers.contains_key("dev_dub"));
        drop(analytics);
        assert_eq!(runtime.bt_battery.lock().expect("bt").devices.len(), 3);
    }
}
