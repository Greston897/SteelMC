//! Steel-specific `/msptcheck` command.
//!
//! Displays the TOP-100 heaviest MSPT processes across pages (10 entries per
//! page, up to 10 pages), with clickable page navigation, sort switching,
//! hover code-location hints, and a one-click `CopyToClipboard` button that
//! exports a complete diagnostic report for fixing server load.

use steel_utils::Identifier;
use text_components::{
    Modifier, TextComponent,
    format::Color,
    interactivity::{ClickEvent, HoverEvent},
};

use super::super::{
    brigadier::{ArgumentType, CommandNodeBuilder, CommandSyntaxError},
    execution::{
        CommandSource, FixedSuggestionProvider, SteelCommandContext, SteelCommandRuntime, argument,
        literal,
    },
    registration::CommandRegistration,
};
use crate::command::sender::CommandSender;
use crate::server::mspt_profiler::{
    ENTRIES_PER_PAGE, MAX_CLIPBOARD_REPORT_BYTES, MAX_TOP_ENTRIES, MsptProcessStats,
    MsptReportSnapshot, MsptServerContext, MsptSortBy, format_report_text,
};

const MAX_PAGES: i32 = (MAX_TOP_ENTRIES / ENTRIES_PER_PAGE) as i32;
const SORT_SUGGESTIONS: &[&str] = &["avg", "p95", "max", "total", "calls"];

pub(super) fn registration() -> CommandRegistration<CommandSource> {
    CommandRegistration::new(Identifier::vanilla_static("msptcheck"), |_| command())
        .default_access()
}

fn command() -> CommandNodeBuilder<CommandSource, SteelCommandRuntime> {
    literal("msptcheck")
        .executes(|ctx| show_page(ctx, 1, MsptSortBy::Avg))
        .then(
            argument("number", ArgumentType::integer(1, MAX_PAGES)).executes(|ctx| {
                let page = ctx.integer("number")?;
                show_page(ctx, page, MsptSortBy::Avg)
            }),
        )
        .then(literal("page").then(
            argument("number", ArgumentType::integer(1, MAX_PAGES)).executes(|ctx| {
                let page = ctx.integer("number")?;
                show_page(ctx, page, MsptSortBy::Avg)
            }),
        ))
        .then(
            literal("sort").then(
                argument("metric", ArgumentType::word())
                    .suggests(FixedSuggestionProvider::new(SORT_SUGGESTIONS))
                    .executes(|ctx| {
                        let metric = ctx.string("metric")?;
                        let sort_by = parse_sort_metric(metric)?;
                        show_page(ctx, 1, sort_by)
                    })
                    .then(
                        argument("number", ArgumentType::integer(1, MAX_PAGES)).executes(|ctx| {
                            let metric = ctx.string("metric")?;
                            let sort_by = parse_sort_metric(metric)?;
                            let page = ctx.integer("number")?;
                            show_page(ctx, page, sort_by)
                        }),
                    ),
            ),
        )
        .then(literal("dump").executes(dump_report))
        .then(literal("reset").executes(reset_profiler))
        .then(literal("on").executes(|ctx| set_profiler_enabled(ctx, true)))
        .then(literal("off").executes(|ctx| set_profiler_enabled(ctx, false)))
}

fn parse_sort_metric(metric: &str) -> Result<MsptSortBy, CommandSyntaxError> {
    MsptSortBy::parse(metric).ok_or_else(|| {
        CommandSyntaxError::dynamic(format!(
            "Unknown sort metric '{metric}'. Expected one of: avg, p95, max, total, calls"
        ))
    })
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "Command executors use a shared fallible callback signature."
)]
fn show_page(
    context: &SteelCommandContext<CommandSource>,
    requested_page: i32,
    sort_by: MsptSortBy,
) -> Result<i32, CommandSyntaxError> {
    let server = context.source().server();
    let snapshot = server.mspt_profiler.snapshot(sort_by, MAX_TOP_ENTRIES);
    let server_ctx = server.mspt_server_context();
    let clipboard_report = server
        .mspt_profiler
        .format_clipboard_report(sort_by, Some(&server_ctx));

    let total_entries = snapshot.entries.len();
    let total_pages = total_entries.div_ceil(ENTRIES_PER_PAGE).max(1);
    let page = (requested_page.max(1) as usize).min(total_pages);

    let message = build_page_component(&snapshot, page, total_pages, clipboard_report);
    context.source().send_system_message(&message);
    Ok(total_entries as i32)
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "Command executors use a shared fallible callback signature."
)]
fn dump_report(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    let server = context.source().server();
    let snapshot = server
        .mspt_profiler
        .snapshot(MsptSortBy::Avg, MAX_TOP_ENTRIES);
    let server_ctx = server.mspt_server_context();
    let console = matches!(context.source().sender(), CommandSender::Console);
    let message = build_dump_component(&snapshot, &server_ctx, console);
    context.source().send_system_message(&message);
    Ok(snapshot.entries.len() as i32)
}

fn build_dump_component(
    snapshot: &MsptReportSnapshot,
    server_ctx: &MsptServerContext,
    console: bool,
) -> TextComponent {
    if console {
        return TextComponent::plain(format_report_text(snapshot, Some(server_ctx), None));
    }
    let clipboard_report =
        format_report_text(snapshot, Some(server_ctx), Some(MAX_CLIPBOARD_REPORT_BYTES));
    let text = format_report_text(snapshot, Some(server_ctx), Some(12_000));
    TextComponent::plain("")
        .add_child(TextComponent::plain(text).color(Color::Gray))
        .add_child(TextComponent::plain("\n"))
        .add_child(copy_report_button(clipboard_report, snapshot.entries.len()))
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "Command executors use a shared fallible callback signature."
)]
fn reset_profiler(context: &SteelCommandContext<CommandSource>) -> Result<i32, CommandSyntaxError> {
    context.source().server().mspt_profiler.reset();
    let msg = TextComponent::plain("MSPT profiler counters reset. Collecting fresh samples...")
        .color(Color::Green);
    context.source().send_system_message(&msg);
    Ok(1)
}

#[expect(
    clippy::unnecessary_wraps,
    reason = "Command executors use a shared fallible callback signature."
)]
fn set_profiler_enabled(
    context: &SteelCommandContext<CommandSource>,
    enabled: bool,
) -> Result<i32, CommandSyntaxError> {
    context.source().server().mspt_profiler.set_enabled(enabled);
    let msg = if enabled {
        TextComponent::plain("MSPT profiler enabled.").color(Color::Green)
    } else {
        TextComponent::plain("MSPT profiler paused. Use /msptcheck on to resume.")
            .color(Color::Yellow)
    };
    context.source().send_system_message(&msg);
    Ok(i32::from(enabled))
}

/// Shows the simulated-tick MSPT next to the all-tick averages.
///
/// The player-facing question is "what does a tick cost while I am playing", and
/// once the world has been idle for a while only this line answers it.
fn push_simulated_tick_summary(children: &mut Vec<TextComponent>, snapshot: &MsptReportSnapshot) {
    let Some(steady_avg) = snapshot.steady_avg_tick_ms else {
        children.push(
            TextComponent::plain(
                "Simulated ticks: none since reset (no player or chunks ticked)\n",
            )
            .color(Color::Yellow),
        );
        return;
    };
    let active_share = if snapshot.sampled_ticks > 0 {
        snapshot.active_ticks as f64 * 100.0 / snapshot.sampled_ticks as f64
    } else {
        0.0
    };
    let mostly_idle = active_share < 50.0;
    children.push(TextComponent::plain("Simulated ticks: ").color(Color::Gray));
    children.push(
        TextComponent::plain(format!(
            "avg {steady_avg:.2}ms | p50 {:.2}ms | p95 {:.2}ms | p99 {:.2}ms | {} of {} ticks simulated ({active_share:.0}%)",
            snapshot.steady_median_tick_ms.unwrap_or(steady_avg),
            snapshot.steady_p95_tick_ms.unwrap_or(steady_avg),
            snapshot.steady_p99_tick_ms.unwrap_or(steady_avg),
            snapshot.active_ticks,
            snapshot.sampled_ticks,
        ))
        .color(if mostly_idle {
            Color::Yellow
        } else {
            Color::Green
        }),
    );
    children.push(
        TextComponent::plain(if mostly_idle {
            " - mostly idle, so the lines above describe an empty server\n"
        } else {
            "\n"
        })
        .color(Color::Gray),
    );
    push_spike_summary(children, snapshot, steady_avg);
}

/// Reports how spiky the simulated ticks are, not just how fast they average.
///
/// A good average with frequent spikes is what players feel as stutter, so the
/// count and the worst multiple are printed next to the simulated-tick line.
fn push_spike_summary(
    children: &mut Vec<TextComponent>,
    snapshot: &MsptReportSnapshot,
    steady_avg: f64,
) {
    if snapshot.active_ticks == 0 {
        return;
    }
    let spike_share = snapshot.steady_spike_ticks as f64 * 100.0 / snapshot.active_ticks as f64;
    let worst = snapshot.steady_spike_ratio;
    let color = if worst >= 10.0 || spike_share >= 5.0 {
        Color::Red
    } else if worst >= 4.0 || spike_share >= 1.0 {
        Color::Yellow
    } else {
        Color::Green
    };
    children.push(
        TextComponent::plain(format!(
            "Spikes: {} of {} simulated ticks above 2x the {steady_avg:.2}ms average ({spike_share:.1}%), worst {worst:.2}x\n",
            snapshot.steady_spike_ticks, snapshot.active_ticks
        ))
        .color(color),
    );
}

fn build_page_component(
    snapshot: &MsptReportSnapshot,
    page: usize,
    total_pages: usize,
    clipboard_report: String,
) -> TextComponent {
    let mut children = Vec::with_capacity(ENTRIES_PER_PAGE * 2 + 8);

    // Header banner
    children.push(
        TextComponent::plain(format!(
            "=== SteelMC MSPT Check (TOP-{MAX_TOP_ENTRIES}) [Page {page}/{total_pages}] ===\n"
        ))
        .color(Color::Gold)
        .bold(true),
    );

    // Summary telemetry line
    let mspt_color = if snapshot.avg_tick_ms >= 50.0 {
        Color::Red
    } else if snapshot.avg_tick_ms >= 35.0 {
        Color::Yellow
    } else {
        Color::Green
    };
    children.push(TextComponent::plain("MSPT: ").color(Color::Gray));
    children.push(
        TextComponent::plain(format!(
            "recent ticks: avg {:.2}ms | p50 {:.2}ms | p95 {:.2}ms | since reset: avg {:.2}ms | max {:.2}ms",
            snapshot.avg_tick_ms,
            snapshot.median_tick_ms,
            snapshot.p95_tick_ms,
            snapshot.overall_avg_tick_ms,
            snapshot.max_tick_ms
        ))
        .color(mspt_color),
    );
    children.push(
        TextComponent::plain(format!(
            " | TPS {:.1} | Ticks {} (>50ms: {}) | Sort: {} | Profiler: {}\n",
            snapshot.estimated_tps,
            snapshot.sampled_ticks,
            snapshot.overloaded_ticks,
            snapshot.sort_by.as_str(),
            if snapshot.enabled { "ON" } else { "OFF" },
        ))
        .color(Color::Gray),
    );

    push_simulated_tick_summary(&mut children, snapshot);

    children.push(
        TextComponent::plain("Rows: avg, max, share and calls since reset; p95 over recent active samples. Background spans can overlap ticks.\n")
            .color(Color::Gray),
    );

    // Process rows for the selected page
    if snapshot.entries.is_empty() {
        children.push(
            TextComponent::plain(
                "No MSPT samples collected yet. Wait a few ticks and run /msptcheck again.\n",
            )
            .color(Color::Yellow),
        );
    } else {
        let start_idx = (page - 1) * ENTRIES_PER_PAGE;
        let end_idx = (start_idx + ENTRIES_PER_PAGE).min(snapshot.entries.len());
        for row in &snapshot.entries[start_idx..end_idx] {
            children.push(render_process_row(row));
            children.push(TextComponent::plain("\n"));
        }
    }

    // Bottom navigation + clipboard export toolbar
    children.push(build_toolbar(snapshot, page, total_pages, clipboard_report));

    TextComponent::plain("").add_children(children)
}

fn render_process_row(row: &MsptProcessStats) -> TextComponent {
    let severity_color = if row.avg_ms_per_tick >= 5.0 || row.share_percent >= 20.0 {
        Color::Red
    } else if row.avg_ms_per_tick >= 1.5 || row.share_percent >= 7.0 {
        Color::Gold
    } else if row.avg_ms_per_tick >= 0.3 {
        Color::Yellow
    } else {
        Color::Green
    };

    let compact_scope = row.scope.strip_prefix("minecraft:").unwrap_or(&row.scope);

    let hover_text = format!(
        "#{rank} [{cat}] {scope} :: {name}\n\
         avg: {avg:.4} ms/tick | rolling: {ravg:.4} ms | p95: {p95:.4} ms\n\
         max tick: {max_t:.4} ms | max single call: {max_c:.4} ms\n\
         share: {share:.2}% | calls/tick: {calls_t:.2} | total calls: {tot_c}\n\
         active ticks: {ticks} | total: {tot_ms:.2} ms\n\
         Code: {loc}\n\
         Hint: {hint}",
        rank = row.rank,
        cat = row.category.tag(),
        scope = row.scope,
        name = row.name,
        avg = row.avg_ms_per_tick,
        ravg = row.rolling_avg_ms,
        p95 = row.p95_ms,
        max_t = row.max_tick_ms,
        max_c = row.max_call_ms,
        share = row.share_percent,
        calls_t = row.avg_calls_per_tick,
        tot_c = row.total_calls,
        ticks = row.active_ticks,
        tot_ms = row.total_ms,
        loc = row.code_location,
        hint = row.fix_hint,
    );

    TextComponent::plain("")
        .add_children(vec![
            TextComponent::plain(format!("#{:<3} ", row.rank)).color(Color::DarkGray),
            TextComponent::plain(format!("[{}] ", row.category.tag())).color(Color::DarkAqua),
            TextComponent::plain(format!("{compact_scope}::{name} ", name = row.name))
                .color(Color::White),
            TextComponent::plain(format!("{:.3}ms/t ", row.avg_ms_per_tick))
                .color(severity_color)
                .bold(row.avg_ms_per_tick >= 2.0),
            TextComponent::plain(format!(
                "(p95 {:.2} | max {:.2}) [{:.1}%] x{:.1}/t",
                row.p95_ms, row.max_tick_ms, row.share_percent, row.avg_calls_per_tick
            ))
            .color(Color::Gray),
        ])
        .hover_event(HoverEvent::show_text(TextComponent::plain(hover_text)))
}

fn build_toolbar(
    snapshot: &MsptReportSnapshot,
    page: usize,
    total_pages: usize,
    clipboard_report: String,
) -> TextComponent {
    let sort_key = snapshot.sort_by.as_str();
    let prev_btn = if page > 1 {
        TextComponent::plain("[< Prev]")
            .color(Color::Aqua)
            .bold(true)
            .hover_event(HoverEvent::show_text(TextComponent::plain(format!(
                "Open page {}/{}",
                page - 1,
                total_pages
            ))))
            .click_event(ClickEvent::run_command(format!(
                "/msptcheck sort {sort_key} {}",
                page - 1
            )))
    } else {
        TextComponent::plain("[< Prev]").color(Color::DarkGray)
    };

    let next_btn = if page < total_pages {
        TextComponent::plain("[Next >]")
            .color(Color::Aqua)
            .bold(true)
            .hover_event(HoverEvent::show_text(TextComponent::plain(format!(
                "Open page {}/{}",
                page + 1,
                total_pages
            ))))
            .click_event(ClickEvent::run_command(format!(
                "/msptcheck sort {sort_key} {}",
                page + 1
            )))
    } else {
        TextComponent::plain("[Next >]").color(Color::DarkGray)
    };

    let next_sort = snapshot.sort_by.next();
    let sort_btn = TextComponent::plain(format!("[Sort: {sort_key}]"))
        .color(Color::Yellow)
        .hover_event(HoverEvent::show_text(TextComponent::plain(format!(
            "Click to sort by {}",
            next_sort.as_str()
        ))))
        .click_event(ClickEvent::run_command(format!(
            "/msptcheck sort {} 1",
            next_sort.as_str()
        )));

    let reset_btn = TextComponent::plain("[Reset]")
        .color(Color::Red)
        .hover_event(HoverEvent::show_text(TextComponent::plain(
            "Clear all profiler counters and start a fresh measurement",
        )))
        .click_event(ClickEvent::run_command("/msptcheck reset"));

    TextComponent::plain("").add_children(vec![
        prev_btn,
        TextComponent::plain(format!(" {page}/{total_pages} ")).color(Color::Gray),
        next_btn,
        TextComponent::plain("  "),
        copy_report_button(clipboard_report, snapshot.entries.len()),
        TextComponent::plain("  "),
        sort_btn,
        TextComponent::plain(" "),
        reset_btn,
    ])
}

fn copy_report_button(clipboard_report: String, entry_count: usize) -> TextComponent {
    let report_bytes = clipboard_report.len();
    TextComponent::plain("[Copy Full Report]")
        .color(Color::Green)
        .bold(true)
        .hover_event(HoverEvent::show_text(TextComponent::plain(format!(
            "Click to copy the full TOP-{entry_count} MSPT diagnostic report ({report_bytes} bytes)\n\
             Includes TPS/MSPT percentiles, world counts, detected bottlenecks, code locations, and fix hints."
        ))))
        .click_event(ClickEvent::CopyToClipboard {
            value: clipboard_report.into(),
        })
}

#[cfg(test)]
mod tests {
    use super::super::create_dispatcher;
    use super::{build_dump_component, build_page_component};
    use crate::server::mspt_profiler::{MsptCategory, MsptProfiler, MsptServerContext, MsptSortBy};
    use std::time::Duration;
    use text_components::{TextComponent, content::Content};

    fn flatten(component: &TextComponent, out: &mut String) {
        if let Content::Text { text } = &component.content {
            out.push_str(text);
        }
        for child in &component.children {
            flatten(child, out);
        }
    }

    #[test]
    fn page_explains_sample_windows_and_background_spans() {
        let profiler = MsptProfiler::new();
        let snapshot = profiler.snapshot(MsptSortBy::Avg, 100);
        let page = build_page_component(&snapshot, 1, 1, String::new());
        let mut text = String::new();
        flatten(&page, &mut text);
        assert!(text.contains("recent ticks: avg"));
        assert!(text.contains("since reset: avg"));
        assert!(text.contains("Background spans can overlap ticks."));
    }

    #[test]
    fn console_dump_contains_all_ranked_rows_without_clipboard_button() {
        let profiler = MsptProfiler::new();
        profiler.record_tick_total(Duration::from_millis(10));
        for index in 0..100 {
            profiler.record_dynamic_span(
                MsptCategory::Entity,
                "minecraft:overworld",
                &format!("synthetic_process_{index:03}"),
                Duration::from_micros(100 - index),
                1,
                "test location with enough characters to exercise the chat size limit",
                "test hint",
            );
        }
        let snapshot = profiler.snapshot(MsptSortBy::Avg, 100);
        let page = build_dump_component(&snapshot, &MsptServerContext::default(), true);
        let mut text = String::new();
        flatten(&page, &mut text);
        assert!(text.len() > 12_000);
        assert!(text.contains("synthetic_process_099"));
        assert!(!text.contains("[Copy Full Report]"));
    }

    #[test]
    fn msptcheck_is_registered_and_executable() {
        steel_registry::init_vanilla_registry();
        let Ok(dispatcher) = create_dispatcher() else {
            panic!("built-in commands should register");
        };
        let Some(roots) = dispatcher.children(dispatcher.root()) else {
            panic!("dispatcher root should exist");
        };
        let Some(root_id) = roots.iter().copied().find(|root| {
            dispatcher
                .node(*root)
                .is_some_and(|node| node.name() == "msptcheck")
        }) else {
            panic!("msptcheck root should exist");
        };
        let Some(node) = dispatcher.node(root_id) else {
            panic!("msptcheck node should exist");
        };
        assert!(
            node.is_executable(),
            "msptcheck should be executable without arguments"
        );
    }
}
