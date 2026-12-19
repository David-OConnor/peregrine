//! Displays information about the system: What processor is used, what GPUs are used, GPU driver version,
//! How much RAM is installed, how much is used, CPU usage, disk space available, a list of hard disks and their total
//! storage, etc. How many CPU cores, SIMD instruction sets supported, etc.

use std::{
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use egui::{
    Align, Button, CollapsingHeader, Color32, Context, FontSelection, Label, Layout, ProgressBar,
    Response, Rgba, RichText, ScrollArea, Sense, TextFormat, TextStyle, Ui, WidgetText,
    text::LayoutJob,
};
use egui_extras::{Column, TableBuilder};

use super::{chars_width, panel_header, path_job, search};
use crate::{
    state::State,
    system_status::{
        self as status, Averages, Core, CorePeriod, PROCESS_MEMORY, ProcessId, Snapshot,
        processes::{Figures, Period, Processes, Row, Sort, Table},
        space::{self, RootTargets, RustTargets, Scan, SteamLibrary},
    },
};

pub(super) const COL_WIDTH: f32 = 360.;

const SECTION_SPACING: f32 = 10.; // 2x of these plus a horizontal line

/// The most a Processes list takes before it scrolls.
const PROCESS_LIST_MAX_HEIGHT: f32 = 280.;

/// Between a colored tile's edge and its figure.
const TILE_PADDING: f32 = 4.;

/// Matplotlib's viridis, at 17 even stops from 0 to 1.
const VIRIDIS: [Color32; 17] = [
    Color32::from_rgb(0x44, 0x01, 0x54),
    Color32::from_rgb(0x48, 0x18, 0x6a),
    Color32::from_rgb(0x47, 0x2d, 0x7b),
    Color32::from_rgb(0x42, 0x40, 0x86),
    Color32::from_rgb(0x3b, 0x52, 0x8b),
    Color32::from_rgb(0x33, 0x63, 0x8d),
    Color32::from_rgb(0x2c, 0x72, 0x8e),
    Color32::from_rgb(0x26, 0x82, 0x8e),
    Color32::from_rgb(0x21, 0x91, 0x8c),
    Color32::from_rgb(0x1f, 0xa0, 0x88),
    Color32::from_rgb(0x28, 0xae, 0x80),
    Color32::from_rgb(0x3f, 0xbc, 0x73),
    Color32::from_rgb(0x5e, 0xc9, 0x62),
    Color32::from_rgb(0x84, 0xd4, 0x4b),
    Color32::from_rgb(0xad, 0xdc, 0x30),
    Color32::from_rgb(0xd8, 0xe2, 0x19),
    Color32::from_rgb(0xfd, 0xe7, 0x25),
];

/// What sets the CPU and Memory Processes lists apart.
pub(super) struct Measure {
    id: &'static str,
    figures: fn(&Row) -> &Figures,
    pub(super) text: fn(f32) -> String,
    pub(super) now_hint: &'static str,
    /// Its figures are percents, colored by [viridis].
    percent: bool,
}

pub(super) const CPU: Measure = Measure {
    id: "cpu_processes",
    figures: |row| &row.cpu,
    text: |percent| format!("{percent:.1}%"),
    now_hint: "Share of the whole machine's CPU, since the last reading",
    percent: true,
};

pub(super) const MEMORY: Measure = Measure {
    id: "memory_processes",
    figures: |row| &row.memory,
    text: |bytes| short_bytes(bytes as u64),
    now_hint: PROCESS_MEMORY,
    percent: false,
};

fn section_separator(ui: &mut Ui) {
    ui.add_space(SECTION_SPACING);
    ui.separator();
    ui.add_space(SECTION_SPACING);
}

pub(super) fn draw(state: &mut State, ui: &mut Ui) {
    panel_header(ui, "System status", &mut state.ui.panel_vis.system_status);
    ui.add_space(SECTION_SPACING);

    if !state.ui.panel_vis.system_status || ui.input(|i| i.viewport().minimized == Some(true)) {
        return;
    }

    let monitor = &mut state.ui.system_status;
    let mut delay = monitor.next_update();
    if delay.is_none_or(|wait| wait.is_zero()) {
        monitor.update(repaint(ui.ctx()));
        delay = monitor.next_update();
    }

    if let Some(delay) = delay {
        ui.ctx().request_repaint_after(delay);
    }

    if let Some(error) = &monitor.error {
        ui.colored_label(ui.visuals().error_fg_color, error);
    }

    let Some(snapshot) = &monitor.snapshot else {
        if monitor.error.is_none() {
            ui.horizontal(|ui| {
                ui.spinner();
                ui.label("Reading local system…");
            });
        }

        return;
    };

    let age = snapshot.sampled_at.elapsed().as_secs();

    if age > 6 {
        ui.weak(format!("Last sample: {age}s ago"));
    }

    let mut roots_changed = false;
    let mut cleared = false;

    ScrollArea::vertical()
        .id_salt("system_status_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            cleared = contents(
                snapshot,
                &mut monitor.cpu_processes,
                &mut monitor.memory_processes,
                &mut monitor.core_period,
                ui,
            );

            let home = state.home.as_deref();
            ui.add_space(6.);
            steam(&mut monitor.steam, home, ui);
            roots_changed = rust_targets(
                &mut monitor.rust_targets,
                &mut state.rust_target_roots,
                &state.dir_bookmarks,
                home,
                ui,
            );

            for note in &snapshot.hardware.notes {
                ui.weak(note);
            }
        });

    if cleared {
        monitor.clear_stopped();
    }

    if roots_changed {
        let _ = state.save();
    }
}

/// True when a Processes list's Clear is clicked.
fn contents(
    snapshot: &Snapshot,
    cpu_table: &mut Table,
    memory_table: &mut Table,
    core_period: &mut CorePeriod,
    ui: &mut Ui,
) -> bool {
    let hardware = &snapshot.hardware;
    ui.add_space(6.);

    let cpu_cleared;
    let memory_cleared;

    {
        ui.strong("CPU");
        ui.label(&hardware.cpu);
        let cores = match (hardware.physical_cores, hardware.logical_cores) {
            (Some(physical), Some(logical)) => {
                format!("{physical} cores · {logical} logical processors")
            }
            (None, Some(logical)) => format!("{logical} logical processors"),
            (Some(physical), None) => format!("{physical} cores"),
            (None, None) => "Core count unavailable".into(),
        };
        ui.label(cores);
        ui.label(format!("SIMD: {}", hardware.simd))
            .on_hover_text("Highest detected SIMD tier available to this process");

        if let Some(usage) = snapshot.cpu_usage {
            percent_meter(ui, usage / 100., "");
        } else if snapshot.cpu_available {
            ui.weak("CPU usage: waiting for two samples");
        } else {
            ui.weak("CPU usage unavailable");
        }

        average_meters(ui, snapshot.cpu_averages, |percent| {
            (percent / 100., String::new())
        });
        core_usage(ui, &snapshot.cores, core_period);

        cpu_cleared = process_list(ui, cpu_table, snapshot, &CPU);
    }

    section_separator(ui);

    {
        ui.strong("Memory");

        if let Some(installed) = hardware.installed_memory {
            ui.label(format!("{} installed", bytes(installed)));
        } else if let Some(memory) = &snapshot.memory {
            ui.label(format!("{} usable RAM", bytes(memory.total)));
        }

        if let Some(memory) = &snapshot.memory {
            let used = |used: u64| {
                let fraction = ratio(used, memory.total);
                let text = format!(
                    "{} / {} used · ",
                    short_bytes(used),
                    short_bytes(memory.total),
                );

                (fraction, text)
            };

            let (fraction, text) = used(memory.total.saturating_sub(memory.available));
            percent_meter(ui, fraction, &text);
            average_meters(ui, snapshot.memory_averages, |bytes| used(bytes as u64));
            ui.label(format!("{} available", bytes(memory.available)));
        } else {
            ui.label("Memory usage unavailable");
        }

        memory_cleared = process_list(ui, memory_table, snapshot, &MEMORY);
    }

    section_separator(ui);

    {
        ui.strong("Storage");

        if hardware.disks.is_empty() {
            ui.weak("No physical disks reported");
        }

        for disk in &hardware.disks {
            ui.label(&disk.name);
            ui.label(
                disk.capacity
                    .map_or_else(|| "Capacity unavailable".into(), bytes),
            );
        }

        if !snapshot.volumes.is_empty() {
            ui.add_space(6.);
            ui.strong("Volumes");
        }

        for volume in snapshot.volumes.iter() {
            let used = volume.total.saturating_sub(volume.available);
            ui.label(&volume.name);
            meter(
                ui,
                ratio(used, volume.total),
                format!(
                    "{} free / {}",
                    short_bytes(volume.available),
                    short_bytes(volume.total)
                ),
            );
            ui.add_space(4.);
        }
    }

    section_separator(ui);

    {
        ui.strong("GPUs");

        if hardware.gpus.is_empty() {
            ui.weak("No GPUs reported");
        }

        for gpu in &hardware.gpus {
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new(&gpu.name).strong());

                if let Some(memory) = gpu.memory {
                    ui.label(format!("{} memory", bytes(memory)));
                }
            });

            ui.horizontal_wrapped(|ui| {
                if gpu.driver_available == Some(false) {
                    ui.colored_label(ui.visuals().warn_fg_color, &gpu.status);
                } else {
                    ui.label(&gpu.status);
                }

                ui.label(format!(
                    "Driver: {}",
                    gpu.driver.as_deref().unwrap_or("version unavailable")
                ));
            });

            ui.add_space(4.);
        }
    }

    cpu_cleared || memory_cleared
}

/// A folding list of what each program is using of `measure`, now and on
/// average. Nothing here runs while it's folded. True when its Clear is clicked.
fn process_list(ui: &mut Ui, table: &mut Table, snapshot: &Snapshot, measure: &Measure) -> bool {
    let Some(processes) = &snapshot.processes else {
        ui.weak("Per-process usage unavailable");
        return false;
    };

    let mut clear = false;

    CollapsingHeader::new("Processes")
        .id_salt(measure.id)
        .show(ui, |ui| {
            ui.style_mut().interaction.selectable_labels = false;

            ui.horizontal_wrapped(|ui| {
                if search::search_box(ui, &mut table.search, &format!("{}_search", measure.id)) {
                    table.invalidate();
                }

                if ui
                    .add(Button::selectable(table.running_only, "Running only"))
                    .on_hover_text("Hide programs with nothing running")
                    .clicked()
                {
                    table.running_only = !table.running_only;
                    table.invalidate();
                }

                let stopped = processes.rows.iter().any(|row| row.instances == 0);

                clear = ui
                    .add_enabled(stopped, Button::new("Clear"))
                    .on_hover_text("Remove programs not running now, from both lists")
                    .clicked();
            });

            if let Some(ended) = process_rows(ui, table, processes, snapshot.sampled_at, measure) {
                table.terminate_error = status::terminate(&ended).err();
            }

            if table.shown.is_empty() {
                ui.label(RichText::new("No matches.").italics().weak());
            }

            if let Some(error) = &table.terminate_error {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }

            ui.weak(format!(
                "Recording for {}. Averages count only the time a process was running.",
                duration_text(processes.recorded)
            ));
        });

    clear
}

/// The table of a [process_list]. Its columns' headings sort it. Returns the
/// processes of a row whose Terminate was clicked.
fn process_rows(
    ui: &mut Ui,
    table: &mut Table,
    processes: &Processes,
    sampled_at: Instant,
    measure: &Measure,
) -> Option<Vec<ProcessId>> {
    let row_height = heading_height(ui);
    let figures_width = chars_width(ui, TextStyle::Body, 6.5);
    let heading = |period| match period {
        Period::Now => ("Now", measure.now_hint),
        Period::All => ("All", "Average over all the time it's run while recording"),
        Period::HalfHour => ("30m", "Average over the last 30 minutes it ran"),
        Period::Minute => ("1m", "Average over the last minute it ran"),
    };

    let mut terminate = None;

    TableBuilder::new(ui)
        .id_salt(measure.id)
        .striped(true)
        .sense(Sense::click())
        .cell_layout(Layout::right_to_left(Align::Center))
        .column(Column::remainder().at_least(60.).clip(true))
        .columns(Column::exact(figures_width), Period::ALL.len())
        .auto_shrink([false, true])
        .min_scrolled_height(0.)
        .max_scroll_height(PROCESS_LIST_MAX_HEIGHT)
        .header(row_height, |mut header| {
            header.col(|ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    if sort_button(ui, &mut table.sort, Sort::Name, "Name", "Sort by name") {
                        table.invalidate();
                    }
                });
            });

            for period in Period::ALL {
                let (label, hint) = heading(period);

                header.col(|ui| {
                    if sort_button(ui, &mut table.sort, Sort::Usage(period), label, hint) {
                        table.invalidate();
                    }
                });
            }
        })
        .body(|body| {
            // Here, so a click on a heading shows this frame.
            table.refresh(&processes.rows, measure.figures, sampled_at);

            body.rows(row_height, table.shown.len(), |mut row| {
                let process = &processes.rows[table.shown[row.index()]];
                let text = |text: &str| {
                    let text = RichText::new(text);

                    if process.instances == 0 {
                        text.weak()
                    } else {
                        text
                    }
                };

                row.col(|ui| {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        ui.add(
                            Label::new(text(&process.name))
                                .truncate()
                                .show_tooltip_when_elided(false),
                        )
                        .on_hover_ui(|ui| process_tooltip(ui, process));
                    });
                });

                for figure in (measure.figures)(process) {
                    let value = figure.map_or_else(|| "—".to_owned(), measure.text);

                    row.col(|ui| {
                        if !measure.percent {
                            ui.label(text(&value));
                            return;
                        }

                        // Inset from the tile's edge.
                        ui.add_space(TILE_PADDING);

                        let Some(percent) = figure else {
                            ui.label(text(&value));
                            return;
                        };

                        let mut fill = viridis(percent / 100.);

                        // Faded, as weak text, for a program not running.
                        if process.instances == 0 {
                            fill = ui.visuals().panel_fill.lerp_to_gamma(fill, 0.4);
                        }

                        ui.painter().rect_filled(ui.max_rect(), 0., fill);
                        ui.label(RichText::new(value).color(text_on(fill)));
                    });
                }

                if terminate_menu(&row.response(), process.running_now.len()) {
                    terminate = Some(process.running_now.clone());
                }
            });
        });

    terminate
}

/// A right-click menu with Terminate, for a row of `count` processes. True
/// when it's clicked.
pub(super) fn terminate_menu(response: &Response, count: usize) -> bool {
    let mut clicked = false;

    response.context_menu(|ui| {
        let hint = match count {
            1 => "End its process".to_owned(),
            count => format!("End its {count} processes"),
        };

        clicked = ui
            .add_enabled(count > 0, Button::new("Terminate"))
            .on_hover_text(hint)
            .on_disabled_hover_text("Nothing running")
            .clicked();
    });

    clicked
}

/// A table heading's row height: tall enough for its [sort_button], at any GUI
/// font size.
pub(super) fn heading_height(ui: &Ui) -> f32 {
    ui.spacing()
        .interact_size
        .y
        .max(ui.text_style_height(&TextStyle::Button) + 2. * ui.spacing().button_padding.y)
}

/// A column heading that sorts by `sort`. True when it sets `current`.
pub(super) fn sort_button<S: Copy + PartialEq>(
    ui: &mut Ui,
    current: &mut S,
    sort: S,
    label: &str,
    hint: &str,
) -> bool {
    let selected = *current == sort;

    if ui
        .add(Button::selectable(selected, label))
        .on_hover_text(hint)
        .clicked()
        && !selected
    {
        *current = sort;
        return true;
    }

    false
}

fn process_tooltip(ui: &mut Ui, process: &Row) {
    ui.strong(&*process.name);

    match process.instances {
        0 => ui.label("Not running"),
        1 => ui.label("1 process running"),
        count => ui.label(format!("{count} processes running")),
    };

    ui.label(format!(
        "Recorded running for {}",
        duration_text(process.running)
    ));
}

fn duration_text(duration: Duration) -> String {
    let seconds = duration.as_secs();

    match seconds {
        0..60 => format!("{seconds}s"),
        60..3600 => format!("{}m {:02}s", seconds / 60, seconds % 60),
        _ => format!("{}h {:02}m", seconds / 3600, seconds / 60 % 60),
    }
}

fn repaint(ctx: &Context) -> impl Fn() + Send + 'static {
    let ctx = ctx.clone();

    move || ctx.request_repaint()
}

/// A row: `label`'s button, then a spinner while `scan` runs, or `total` of
/// its result, or its error. True when clicked; the caller starts the scan.
fn scan_row<T: Send + 'static>(
    ui: &mut Ui,
    scan: &mut Scan<T>,
    label: &str,
    disabled_hint: Option<&str>,
    total: impl Fn(&T) -> String,
) -> bool {
    ui.horizontal(|ui| {
        let running = scan.running();
        let mut button = ui.add_enabled(disabled_hint.is_none() && !running, Button::new(label));

        if let Some(hint) = disabled_hint {
            button = button.on_disabled_hover_text(hint);
        }

        let clicked = button.clicked();

        if running || clicked {
            ui.spinner();
        } else {
            match &scan.result {
                Some(Ok(value)) => {
                    ui.strong(total(value));
                }
                Some(Err(e)) => {
                    ui.colored_label(ui.visuals().error_fg_color, e);
                }
                None => {}
            }
        }

        clicked
    })
    .inner
}

fn steam(scan: &mut Scan<Vec<SteamLibrary>>, home: Option<&Path>, ui: &mut Ui) {
    let total = |libraries: &Vec<SteamLibrary>| short_bytes(libraries.iter().map(|l| l.size).sum());

    if scan_row(ui, scan, "Space used by Steam", None, total) {
        scan.start(space::steam, repaint(ui.ctx()));
    }

    // Per library, when there are several.
    if !scan.running()
        && let Some(Ok(libraries)) = &scan.result
        && libraries.len() > 1
    {
        for library in libraries {
            ui.horizontal(|ui| {
                ui.add_space(ui.spacing().indent);
                ui.label(path_job(ui, &library.path, home));
                ui.weak(short_bytes(library.size));
            });
        }
    }

    ui.add_space(4.);
}

/// The Rust targets row, and its roots: the folders scanned. Returns whether
/// `roots` changed.
fn rust_targets(
    targets: &mut RustTargets,
    roots: &mut Vec<PathBuf>,
    bookmarks: &[PathBuf],
    home: Option<&Path>,
    ui: &mut Ui,
) -> bool {
    let RustTargets {
        scan,
        deletion,
        deleting,
    } = targets;

    // A finished deletion updates its root's results.
    if !deletion.running()
        && let Some(result) = deletion.result.take()
        && let Some(root) = deleting.take()
        && let Some(Ok(found)) = &mut scan.result
        && let Some(f) = found.iter_mut().find(|f| f.root == root)
    {
        match result {
            Ok(updated) => *f = updated,
            Err(e) => f.errors = vec![e],
        }
    }

    // Results for roots since removed don't count.
    let total = |found: &Vec<RootTargets>| {
        let (size, count) = found
            .iter()
            .filter(|f| roots.contains(&f.root))
            .fold((0, 0), |(size, count), f| {
                (size + f.size, count + f.targets.len())
            });
        let noun = if count == 1 { "folder" } else { "folders" };

        format!("{} · {count} {noun}", short_bytes(size))
    };
    let hint = if roots.is_empty() {
        Some("Add a root from bookmarks first")
    } else if deleting.is_some() {
        Some("Wait for the deletion to finish")
    } else {
        None
    };

    if scan_row(ui, scan, "Space used by Rust targets", hint, total) {
        let roots = roots.clone();
        scan.start(move || Ok(space::rust_targets(roots)), repaint(ui.ctx()));
    }

    let found = if scan.running() {
        None
    } else {
        scan.result.as_ref().and_then(|r| r.as_ref().ok())
    };
    let mut remove = None;
    let mut delete = None;

    for (i, root) in roots.iter().enumerate() {
        ui.horizontal(|ui| {
            ui.add_space(ui.spacing().indent);

            if ui.small_button("✕").on_hover_text("Remove root").clicked() {
                remove = Some(i);
            }

            ui.label(path_job(ui, root, home));

            let Some(f) = found.and_then(|found| found.iter().find(|f| f.root == *root)) else {
                return;
            };

            ui.strong(short_bytes(f.size))
                .on_hover_ui(|ui| target_list(ui, f));

            if deleting.as_ref() == Some(root) {
                ui.spinner();
            } else {
                let disabled_hint = if deleting.is_some() {
                    "Wait for the other deletion to finish"
                } else {
                    "No cargo target folders"
                };
                let enabled = deleting.is_none() && !f.targets.is_empty();

                if ui
                    .add_enabled(enabled, Button::new("Delete target folders"))
                    .on_hover_text("Delete the cargo target folders under this root")
                    .on_disabled_hover_text(disabled_hint)
                    .clicked()
                {
                    delete = Some((root.clone(), f.targets.clone()));
                }
            }

            if !f.errors.is_empty() {
                ui.colored_label(
                    ui.visuals().error_fg_color,
                    format!("{} not deleted", f.errors.len()),
                )
                .on_hover_ui(|ui| {
                    for e in &f.errors {
                        ui.label(e);
                    }
                });
            }
        });
    }

    if let Some((root, folders)) = delete {
        *deleting = Some(root.clone());
        deletion.start(
            move || Ok(space::delete_targets(root, folders)),
            repaint(ui.ctx()),
        );
    }

    let mut add = None;

    ui.horizontal(|ui| {
        ui.add_space(ui.spacing().indent);

        let mut candidates = bookmarks.iter().filter(|b| !roots.contains(b)).peekable();

        ui.add_enabled_ui(candidates.peek().is_some(), |ui| {
            ui.menu_button("Add root from bookmarks", |ui| {
                for bookmark in candidates {
                    if ui.button(path_job(ui, bookmark, home)).clicked() {
                        add = Some(bookmark.clone());
                    }
                }
            })
            .response
            .on_hover_text("Searched recursively for cargo target folders")
            .on_disabled_hover_text("No bookmarks to add");
        });
    });

    if let Some(i) = remove {
        roots.remove(i);
    }

    if let Some(root) = &add {
        roots.push(root.clone());
    }

    remove.is_some() || add.is_some()
}

/// A root's biggest target folders, by crate.
fn target_list(ui: &mut Ui, found: &RootTargets) {
    const SHOWN: usize = 12;

    if found.targets.is_empty() {
        ui.weak("No cargo target folders");
        return;
    }

    for target in found.targets.iter().take(SHOWN) {
        let krate = target.path.parent().unwrap_or(&target.path);
        let name = match krate.strip_prefix(&found.root) {
            Ok(rel) if !rel.as_os_str().is_empty() => rel.display().to_string(),
            _ => ".".into(),
        };

        ui.label(format!("{}  {name}", short_bytes(target.size)));
    }

    let more = found.targets.len().saturating_sub(SHOWN);

    if more > 0 {
        ui.weak(format!("{more} more"));
    }
}

fn meter(ui: &mut Ui, fraction: f32, text: impl Into<WidgetText>) -> Response {
    let bar = ProgressBar::new(fraction.clamp(0., 1.))
        .text(text)
        .animate(false);

    let bar = if fraction >= 0.9 {
        bar.fill(ui.visuals().warn_fg_color)
    } else {
        bar
    };

    ui.add(bar)
}

/// A [meter] whose text is `prefix`, then `fraction` as a percent, colored by
/// [viridis].
fn percent_meter(ui: &mut Ui, fraction: f32, prefix: &str) -> Response {
    let percent = fraction * 100.;
    let font = FontSelection::Style(TextStyle::Button);
    let valign = ui.text_valign();

    let mut job = LayoutJob::default();
    RichText::new(prefix).append_to(&mut job, ui.style(), font.clone(), valign);
    RichText::new(format!("{percent:.0}%"))
        .color(viridis_text(fraction, ui.visuals().dark_mode))
        .append_to(&mut job, ui.style(), font, valign);

    meter(ui, fraction, job)
}

/// Meters for `averages`, below its "now" one. `figure` gives the fraction for
/// an average, and the text before its percent.
fn average_meters(ui: &mut Ui, averages: Averages, figure: impl Fn(f32) -> (f32, String)) {
    for (average, label, hint) in [
        (
            averages.minute,
            "1m",
            "Average over the last minute this panel was open",
        ),
        (
            averages.half_hour,
            "30m",
            "Average over the last 30 minutes this panel was open",
        ),
    ] {
        let Some(average) = average else {
            continue;
        };

        let (fraction, text) = figure(average);
        percent_meter(ui, fraction, &format!("{label} avg · {text}")).on_hover_text(hint);
    }
}

/// A per-core period's button label and hint.
fn core_period_text(period: CorePeriod) -> (&'static str, &'static str) {
    match period {
        CorePeriod::Now => ("Now", "Use since the last reading"),
        CorePeriod::Minute => ("1m avg", "Average over the last minute this panel was open"),
        CorePeriod::HalfHour => (
            "30m avg",
            "Average over the last 30 minutes this panel was open",
        ),
    }
}

/// Each logical processor's use over `period`, as many to a line as fit, below
/// buttons that pick it. Monospaced and padded alike, so they hold still as the
/// figures change.
fn core_usage(ui: &mut Ui, cores: &[Core], period: &mut CorePeriod) {
    let Some(last) = cores.last() else {
        return;
    };

    ui.horizontal(|ui| {
        for choice in CorePeriod::ALL {
            let (label, hint) = core_period_text(choice);
            ui.selectable_value(period, choice, label)
                .on_hover_text(hint);
        }
    });

    let (_, hint) = core_period_text(*period);
    let name_width = (last.id + 1).to_string().len();
    let font = TextStyle::Monospace.resolve(ui.style());
    let label = ui.visuals().text_color();

    ui.horizontal_wrapped(|ui| {
        ui.style_mut().interaction.selectable_labels = false;

        for core in cores {
            // The figure on a tile of its viridis color, padded so tiles match.
            let (figure, format) = match core.usage(*period) {
                Some(usage) => {
                    let fill = viridis(usage / 100.);
                    let format = TextFormat {
                        background: fill,
                        ..TextFormat::simple(font.clone(), text_on(fill))
                    };

                    (format!(" {usage:>3.0}% "), format)
                }
                None => (
                    format!(" {:>3}% ", "—"),
                    TextFormat::simple(font.clone(), label),
                ),
            };

            let mut job = LayoutJob::default();
            job.append(
                &format!("{:>name_width$}:", core.id + 1),
                0.,
                TextFormat::simple(font.clone(), label),
            );
            job.append(&figure, 2., format);

            // Kept whole, so a cell never breaks across lines.
            ui.add(Label::new(job).extend()).on_hover_text(hint);
        }
    });
}

/// The most a [viridis] color's relative luminance may be on a light theme:
/// 4.5:1 contrast against white.
const LIGHT_MAX_LUMINANCE: f32 = 1.05 / 4.5 - 0.05;

/// Relative luminance where black and white text contrast equally with a fill.
const BLACK_TEXT_MIN_LUMINANCE: f32 = 0.179;

/// `fraction`, from 0 to 1, on the [VIRIDIS] scale reversed: yellow to purple.
fn viridis(fraction: f32) -> Color32 {
    let position = (1. - fraction.clamp(0., 1.)) * (VIRIDIS.len() - 1) as f32;
    let i = (position as usize).min(VIRIDIS.len() - 2);

    VIRIDIS[i].lerp_to_gamma(VIRIDIS[i + 1], position - i as f32)
}

/// [viridis], for text. On a light theme, its bright end is darkened to stay
/// readable.
fn viridis_text(fraction: f32, dark_mode: bool) -> Color32 {
    let color = viridis(fraction);
    let luminance = luminance(color);

    if dark_mode || luminance <= LIGHT_MAX_LUMINANCE {
        return color;
    }

    // Scaled in linear light, which keeps its hue.
    let linear = Rgba::from(color);
    let scale = LIGHT_MAX_LUMINANCE / luminance;

    Rgba::from_rgb(linear.r() * scale, linear.g() * scale, linear.b() * scale).into()
}

/// Relative luminance, as WCAG defines it.
fn luminance(color: Color32) -> f32 {
    let linear = Rgba::from(color);

    0.2126 * linear.r() + 0.7152 * linear.g() + 0.0722 * linear.b()
}

/// Black or white, whichever reads better on `fill`.
fn text_on(fill: Color32) -> Color32 {
    if luminance(fill) > BLACK_TEXT_MIN_LUMINANCE {
        Color32::BLACK
    } else {
        Color32::WHITE
    }
}

fn ratio(used: u64, total: u64) -> f32 {
    if total == 0 {
        return 0.;
    }

    (used as f64 / total as f64).clamp(0., 1.) as f32
}

const MIB: f64 = 1024. * 1024.;
const GIB: f64 = MIB * 1024.;
const TIB: f64 = GIB * 1024.;

/// The display unit for a byte count: (divisor, decimal places, suffix).
fn byte_unit(value: u64) -> (f64, usize, &'static str) {
    let value = value as f64;

    if value >= TIB {
        return (TIB, 1, "TiB");
    }

    if value >= GIB {
        return (GIB, 1, "GiB");
    }

    (MIB, 0, "MiB")
}

fn bytes(value: u64) -> String {
    let (divisor, precision, suffix) = byte_unit(value);
    format!("{:.precision$} {suffix}", value as f64 / divisor)
}

/// As [bytes], with a one-letter unit and no decimals from 100 up, e.g. "500 G", "1.8 T".
fn short_bytes(value: u64) -> String {
    let (divisor, precision, suffix) = byte_unit(value);
    let scaled = value as f64 / divisor;
    let precision = if scaled >= 100. { 0 } else { precision };

    format!("{scaled:.precision$} {}", &suffix[..1])
}
