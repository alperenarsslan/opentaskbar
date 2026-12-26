//! Widget refresh cost at 4, 16, 32 and 64 chips.
//!
//! [`Pass::Full`] rebuilds every chip and [`Pass::Animation`] is what a `TIMER_WIDGET_ANIM`
//! tick runs, whose cost must not depend on the number of chips.
use super::*;

const COUNTS: [usize; 4] = [4, 16, 32, 64];

/// Chips whose spec reads no clock, so a warm pass can never repaint by accident.
const STATIC_IDS: [&str; 6] = [
    "weather",
    "stats",
    "currency",
    "crypto",
    "stockmarket",
    "netspeed",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pass {
    Full,
    Animation,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct PassCost {
    specs: usize,
    measured: usize,
    painted: usize,
    reused: u64,
}

struct Strip {
    engine: DcompEngine,
    runtime: WidgetRuntime,
    settings: DockSettings,
    chips: Vec<WidgetVisual>,
    key: String,
}

impl Strip {
    /// One media chip and `count - 1` chips that only change with new data.
    fn new(count: usize) -> Self {
        let ids = std::iter::once("media").chain(STATIC_IDS.into_iter().cycle());
        Self::with_ids(ids.take(count))
    }

    fn with_ids(ids: impl Iterator<Item = &'static str>) -> Self {
        let engine = DcompEngine::for_previews().expect("DcompEngine::for_previews");
        let chips = ids.map(|id| chip(&engine, id)).collect();
        Self {
            engine,
            runtime: WidgetRuntime::default(),
            settings: DockSettings::default(),
            chips,
            key: String::new(),
        }
    }

    fn run(&mut self, pass: Pass) -> PassCost {
        let Self {
            engine,
            runtime,
            settings,
            chips,
            key,
        } = self;
        let paint = ChipPaint {
            settings,
            vertical_settings: None,
            widget_h: 40.0,
            fit: 1.0,
            dpi: 1.0,
            is_dark: true,
            border_rgb: None,
            border_width: 0.0,
            chrome: dcomp::ChipChrome::for_dock(settings),
        };
        let reused_before = dcomp::counters::snapshot().surfaces_reused;
        let mut cost = PassCost::default();
        for chip in chips {
            if pass == Pass::Animation && !visual::chip_moves_with_time(&chip.id) {
                continue;
            }
            let spec = personalize::dock_spec_for(runtime, &chip.id, settings, true);
            cost.specs += 1;
            chip.width_dips = engine
                .dock_count_chip_width(&spec)
                .unwrap_or_else(|| runtime.widget_width_dips_for_density(&chip.id, settings, 1.0));
            cost.measured += 1;
            let painted = paint.repaint(engine, chip, &spec, WidgetInteraction::Idle, key);
            cost.painted += usize::from(painted);
        }
        cost.reused = dcomp::counters::snapshot().surfaces_reused - reused_before;
        cost
    }

    fn key_bytes(&self) -> usize {
        self.chips.iter().map(|chip| chip.last_key.capacity()).sum()
    }
}

fn chip(engine: &DcompEngine, id: &str) -> WidgetVisual {
    WidgetVisual {
        order_token: id.to_owned(),
        id: id.to_owned(),
        slide_x: 0.0,
        slide_vel_x: 0.0,
        width_dips: 60.0,
        tail_dips: 0.0,
        awake_state: None,
        awake_anim: None,
        power_mode_state: None,
        power_mode_anim: None,
        wireless_state: None,
        wireless_anim: None,
        clock_hand: ClockHandMotion::default(),
        bg: engine.create_node().expect("chip background node"),
        media_ambient: None,
        live_ambient: None,
        node: engine.create_node().expect("chip node"),
        surface: None,
        last_key: String::new(),
        glass_hover: None,
        pulsing: false,
        rotation_group: None,
    }
}

#[test]
fn animation_tick_cost_does_not_grow_with_the_widget_count() {
    for count in COUNTS {
        let mut strip = Strip::new(count);

        let cold = strip.run(Pass::Full);
        assert_eq!(
            (cold.specs, cold.painted),
            (count, count),
            "cold paints all"
        );
        let keys = strip.key_bytes();

        let warm = strip.run(Pass::Full);
        assert_eq!((warm.specs, warm.painted), (count, 0), "warm paints none");
        assert_eq!(warm.reused, count as u64);

        let tick = strip.run(Pass::Animation);
        assert_eq!((tick.specs, tick.measured), (1, 1), "{count} widgets");
        assert_eq!((tick.painted, tick.reused), (0, 1));
        assert_eq!(
            strip.key_bytes(),
            keys,
            "a tick must not grow the chip keys"
        );
    }
}

#[test]
fn animation_tick_skips_a_dock_without_time_driven_chips() {
    for count in COUNTS {
        let mut strip = Strip::with_ids(STATIC_IDS.into_iter().cycle().take(count));
        strip.run(Pass::Full);
        assert_eq!(strip.run(Pass::Animation), PassCost::default());
    }
}
