//! Steel-specific `/mspt` command.
//!
//! Displays the server's current MSPT (last tick, exponentially smoothed, and
//! 5s / 10s / 1m rolling avg, median, p95, and max) together with real
//! wall-clock TPS across 5s / 1m / 5m / 15m windows.

use steel_utils::Identifier;
use text_components::{
    Modifier, TextComponent,
    format::Color,
    interactivity::{ClickEvent, HoverEvent},
};

use super::super::{
    brigadier::{CommandNodeBuilder, CommandSyntaxError},
    execution::{CommandSource, SteelCommandContext, SteelCommandRuntime, literal},
    registration::CommandRegistration,
};
use crate::server::tick_rate_manager::{MsptSnapshot, MsptWindowStats};

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("mspt"), |_| command()).default_access()
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("mspt").executes(show_mspt)
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "Command executors use a shared fallible callback signature."
)]
fn show_mspt(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let snapshot = context
        .source()
        .server()
        .tick_rate_manager
        .read()
        .mspt_snapshot();
    let message = build_mspt_message(&snapshot);
    context.source().send_system_message(&message);
    Ok((snapshot.window_5s.avg_ms * 100.0).round() as i32)
}

const fn mspt_color(mspt: f64, target_ms: f64) -> Color {
    if mspt >= target_ms {
        Color::Red
    } else if mspt >= target_ms * 0.70 {
        Color::Yellow
    } else {
        Color::Green
    }
}

const fn tps_color(tps: f64, target_tps: f64) -> Color {
    if tps >= target_tps * 0.975 {
        Color::Green
    } else if tps >= target_tps * 0.75 {
        Color::Yellow
    } else {
        Color::Red
    }
}

const fn status_badge(snapshot: &MsptSnapshot) -> (&'static str, Color) {
    let target_tps = snapshot.tps.target_tick_rate as f64;
    if snapshot.is_frozen {
        ("Frozen", Color::Aqua)
    } else if snapshot.is_sprinting {
        ("Sprinting", Color::LightPurple)
    } else if snapshot.window_5s.avg_ms > snapshot.target_ms
        || snapshot.tps.current_tps < target_tps * 0.95
    {
        ("Lagging", Color::Red)
    } else {
        ("Running", Color::Green)
    }
}

fn build_mspt_message(snapshot: &MsptSnapshot) -> TextComponent {
    if snapshot.recorded_ticks == 0 {
        return TextComponent::plain(format!(
            "MSPT: no tick samples recorded yet (target: {:.1}ms @ {:.1} TPS)",
            snapshot.target_ms, snapshot.tps.target_tick_rate
        ))
        .color(Color::Yellow);
    }

    let target_ms = snapshot.target_ms;
    let target_tps = f64::from(snapshot.tps.target_tick_rate);
    let (status_text, status_color) = status_badge(snapshot);
    let mut children = Vec::with_capacity(48);

    children.push(
        TextComponent::plain("=== Server MSPT & TPS ===\n")
            .color(Color::Gold)
            .bold(true),
    );

    children.push(TextComponent::plain("Current MSPT: ").color(Color::Gray));
    children.push(
        TextComponent::plain(format!("{:.2}ms", snapshot.last_ms))
            .color(mspt_color(snapshot.last_ms, target_ms))
            .bold(true),
    );
    children.push(TextComponent::plain(" (last) | ").color(Color::Gray));
    children.push(
        TextComponent::plain(format!("{:.2}ms", snapshot.smoothed_ms))
            .color(mspt_color(snapshot.smoothed_ms, target_ms)),
    );
    let target_label = format!(" (smoothed) | Target: {target_ms:.1}ms ");
    children.push(TextComponent::plain(target_label).color(Color::Gray));
    children.push(TextComponent::plain(format!("[{status_text}]\n")).color(status_color));

    push_tps_row(&mut children, snapshot, target_tps);
    push_window_row(&mut children, "5s ", snapshot.window_5s, target_ms);
    push_window_row(&mut children, "10s", snapshot.window_10s, target_ms);
    push_window_row(&mut children, "1m ", snapshot.window_1m, target_ms);
    push_action_links(&mut children);

    TextComponent::plain("").add_children(children)
}

fn push_tps_row(children: &mut Vec<TextComponent>, snapshot: &MsptSnapshot, target_tps: f64) {
    children.push(TextComponent::plain("TPS (5s / 1m / 5m / 15m): ").color(Color::Gray));
    let entries = [
        snapshot.tps.current_tps,
        snapshot.tps.tps_1m,
        snapshot.tps.tps_5m,
        snapshot.tps.tps_15m,
    ];
    for (idx, value) in entries.into_iter().enumerate() {
        if idx > 0 {
            children.push(TextComponent::plain(" / ").color(Color::DarkGray));
        }
        children
            .push(TextComponent::plain(format!("{value:.1}")).color(tps_color(value, target_tps)));
    }
    children.push(
        TextComponent::plain(format!(" (target {:.1})\n", snapshot.tps.target_tick_rate))
            .color(Color::Gray),
    );
}

fn push_window_row(
    children: &mut Vec<TextComponent>,
    label: &str,
    window: MsptWindowStats,
    target_ms: f64,
) {
    children.push(
        TextComponent::plain(format!("MSPT {label} (avg / med / p95 / max): ")).color(Color::Gray),
    );
    let metrics = [
        window.avg_ms,
        window.median_ms,
        window.p95_ms,
        window.max_ms,
    ];
    for (idx, value) in metrics.into_iter().enumerate() {
        if idx > 0 {
            children.push(TextComponent::plain(" / ").color(Color::DarkGray));
        }
        children
            .push(TextComponent::plain(format!("{value:.2}")).color(mspt_color(value, target_ms)));
    }
    children.push(
        TextComponent::plain(format!(" ms ({} ticks)\n", window.sample_count))
            .color(Color::DarkGray),
    );
}

fn push_action_links(children: &mut Vec<TextComponent>) {
    children.push(
        TextComponent::plain("[Profiler: /msptcheck]")
            .color(Color::Aqua)
            .click_event(ClickEvent::run_command("/msptcheck"))
            .hover_event(HoverEvent::show_text(TextComponent::plain(
                "Click to inspect TOP-100 MSPT contributors",
            ))),
    );
    children.push(TextComponent::plain("  "));
    children.push(
        TextComponent::plain("[Boss Bar: /tpsbar]")
            .color(Color::Green)
            .click_event(ClickEvent::run_command("/tpsbar"))
            .hover_event(HoverEvent::show_text(TextComponent::plain(
                "Click to toggle the live TPS/MSPT boss bar",
            ))),
    );
}

#[cfg(test)]
mod tests {
    use steel_utils::text::DisplayResolutor;

    use super::super::create_dispatcher;
    use super::build_mspt_message;
    use crate::server::tick_rate_manager::TickRateManager;

    /// `/mspt` is part of the built-in graph and executable without arguments.
    #[test]
    fn mspt_is_registered_and_executable() {
        steel_registry::init_vanilla_registry();
        let Ok(dispatcher) = create_dispatcher() else {
            panic!("built-in commands should register");
        };
        let Some(roots) = dispatcher.children(dispatcher.root()) else {
            panic!("dispatcher root should exist");
        };
        let Some(mspt) = roots.iter().copied().find(|root| {
            dispatcher
                .node(*root)
                .is_some_and(|node| node.name() == "mspt")
        }) else {
            panic!("mspt root should exist");
        };
        let Some(node) = dispatcher.node(mspt) else {
            panic!("mspt node should exist");
        };
        assert!(
            node.is_executable(),
            "mspt should be executable without arguments"
        );
    }

    #[test]
    fn mspt_message_handles_empty_and_recorded_snapshots() {
        let mut manager = TickRateManager::new();
        let empty = build_mspt_message(&manager.mspt_snapshot()).to_plain(&DisplayResolutor);
        assert!(empty.contains("no tick samples recorded yet"), "{empty}");

        for _ in 0..10 {
            manager.record_tick_time(6_500_000);
        }
        let populated = build_mspt_message(&manager.mspt_snapshot()).to_plain(&DisplayResolutor);
        assert!(populated.contains("Current MSPT: 6.50ms"), "{populated}");
        assert!(
            populated.contains("Target: 50.0ms [Running]"),
            "{populated}"
        );
        assert!(
            populated.contains("TPS (5s / 1m / 5m / 15m): 20.0 / 20.0 / 20.0 / 20.0"),
            "{populated}"
        );
        assert!(
            populated.contains("MSPT 5s  (avg / med / p95 / max): 6.50 / 6.50 / 6.50 / 6.50 ms"),
            "{populated}"
        );
    }
}
