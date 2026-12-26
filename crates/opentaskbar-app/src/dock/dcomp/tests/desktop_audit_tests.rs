#[path = "../../../../../../tools/desktop_audit.rs"]
mod audit;
use audit::Mode;
#[test]
#[ignore = "opens Windows audit sheets"]
fn desktop_populated() {
    run(Mode::Populated);
}
#[test]
#[ignore = "opens Windows audit sheets"]
fn desktop_empty() {
    run(Mode::Empty);
}

use crate::{
    preview_renderer::DockChipPreviewRenderer,
    widgets::{WidgetRuntime, registry, telemetry},
};
use opentaskbar_core::settings::DockSettings;
use opentaskbar_settings::ChipPreviewRenderer;
use opentaskbar_ui::chip_spec::{ChipChrome, ChipPaintData, ProductivityChip, WidgetChipSpec};

fn run(mode: Mode) {
    if matches!(mode, Mode::Populated) {
        opentaskbar_widgets_ui::screen_time::warm_sample_icons();
    }
    let settings = DockSettings::default();
    let runtime = WidgetRuntime::default();
    let renderer = DockChipPreviewRenderer::new();
    audit::render(mode, "dock", |dark, glass, scale| {
        let samples = match mode {
            Mode::Populated => opentaskbar_settings::appearance_samples(&settings, dark),
            Mode::Empty => Vec::new(),
        };
        let mut chips = Vec::new();
        for widget in registry::BUILTINS.iter().filter(|w| w.catalog) {
            let id = widget.id.as_ref();
            let mut spec = runtime.chip_spec(id, &settings, dark);
            let mut width = runtime.widget_width_dips_with_settings(id, &settings);
            let mut data = &ChipPaintData::Live;
            if matches!(mode, Mode::Populated) {
                let sample = &samples
                    .iter()
                    .find(|s| s.widget == id)
                    .unwrap_or_else(|| panic!("no preview for {id}"))
                    .card;
                spec = sample.spec.clone();
                width = sample.width;
                data = &sample.data;
                populate(&mut spec);
                if matches!(spec, WidgetChipSpec::AiDual { .. }) {
                    width += opentaskbar_ui::chip_spec::ai_dual_percent_dips();
                }
            }
            let width = renderer.widget_chip_width(&spec, width, 40.);
            let img = renderer
                .paint_widget_chip(
                    &spec,
                    data,
                    width,
                    40.,
                    scale,
                    dark,
                    None,
                    1.,
                    if glass {
                        ChipChrome::Glass
                    } else {
                        ChipChrome::Card
                    },
                )
                .unwrap();
            chips.push((id.to_owned(), img));
        }
        assert_eq!(chips.len(), 62);
        chips
    });
}

fn populate(spec: &mut WidgetChipSpec) {
    use WidgetChipSpec as Chip;
    match spec {
        Chip::Styled { base, .. } | Chip::AiStyled { base, .. } => populate(base),
        Chip::Weather {
            place,
            temp,
            condition,
            available,
            sky_time,
            ..
        } => {
            *available = true;
            *sky_time = opentaskbar_ui::atmosphere::SkyTime::from_minutes(14 * 60);
            *place = "Ankara".into();
            *temp = "22°".into();
            *condition = "Açık".into();
        }
        Chip::Twitch {
            live: Some(live), ..
        } => live.viewers = "2.418".into(),
        Chip::Prayer {
            available,
            period,
            next_name,
            next_time,
            countdown,
            city,
            status,
        } => {
            *available = true;
            *period = Some(telemetry::PrayerPeriod::Asr);
            *next_name = "İkindi".into();
            *next_time = "16:32".into();
            *countdown = Some("42 dk".into());
            *city = "Ankara".into();
            *status = None;
        }
        Chip::AiBalance {
            value_text,
            credit_ratio,
            ..
        } => {
            *value_text = "$14,80".into();
            *credit_ratio = Some(0.62);
        }
        Chip::AiDual { percent, rows, .. } => {
            *percent = telemetry::AiPercentMode::Used;
            for (i, row) in rows.iter_mut().enumerate() {
                row.1 = Some(if i == 0 { 0.36 } else { 0.72 });
                row.3 = if i == 0 { "2 sa" } else { "3 gün" }.into();
            }
        }
        Chip::Media { title, artist, .. } => {
            *title = "Gün Işığı".into();
            *artist = "Kıyı".into();
        }
        Chip::BatteryLiquid {
            present, percent, ..
        } => {
            *present = true;
            *percent = 78;
        }
        Chip::IslandProductivity(ProductivityChip::Clipboard { count }) => *count = Some(8),
        Chip::IslandProductivity(ProductivityChip::Notes { latest, count }) => {
            *latest = "Haftalık plan".into();
            *count = 3;
        }
        Chip::Email {
            unread_count,
            signed_out,
            address,
            ..
        } => {
            *unread_count = Some(7);
            *signed_out = false;
            *address = "test@example.invalid".into();
        }
        Chip::Todo {
            active_task,
            remaining_label,
            has_remaining,
        } => {
            *active_task = "Sunumu düzenle".into();
            *remaining_label = "3".into();
            *has_remaining = true;
        }
        Chip::FileDrop {
            count_label,
            types_summary,
        } => {
            *count_label = "3 dosya".into();
            *types_summary = "PDF, PNG".into();
        }
        Chip::Crypto { price, change, .. } => {
            *price = Some("$84.250".into());
            *change = Some("+%2,84".into());
        }
        Chip::StockMarket { price, change, .. } => {
            *price = Some("$421,32".into());
            *change = Some("+%1,27".into());
        }
        Chip::Currency { rate, change, .. } => {
            *rate = Some("42,36".into());
            *change = Some("+%0,45".into());
        }
        _ => {}
    }
}
