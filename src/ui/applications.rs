use std::{
    collections::HashMap,
    mem,
    sync::{Arc, mpsc},
    thread,
    time::{Duration, Instant},
};

use egui::{
    Align, Context, Image, Label, Layout, Sense, TextStyle, TextWrapMode, TextureHandle,
    TextureOptions, Ui, WidgetText, vec2,
};
use egui_extras::{Column, TableBuilder};

use super::system_status::{self, CPU, MEMORY, sort_button, terminate_menu};
use crate::{
    applications::{self, Meter, Snapshot},
    state::State,
    system_status::processes::highest_first,
};

pub(super) const COL_WIDTH: f32 = 300.;
pub(super) const MIN_COL_WIDTH: f32 = 220.;
const ICON_SIZE: f32 = 20.;
const REFRESH_INTERVAL: Duration = Duration::from_secs(2);

/// The sampler's [Meter] comes back with its result, for the next sample.
type Sample = (Result<Snapshot, String>, Meter);

/// What the list is in order of. Use is highest first.
#[derive(Clone, Copy, Default, PartialEq)]
enum Sort {
    #[default]
    Name,
    Cpu,
    Memory,
}

#[derive(Default)]
pub struct Panel {
    snapshot: Arc<Snapshot>,
    rows: Vec<String>,
    sort: Sort,
    icons: HashMap<String, TextureHandle>,
    error: Option<String>,
    /// Why the last row clicked didn't come forward, or the last Terminate
    /// failed.
    action_error: Option<String>,
    meter: Meter,
    pending: Option<mpsc::Receiver<Sample>>,
    next: Option<Instant>,
}

impl Panel {
    fn refresh(&mut self, ctx: &Context) {
        if let Some(pending) = &self.pending {
            let result = match pending.try_recv() {
                Ok((result, meter)) => {
                    self.meter = meter;
                    result
                }
                Err(mpsc::TryRecvError::Empty) => return,
                Err(mpsc::TryRecvError::Disconnected) => {
                    Err("The application list could not be refreshed.".into())
                }
            };
            self.pending = None;
            self.next = Some(Instant::now() + REFRESH_INTERVAL);
            match result {
                Ok(snapshot) => {
                    self.icons.retain(|id, _| snapshot.apps.contains_key(id));
                    self.rows = snapshot.apps.keys().cloned().collect();
                    self.snapshot = Arc::new(snapshot);
                    self.sort_rows();
                    self.error = None;
                }
                Err(error) => self.error = Some(error),
            }
        }
        if let Some(next) = self.next
            && let Some(delay) = next.checked_duration_since(Instant::now())
        {
            ctx.request_repaint_after(delay);
            return;
        }

        let (send, receive) = mpsc::channel();
        let previous = Arc::clone(&self.snapshot);
        let mut meter = mem::take(&mut self.meter);
        let wake = ctx.clone();
        match thread::Builder::new()
            .name("applications".into())
            .spawn(move || {
                let result = applications::sample(&previous, &mut meter);
                let _ = send.send((result, meter));
                wake.request_repaint();
            }) {
            Ok(_) => self.pending = Some(receive),
            Err(error) => {
                self.error = Some(format!("Could not read running applications: {error}"));
                self.next = Some(Instant::now() + REFRESH_INTERVAL);
                ctx.request_repaint_after(REFRESH_INTERVAL);
            }
        }
    }

    /// Orders [Self::rows] by [Self::sort], with ties by name.
    fn sort_rows(&mut self) {
        let snapshot = &self.snapshot;
        let sort = self.sort;
        let figure = |id: &String| {
            let usage = snapshot.usage.get(id);

            match sort {
                Sort::Name => None,
                Sort::Cpu => usage.and_then(|usage| usage.cpu),
                Sort::Memory => usage.map(|usage| usage.memory as f32),
            }
        };

        self.rows
            .sort_by_cached_key(|id| (snapshot.apps[id].name.to_lowercase(), id.clone()));

        // Stable, so ties stay in name order.
        if sort != Sort::Name {
            self.rows
                .sort_by(|a, b| highest_first(figure(a), figure(b)));
        }
    }
}

pub(super) fn draw(state: &mut State, ui: &mut Ui) {
    super::panel_header(
        ui,
        super::panes::Pane::Applications.title(),
        &mut state.ui.panel_vis.applications,
    );
    if !state.ui.panel_vis.applications {
        return;
    }
    let panel = &mut state.ui.applications;
    panel.refresh(ui.ctx());
    if let Some(error) = &panel.error {
        ui.weak(error);
        return;
    }
    if let Some(notice) = panel.snapshot.notice {
        ui.weak(notice);
    }
    if let Some(error) = &panel.action_error {
        ui.weak(error);
    }
    if panel.rows.is_empty() {
        if panel.next.is_none() {
            ui.spinner();
        } else {
            ui.weak("No running applications found.");
        }
        return;
    }
    let heading_height = system_status::heading_height(ui);
    let row_height = heading_height.max(ICON_SIZE);
    let figures_width = super::chars_width(ui, TextStyle::Body, 6.5);
    // Wide enough for its figures and its heading's button.
    let column_width = |heading: &str| {
        let text = WidgetText::from(heading).into_galley(
            ui,
            Some(TextWrapMode::Extend),
            f32::INFINITY,
            TextStyle::Button,
        );

        figures_width.max(text.size().x + 2. * ui.spacing().button_padding.x)
    };
    let (cpu_width, memory_width) = (column_width("CPU"), column_width("Memory"));
    let mut sort = panel.sort;
    let mut clicked = None;
    let mut terminate = None;

    TableBuilder::new(ui)
        .id_salt("applications")
        .striped(true)
        .sense(Sense::click())
        .cell_layout(Layout::right_to_left(Align::Center))
        .column(Column::remainder().at_least(40.).clip(true))
        .column(Column::exact(cpu_width))
        .column(Column::exact(memory_width))
        .auto_shrink([false, false])
        .min_scrolled_height(0.)
        .max_scroll_height(f32::INFINITY)
        .header(heading_height, |mut header| {
            header.col(|ui| {
                ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                    sort_button(ui, &mut sort, Sort::Name, "Name", "Sort by name");
                });
            });
            header.col(|ui| {
                sort_button(ui, &mut sort, Sort::Cpu, "CPU", "Sort by CPU use");
            });
            header.col(|ui| {
                sort_button(ui, &mut sort, Sort::Memory, "Memory", "Sort by memory use");
            });
        })
        .body(|body| {
            body.rows(row_height, panel.rows.len(), |mut row| {
                let id = &panel.rows[row.index()];
                let app = &panel.snapshot.apps[id];
                let usage = panel.snapshot.usage.get(id);

                row.col(|ui| {
                    ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                        let size = vec2(ICON_SIZE, ICON_SIZE);
                        if let Some(icon) = &app.icon {
                            let texture = panel.icons.entry(id.clone()).or_insert_with(|| {
                                ui.ctx().load_texture(
                                    format!("app-icon:{id}"),
                                    icon.clone(),
                                    TextureOptions::LINEAR,
                                )
                            });
                            ui.add_sized(
                                size,
                                Image::from_texture(&*texture).fit_to_exact_size(size),
                            );
                        } else {
                            ui.allocate_space(size);
                        }

                        // Not selectable, so a click reaches the row.
                        ui.add(Label::new(&app.name).truncate().selectable(false))
                            .on_hover_text(&app.name);
                    });
                });

                let cpu = usage
                    .and_then(|usage| usage.cpu)
                    .map_or_else(|| "—".to_owned(), CPU.text);
                row.col(|ui| figure(ui, cpu, CPU.now_hint));

                let memory = usage.map_or_else(
                    || "—".to_owned(),
                    |usage| (MEMORY.text)(usage.memory as f32),
                );
                row.col(|ui| figure(ui, memory, MEMORY.now_hint));

                let response = row.response();

                if response.clicked() {
                    clicked = Some(id.clone());
                }

                if terminate_menu(&response, panel.snapshot.process_count(id)) {
                    terminate = Some(id.clone());
                }
            });
        });

    if sort != panel.sort {
        panel.sort = sort;
        panel.sort_rows();
    }

    if let Some(id) = clicked {
        panel.action_error = applications::activate(&panel.snapshot, &id).err();
    }

    if let Some(id) = terminate {
        panel.action_error = applications::terminate(&panel.snapshot, &id).err();
    }
}

/// An app's use of something. `hint` says what, for one process.
fn figure(ui: &mut Ui, text: String, hint: &str) {
    ui.add(Label::new(text).selectable(false))
        .on_hover_ui(|ui| {
            ui.label(hint);
            ui.weak("Summed over its processes, and those they started");
        });
}
