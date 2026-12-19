//! Variable-height scrollback. Only visible lines enter egui's galley cache.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use egui::{
    Color32, Context, CursorIcon, Event, FontId, Galley, Id, Key, KeyboardShortcut, Modifiers,
    Rect, RichText, ScrollArea, Sense, TextEdit, TextStyle, Ui,
    os::OperatingSystem,
    text::CCursor,
    text_selection::{CCursorRange, TextCursorState, visuals::paint_text_selection},
    vec2,
};

use super::{
    COLOR_BRANCH, COLOR_HIS, clipboard, grid,
    line_edit::{self, Edit, LineKey},
    scratchpad,
};
use crate::{
    OutType, files, path_color,
    path_color::Part,
    remote::Remote,
    state::State,
    submit_command,
    terminal::{Cursor, Line, Metrics, Output, Selection},
};

fn color(kind: OutType) -> Color32 {
    match kind {
        OutType::Prompt => COLOR_PROMPT,
        OutType::StdOut => COLOR_STDOUT,
        OutType::StdErr => COLOR_STDERR,
        OutType::StdErrOk => COLOR_STDERR_OK,
    }
}

fn galley(ui: &Ui, line: &Line, font: &FontId, width: f32) -> Arc<Galley> {
    ui.fonts_mut(|fonts| fonts.layout_job(line.job(font, color(line.kind), width)))
}

fn row_at(offsets: &[f32], y: f32) -> usize {
    offsets
        .partition_point(|&at| at <= y)
        .saturating_sub(1)
        .min(offsets.len().saturating_sub(2))
}

/// Keep the top line in place as rows above it rewrap or leave scrollback.
fn top_line(out: &Output, y: f32) -> (usize, f32) {
    let (Some(previous), Some(first)) = (out.first_measured, out.lines.front()) else {
        return (0, 0.);
    };

    let old = row_at(&out.offsets, y);
    let removed = first.id.saturating_sub(previous) as usize;
    if old < removed {
        return (0, 0.);
    }

    (
        (old - removed).min(out.lines.len() - 1),
        y - out.offsets[old],
    )
}

/// Measure the viewport first. Offscreen lines keep estimated heights until measured.
fn measure(out: &mut Output, ui: &Ui, font: &FontId, width: f32, viewport: Rect) -> f32 {
    let metrics = Metrics {
        font: font.clone(),
        width,
        pixels_per_point: ui.ctx().pixels_per_point(),
        spacing: ui.spacing().item_spacing.y,
    };
    let resized = out.metrics.as_ref() != Some(&metrics);
    if !resized && out.measured_revision == Some(out.revision()) {
        return viewport.min.y;
    }

    let (top, mut inset) = top_line(out, viewport.min.y);
    if resized {
        for line in &mut out.lines {
            line.height = None;
        }
    }

    let spacing = metrics.spacing;
    let ppp = metrics.pixels_per_point;
    let ascii_width = ui.fonts_mut(|fonts| {
        (b' '..=b'~')
            .map(|c| fonts.glyph_width(font, c as char))
            .fold(0., f32::max)
    });
    let row_height = ui.fonts_mut(|fonts| {
        fonts
            .layout_no_wrap("Mg".into(), font.clone(), Color32::WHITE)
            .size()
            .y
    });

    let visible_height = |line: &mut Line| {
        if let Some(height) = line.height {
            return height;
        }

        let height = galley(ui, line, font, width).size().y;
        line.height = Some(height);

        height
    };

    let mut remaining = viewport.height() + spacing;
    let before = if out.follow_tail {
        out.lines.len()
    } else {
        for (i, line) in out.lines.iter_mut().enumerate().skip(top) {
            let height = visible_height(line) + spacing;
            if i == top {
                inset = inset.min((height - 1.).max(0.));
                remaining += inset;
            }

            remaining -= height;
            if remaining <= 0. {
                break;
            }
        }

        top
    };

    if remaining > 0. {
        for line in out.lines.range_mut(..before).rev() {
            remaining -= visible_height(line) + spacing;
            if remaining <= 0. {
                break;
            }
        }
    }

    // Defer expensive offscreen wrapping while the window is changing size.
    let mut start = None;
    let mut pending = false;
    let mut y = 0.;
    let mut old_y = 0.;
    out.offsets.resize(out.lines.len() + 1, 0.);

    for (i, line) in out.lines.iter_mut().enumerate() {
        let old_end = out.offsets[i + 1];
        if line.height.is_none() {
            if line.text.len() as f32 * ascii_width + 2. <= width
                && line.text.bytes().all(|b| (b' '..=b'~').contains(&b))
            {
                line.height = Some(row_height);
            } else if !resized
                && !pending
                && start.get_or_insert_with(Instant::now).elapsed() < Duration::from_millis(1)
            {
                // Don't fill the galley cache with offscreen lines.
                let job = Arc::new(line.job(font, color(line.kind), width));
                line.height =
                    Some(ui.fonts_mut(|fonts| {
                        egui::epaint::text::layout(fonts.fonts, ppp, job).size().y
                    }));
            } else {
                pending = true;
            }
        }

        let estimate = (old_end - old_y - spacing).max(row_height);
        y += line.height.unwrap_or(estimate) + spacing;
        out.offsets[i + 1] = y;
        old_y = old_end;
    }

    out.metrics = Some(metrics);
    out.first_measured = out.lines.front().map(|line| line.id);
    out.measured_revision = (!pending).then(|| out.revision());

    if pending {
        ui.request_repaint();
    }

    let bottom = (y - spacing - viewport.height()).max(0.);
    if out.follow_tail {
        return bottom;
    }

    (out.offsets[top] + inset).min(bottom)
}

pub(super) fn show(out: &mut Output, ui: &mut Ui) {
    if out.truncated {
        ui.label(
            egui::RichText::new("Older output discarded (scrollback limit).")
                .small()
                .weak(),
        );
    }

    let font = TextStyle::Monospace.resolve(ui.style());
    let scroll_salt = ("term_out_scroll", out.id);
    let scroll = ScrollArea::vertical()
        .id_salt(scroll_salt)
        .auto_shrink([false, false])
        .stick_to_bottom(true)
        .animated(false);

    let output = scroll.show_viewport(ui, |ui, viewport| {
        let width = ui.available_width().max(1.);
        let offset = measure(out, ui, &font, width, viewport);
        let shift = vec2(0., viewport.min.y - offset);
        if shift.y != 0. {
            ui.scroll_with_delta(shift);
        }

        let viewport = viewport.translate(-shift);
        let origin = ui.max_rect().min + shift;
        let height =
            (out.offsets.last().copied().unwrap_or(0.) - ui.spacing().item_spacing.y).max(0.);
        ui.set_min_height(height);
        let visible_rect = Rect::from_min_max(
            origin + viewport.min.to_vec2(),
            origin + viewport.max.to_vec2(),
        )
        .intersect(ui.clip_rect());

        let response = ui
            .interact(
                Rect::from_min_size(origin, vec2(width, height.max(viewport.height()))),
                ui.id().with(("terminal_selection", out.id)),
                Sense::click_and_drag() - Sense::FOCUSABLE,
            )
            .on_hover_cursor(CursorIcon::Text);

        let pressed = ui.input(|i| i.pointer.primary_pressed());
        let down = ui.input(|i| i.pointer.primary_down());
        let pointer = ui.input(|i| i.pointer.interact_pos());
        if pressed && !response.hovered() {
            out.selection = None;
            out.dragging = false;
        }

        if !out.lines.is_empty() {
            if let Some(pointer) =
                pointer.filter(|_| (pressed && response.hovered()) || out.dragging)
            {
                // Clamp to the viewport while dragging outside it; scrolling
                // below brings further rows into the next bounded pass.
                let pointer = visible_rect.clamp(pointer);
                let i = row_at(&out.offsets, pointer.y - origin.y);
                let line = &out.lines[i];
                let at = origin + vec2(0., out.offsets[i]);
                let layout = galley(ui, line, &font, width);
                let local = layout.cursor_from_pos(pointer - at);
                let cursor = Cursor {
                    line: line.id,
                    character: local.index.0,
                };
                if response.double_clicked() || response.triple_clicked() {
                    let mut selection = TextCursorState::default();
                    selection.pointer_interaction(ui, &response, local, &layout, false);
                    if let Some(range) = selection.char_range() {
                        out.selection = Some(Selection {
                            anchor: Cursor {
                                line: line.id,
                                character: range.secondary.index.0,
                            },
                            head: Cursor {
                                line: line.id,
                                character: range.primary.index.0,
                            },
                        });
                    }
                } else if pressed && response.hovered() {
                    let anchor = if ui.input(|i| i.modifiers.shift) {
                        out.selection.map_or(cursor, |s| s.anchor)
                    } else {
                        cursor
                    };
                    out.selection = Some(Selection {
                        anchor,
                        head: cursor,
                    });
                    out.dragging = true;
                    // A terminal selection takes over from label selections
                    // in other panels, without moving keyboard input focus.
                    ui.ctx()
                        .with_plugin(|s: &mut egui::text_selection::LabelSelectionState| {
                            s.clear_selection()
                        });
                } else if out.dragging && (down || ui.input(|i| i.pointer.primary_released())) {
                    if let Some(selection) = &mut out.selection {
                        selection.head = cursor;
                    }
                }
            }
            if out.dragging
                && down
                && let Some(pointer) = ui.input(|i| i.pointer.interact_pos())
            {
                let delta = if pointer.y < visible_rect.top() {
                    (visible_rect.top() - pointer.y).min(40.)
                } else if pointer.y > visible_rect.bottom() {
                    (visible_rect.bottom() - pointer.y).max(-40.)
                } else {
                    0.
                };
                if delta != 0. {
                    ui.scroll_with_delta(vec2(0., delta));
                    ui.ctx().request_repaint();
                }
            }

            let first = row_at(&out.offsets, viewport.min.y).saturating_sub(1);
            let last = (row_at(&out.offsets, viewport.max.y) + 2).min(out.lines.len());
            for i in first..last {
                let line = &out.lines[i];
                let at = origin + vec2(0., out.offsets[i]);
                let mut layout = galley(ui, line, &font, width);
                if let Some(selection) = out.selection {
                    let (start, end) = selection.sorted();
                    if start.line <= line.id && line.id <= end.line {
                        let from = if start.line == line.id {
                            start.character
                        } else {
                            0
                        };
                        let to = if end.line == line.id {
                            end.character
                        } else {
                            line.text.chars().count()
                        };
                        paint_text_selection(
                            &mut layout,
                            ui.visuals(),
                            &CCursorRange::two(CCursor::new(from), CCursor::new(to)),
                            None,
                        );
                        if line.id < end.line {
                            let cursor = layout.pos_from_cursor(layout.end());
                            ui.painter().rect_filled(
                                Rect::from_min_size(
                                    at + cursor.min.to_vec2(),
                                    vec2(cursor.height() / 2., cursor.height()),
                                ),
                                0.,
                                ui.visuals().selection.bg_fill,
                            );
                        }
                    }
                }
                ui.interact(
                    Rect::from_min_size(at, layout.size()),
                    ui.id().with(line.id),
                    Sense::hover(),
                )
                .widget_info(|| {
                    egui::WidgetInfo::labeled(egui::WidgetType::Label, true, &line.text)
                });
                ui.painter().galley(at, layout, color(line.kind));
            }
        }
        if !down {
            out.dragging = false;
        }
    });

    out.follow_tail = output.state.offset.y >= output.content_size.y - output.inner_rect.height();
    clipboard::copy_output_on_right_click(ui, output.inner_rect, out.has_selection());
    if clipboard::take_output_copy(ui.ctx())
        && let Some(text) = out.selected_text()
    {
        ui.ctx().copy_text(text);
    }
}

/// Bookmarks the active tab's cwd, or removes its bookmark, from anywhere in
/// the window, the PATH window included: Ctrl+B, as in the CLI (where it only
/// adds). Cmd+B on Mac. Not in the file viewer, whose keys are its own, nor
/// while a full-screen program has the keyboard (see `ui::draw`).
pub const TOGGLE_BOOKMARK: KeyboardShortcut = KeyboardShortcut::new(Modifiers::COMMAND, Key::B);

/// Act on [TOGGLE_BOOKMARK] if it was pressed this frame, and remove its key
/// events, so no widget also sees them. Holding it down toggles just once.
/// Modifiers must match exactly, as for the tab shortcuts (see [tab_keys]).
///
/// [tab_keys]: super::tab_keys
pub fn toggle_bookmark_key(state: &mut State, ctx: &Context) {
    if take_shortcut(ctx, TOGGLE_BOOKMARK) {
        let msg = state.toggle_bookmark_cwd();
        state.push_out(msg, OutType::StdOut);
    }
}

/// Shows or hides the terminal pane from anywhere in the window, as in
/// JetBrains IDEs.
pub const TOGGLE_TERMINAL: KeyboardShortcut = KeyboardShortcut::new(Modifiers::ALT, Key::F12);

/// Act on [TOGGLE_TERMINAL] if it was pressed this frame, and remove its key
/// events, as for [toggle_bookmark_key]. Showing the terminal moves the
/// keyboard to it: to the input box, or to a full-screen program's screen
/// while one runs.
pub fn toggle_terminal_key(state: &mut State, ctx: &Context) {
    if !take_shortcut(ctx, TOGGLE_TERMINAL) {
        return;
    }
    let shown = &mut state.ui.panel_vis.terminal;
    *shown = !*shown;
    if !*shown {
        return;
    }

    if state.grid_here() {
        ctx.memory_mut(|m| m.request_focus(grid::grid_id()));
    } else {
        state.ui.focus_input = true;
    }
}

/// Whether `shortcut` was pressed this frame, after removing its key events.
/// A held key counts once.
pub fn take_shortcut(ctx: &Context, shortcut: KeyboardShortcut) -> bool {
    ctx.input_mut(|i| {
        let mut pressed = false;
        i.events.retain(|event| match event {
            Event::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
                ..
            } if *key == shortcut.logical_key && modifiers.matches_exact(shortcut.modifiers) => {
                pressed |= !repeat;
                false
            }
            _ => true,
        });
        pressed
    })
}

/// Alt + these cd the active tab to the first Files panel shortcuts (see
/// [files::shortcuts]): Home, Desktop, Downloads, app data, programs, and on
/// Windows, per-user programs. Cmd+Option on Mac, where Option + a key types
/// a symbol.
const FOLDER_KEYS: &[Key] = if cfg!(windows) {
    &[
        Key::Backtick,
        Key::Num1,
        Key::Num2,
        Key::Num3,
        Key::Num4,
        Key::Num5,
    ]
} else {
    &[Key::Backtick, Key::Num1, Key::Num2, Key::Num3, Key::Num4]
};

/// The modifiers [FOLDER_KEYS] take on this OS.
fn folder_mods(ctx: &Context) -> Modifiers {
    if ctx.os() == OperatingSystem::Mac {
        Modifiers::MAC_CMD | Modifiers::ALT
    } else {
        Modifiers::ALT
    }
}

/// The key for the Files panel shortcut at index `i`, if it has one.
pub fn folder_shortcut(ctx: &Context, i: usize) -> Option<KeyboardShortcut> {
    let key = *FOLDER_KEYS.get(i)?;

    Some(KeyboardShortcut::new(folder_mods(ctx), key))
}

/// Act on the [FOLDER_KEYS] pressed this frame, and remove their key events,
/// as for [toggle_bookmark_key]. Holding one down goes just once. As with the
/// buttons, a dir that doesn't exist is skipped.
pub fn folder_keys(state: &mut State, ctx: &Context) {
    let pattern = folder_mods(ctx);

    let jumps = ctx.input_mut(|i| {
        let mut jumps = Vec::new();
        let mut taken = false;
        i.events.retain(|event| {
            let Event::Key {
                key,
                pressed: true,
                repeat,
                modifiers,
                ..
            } = event
            else {
                return true;
            };
            if !modifiers.matches_exact(pattern) {
                return true;
            }
            let Some(n) = FOLDER_KEYS.iter().position(|k| k == key) else {
                return true;
            };

            taken = true;
            if !repeat {
                jumps.push(n);
            }
            false
        });
        // Don't also type the character into the input box.
        if taken {
            i.events.retain(|e| !matches!(e, Event::Text(_)));
        }
        jumps
    });
    if jumps.is_empty() {
        return;
    }

    let mut shortcuts = files::shortcuts(state.home.as_deref());
    for n in jumps {
        if let Some(dir) = shortcuts[n].dir.take().filter(|d| d.is_dir()) {
            state.change_dir(dir);
        }
    }
}

/// The CLI input box's id, so [focus_input_key] can tell when it has focus.
fn input_id() -> Id {
    Id::new("cli_input")
}

/// Pasted text as the input box takes it: one command per line, ending in
/// `\n` whatever the clipboard used, and no trailing newline, so the caret
/// lands at the end of the last command.
fn paste_lines(text: &str) -> String {
    text.replace("\r\n", "\n")
        .replace('\r', "\n")
        .trim_end_matches('\n')
        .to_string()
}

/// Tab, from anywhere in the window, empties the CLI input and moves the
/// keyboard to it, in place of egui's moving focus to the next widget. Not
/// in the input itself, where Tab autocompletes, in the Scratchpad, where it
/// indents unless set not to (see [scratchpad::Scratchpad::keeps_tab]), or
/// while a popup is up, where it moves between the popup's buttons. While a
/// full-screen program runs, its screen stands in for the input, so Tab
/// moves the keyboard there instead. Either way, a hidden terminal is shown.
pub fn focus_input_key(state: &mut State, ctx: &Context) {
    if ctx.memory(|m| {
        m.has_focus(input_id())
            || (m.has_focus(scratchpad::edit_id()) && state.ui.scratchpad.keeps_tab())
            || m.top_modal_layer().is_some()
    }) {
        return;
    }

    let pressed = ctx.input_mut(|i| {
        let mut pressed = false;
        i.events.retain(|event| match event {
            Event::Key {
                key: Key::Tab,
                pressed: true,
                modifiers,
                ..
            } if modifiers.is_none() => {
                pressed = true;
                false
            }
            _ => true,
        });
        pressed
    });
    if !pressed {
        return;
    }

    // egui already read the Tab, at the start of the frame, as a move to
    // the next widget.
    ctx.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    state.ui.panel_vis.terminal = true;

    if state.grid_here() {
        ctx.memory_mut(|m| m.request_focus(grid::grid_id()));
        return;
    }
    let i = state.ui.active_tab;
    state.ui.cli_input[i].clear();
    state.reset_history_nav();
    state.ui.focus_input = true;
}

/// The input row: prompt line on top, with an edit beneath it that wraps long
/// input onto extra rows. Enter submits. When the user is recalling a history entry via Up/Down or
/// a recent dir via Left/Right, a green ` his N` / ` cd N` label is
/// inserted between the cwd and the `$`.
pub fn term_in(state: &mut State, ui: &mut Ui) {
    // Scale the prompt labels and input box with the chosen font size. Both
    // resolve `Monospace`, so overriding it on this panel's `ui` is enough.
    set_mono_size(ui, state.font_size);
    let active = state.ui.active_tab;
    let (his_cursor, cd_cursor) = state.active_nav_cursors();
    // Locally, the cwd's directories are color-coded (see [path_color]), with
    // the `*` and separators left in the prompt color.
    let cwd_parts = if state.is_remote() {
        vec![Part::plain(state.cwd_display())]
    } else {
        let mut parts = vec![Part::plain(state.cwd_star())];
        parts.extend(state.cwd_color_parts());
        parts
    };
    let branch = state.branch[active].clone();
    // While remote, the cwd label already shows `user@host`; don't also show
    // the (stale) local git branch.
    let show_branch = !state.is_remote();
    let connecting = matches!(state.remote_here(), Some(Remote::Connecting(_)));
    // A command running on the tab's remote takes typed lines, as a local
    // one does. Without a prompt hook the remote is a plain terminal, which
    // takes everything.
    let remote_busy = state.live_here().filter(|l| l.busy()).map(|l| {
        l.session
            .command()
            .map_or_else(|| "remote terminal".to_string(), str::to_string)
    });
    // A full-screen program has the keyboard; see `term_out`. Once it's
    // done, the keyboard comes back here.
    let grid = state.grid_here();
    if !grid && grid::has_focus(ui.ctx()) {
        state.ui.focus_input = true;
    }
    let running = state
        .running_here()
        .map(|cmd| cmd.line.clone())
        .or(remote_busy.clone());
    let queued = state.ui.queued_lines[active].len();
    let mut stop = false;
    let mut interrupt = false;
    let mut cancel = false;

    // Wrapped, so a long cwd or running command flows onto extra rows (and
    // the Stop button drops below) instead of running off the right edge.
    ui.horizontal_wrapped(|ui| {
        let mono = TextStyle::Monospace.resolve(ui.style());
        ui.label(path_color::layout_job(&cwd_parts, mono, None, COLOR_PROMPT));

        if let Some(b) = branch {
            if show_branch {
                ui.label(
                    RichText::new(format!("br: {}", shell::truncate_branch(&b, 10)))
                        .color(COLOR_BRANCH)
                        .monospace(),
                );
            }
        }

        if let Some(i) = his_cursor {
            ui.label(
                RichText::new(format!("his {i}"))
                    .color(COLOR_HIS)
                    .monospace(),
            );
        }

        if let Some(i) = cd_cursor {
            ui.label(
                RichText::new(format!("cd {i}"))
                    .color(COLOR_HIS)
                    .monospace(),
            );
        }

        // While a command runs, the input goes to its stdin instead.
        match &running {
            _ if connecting => {
                cancel = ui
                    .button("Cancel")
                    .on_hover_text("Stop connecting")
                    .clicked();
            }
            Some(line) => {
                let label = match queued {
                    0 => format!("running: {line}"),
                    n => format!("running: {line} (+{n} queued)"),
                };
                ui.label(RichText::new(label).color(COLOR_STDERR_OK).monospace());
                let hover = if remote_busy.is_some() {
                    "Interrupt the remote command (Ctrl+C)"
                } else {
                    "End the command and everything it started. Ctrl+C interrupts it instead"
                };
                stop = ui.button("Stop").on_hover_text(hover).clicked();
            }
            None => {
                ui.label(RichText::new("$").color(COLOR_PROMPT).monospace());
            }
        }
    });

    // The keys we repurpose are consumed *before* the edit is drawn, while it
    // has focus, so it never sees them: Enter submits, Tab autocompletes,
    // ↑/↓ walk the global history list, and ←/→ walk recent dirs. A
    // multi-line edit would otherwise use these for newlines, tab-indents and
    // moving between wrapped rows. Left/Right only steal the keystroke when
    // the buffer is empty or a cd recall is already active — otherwise they
    // stay as normal caret movement.
    let input_id = input_id();
    // While the running program reads keys as typed, they're all its (see
    // [program_keys]).
    let keys = state.keys_here();
    let focused = !keys && ui.memory(|m| m.has_focus(input_id));
    let consume =
        |ui: &mut Ui, key| focused && ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));

    let submitted = consume(ui, Key::Enter);
    let tab = consume(ui, Key::Tab);
    // Shell's line-editing keys (see [line_edit]). Ctrl+P / Ctrl+N are Up /
    // Down's, and Ctrl+E and End accept the suggestion as → does.
    let mac = ui.ctx().os() == OperatingSystem::Mac;
    let line_keys = if focused {
        ui.input_mut(|i| line_edit::take_keys(&mut i.events, mac))
    } else {
        Vec::new()
    };
    let history_key = |up| line_keys.contains(&LineKey::History { up });
    let up = !tab && (consume(ui, Key::ArrowUp) || history_key(true));
    let down = !tab && (consume(ui, Key::ArrowDown) || history_key(false));
    let cd_active = cd_cursor.is_some() || state.ui.cli_input[active].is_empty();
    let left = !tab && !up && !down && cd_active && consume(ui, Key::ArrowLeft);
    let right = !tab && !up && !down && !left && cd_active && consume(ui, Key::ArrowRight);

    // → (or End) with the caret at the end accepts the greyed suggestion (a
    // past command, or the rest of a `cd` directory), as in the CLI.
    let caret_at_end = TextEdit::load_state(ui.ctx(), input_id)
        .and_then(|s| s.cursor.char_range())
        .is_none_or(|r| {
            r.is_empty()
                && r.primary.index
                    == egui::text::CharIndex(state.ui.cli_input[active].chars().count())
        });
    let multi_line = state.ui.cli_input[active].contains('\n');
    let hint = if focused && caret_at_end && running.is_none() && !multi_line {
        state.input_hint()
    } else {
        None
    };

    let accept_hint = hint.is_some()
        && !tab
        && !up
        && !down
        && !left
        && !right
        && (consume(ui, Key::ArrowRight) || line_keys.contains(&LineKey::Edit(Edit::End)));

    // Ctrl+C interrupts a running command, as in a terminal, or else cancels
    // the input, unless there's text selected for it to copy (egui sends it
    // as a Copy event, not a key).
    let mut cancel_input = false;
    if focused && ui.input(|i| i.events.iter().any(|e| matches!(e, egui::Event::Copy))) {
        let input_selected = TextEdit::load_state(ui.ctx(), input_id)
            .and_then(|s| s.cursor.char_range())
            .is_some_and(|r| !r.is_empty());
        let label_selected = ui
            .ctx()
            .with_plugin(|s: &mut egui::text_selection::LabelSelectionState| s.has_selection())
            .unwrap_or(false);
        if !input_selected && !label_selected {
            if running.is_some() {
                interrupt = true;
            } else {
                cancel_input = true;
            }
        }
    }
    if cancel {
        state.disconnect_remote();
    }
    if cancel_input {
        state.ui.cli_input[active].clear();
        state.reset_history_nav();
    }
    // Stopping a multi-line input's command stops the rest of it too.
    if cancel_input || stop || interrupt {
        state.ui.queued_lines[active].clear();
    }
    if stop || interrupt {
        if remote_busy.is_some() {
            state.interrupt_remote();
        } else if stop {
            state.stop_running();
        } else {
            state.interrupt_running();
        }
        state.ui.focus_input = true;
    }

    // A full-screen program has the keyboard, and the pane.
    if grid {
        ui.label(
            RichText::new(
                "A full-screen program is running; keys go to it. Click it if they don't.",
            )
            .color(COLOR_STDERR_OK)
            .small(),
        );
        return;
    }
    if keys {
        program_keys(state, ui);
        return;
    }

    // Before the box is drawn, so it shows their result.
    for key in line_keys {
        match key {
            // Handled with Up / Down, and with the suggestion, above.
            LineKey::History { .. } => {}
            LineKey::Edit(Edit::End) if accept_hint => {}
            LineKey::Edit(edit) => edit_input(state, ui.ctx(), edit),
            LineKey::ClearScreen => state.clear_out(),
            LineKey::Eof if !state.ui.cli_input[active].is_empty() => {
                edit_input(state, ui.ctx(), Edit::DeleteChar);
            }
            // On an empty line, Ctrl+D ends a running program's input (`cat`,
            // a REPL), as in a terminal. With nothing running, it's `exit`.
            LineKey::Eof => {
                if remote_busy.is_some() {
                    if let Some(live) = state.live_here() {
                        live.session.send(&[0x04]);
                    }
                } else if running.is_some() {
                    state.end_running_input();
                } else {
                    submit_command(state, "exit");
                }
            }
        }
    }

    // Input box sits on its own row, directly beneath the prompt line above.
    // It's multi-line so a long command wraps onto extra rows (and the panel
    // grows to fit) instead of scrolling off to the right. Enter never
    // inserts a newline (`return_key(None)`), but a paste can: each of its
    // lines is a command of its own, shown on its own row, and Enter runs
    // them in turn, as a terminal does. `lock_focus` stops egui from using
    // Tab for widget-to-widget focus navigation, since we use it for path
    // autocompletion.
    let mut paste_here = focused;
    if let Some(text) = state.ui.clipboard.pending_text.take() {
        ui.ctx().memory_mut(|m| m.request_focus(input_id));
        ui.ctx()
            .input_mut(|i| i.events.push(egui::Event::Paste(text)));
        paste_here = true;
    }
    if paste_here {
        ui.input_mut(|i| {
            for event in &mut i.events {
                if let egui::Event::Paste(text) = event {
                    *text = paste_lines(text);
                }
            }
        });
    }
    let output = TextEdit::multiline(&mut state.ui.cli_input[active])
        .id(input_id)
        .desired_rows(1)
        .desired_width(f32::INFINITY)
        .return_key(None)
        .lock_focus(true)
        .font(egui::TextStyle::Monospace)
        .show(ui);
    let response = output.response;

    // Grey ghost text for the suggestion, painted just after the end of the
    // typed text. Clipped to the whole box: the edit's own text clip rect
    // ends where the typed text does.
    if let Some(hint) = hint.as_ref().filter(|_| !accept_hint) {
        let end = egui::text::CCursor::new(state.ui.cli_input[active].chars().count());
        let pos = output.galley_pos + output.galley.pos_from_cursor(end).min.to_vec2();
        ui.painter().with_clip_rect(response.rect).text(
            pos,
            egui::Align2::LEFT_TOP,
            &hint.display,
            TextStyle::Monospace.resolve(ui.style()),
            ui.visuals().weak_text_color(),
        );
    }

    // A `\r` that got past [paste_lines] ends a line too. Char-for-char, so
    // the edit's caret position stays valid.
    let buf = &mut state.ui.cli_input[active];
    if buf.contains('\r') {
        *buf = buf.replace('\r', "\n");
    }

    if state.ui.focus_input {
        response.request_focus();
        state.ui.focus_input = false;
    }

    if tab || accept_hint {
        let line = &state.ui.cli_input[active];
        let caret = if tab {
            // At the caret, as in the CLI, not the end of the line.
            let chars = TextEdit::load_state(ui.ctx(), response.id)
                .and_then(|s| s.cursor.char_range())
                .map_or(usize::MAX, |r| r.primary.index.0);
            let pos = line
                .char_indices()
                .nth(chars)
                .map_or(line.len(), |(b, _)| b);
            state.autocomplete_input(pos)
        } else if let Some(hint) = hint.as_ref() {
            state.ui.cli_input[active] = hint.line.clone();
            Some(hint.line.len())
        } else {
            None
        };
        // egui's TextEdit keeps its own caret position, which isn't
        // updated when we replace the buffer behind its back. Move the
        // caret to follow the completed text.
        if let Some(caret) = caret
            && let Some(mut edit_state) = TextEdit::load_state(ui.ctx(), response.id)
        {
            let line = &state.ui.cli_input[active];
            let caret = CCursor::new(line[..caret].chars().count());
            edit_state
                .cursor
                .set_char_range(Some(CCursorRange::one(caret)));
            edit_state.store(ui.ctx(), response.id);
        }
    } else if up {
        state.history_nav(true);
    } else if down {
        state.history_nav(false);
    } else if left {
        state.recent_dir_nav(true);
    } else if right {
        state.recent_dir_nav(false);
    }

    if submitted {
        let input = std::mem::take(&mut state.ui.cli_input[active]);
        // A line for a running program goes straight to it; its terminal
        // echoes it when the program wants it echoed (not a password, say),
        // so it isn't echoed here.
        if remote_busy.is_some() {
            for line in input.split('\n') {
                state.send_remote_line(line);
            }
        } else if running.is_some() {
            for line in input.split('\n') {
                state.send_running_line(line);
            }
        } else if input.contains('\n') {
            // Pasted lines run as written, without the `cd` suggestion a
            // typed line takes. The rest wait for each one before to finish.
            let mut lines = input
                .split('\n')
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_string);
            if let Some(first) = lines.next() {
                state.ui.queued_lines[active].extend(lines);
                submit_command(state, &first);
            }
        } else {
            let input = state.line_for_enter(input);
            submit_command(state, &input);
        }
        state.ui.focus_input = true;
    }
}

/// Stands in for the input box while the running program reads keys as
/// they're typed (Claude Code, Python's REPL): with focus, it sends each key
/// straight to the program, which shows what's typed in its own output.
fn program_keys(state: &mut State, ui: &mut Ui) {
    let font = TextStyle::Monospace.resolve(ui.style());
    // As tall as the input box, with its margins.
    let height = ui.text_style_height(&TextStyle::Monospace) + 4.;
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::hover());
    let response = ui.interact(rect, input_id(), Sense::click());
    if response.clicked() || std::mem::take(&mut state.ui.focus_input) {
        response.request_focus();
    }

    let paste = state.ui.clipboard.pending_text.take();
    if let Some(cmd) = state.running_here_mut() {
        let keys = grid::take_keys(cmd.term.screen(), &response, ui, paste);
        cmd.send(&keys);
    }

    let focused = response.has_focus();
    let visuals = ui.visuals();
    let stroke = if focused {
        visuals.selection.stroke
    } else {
        visuals.widgets.inactive.bg_stroke
    };
    ui.painter().rect(
        rect,
        visuals.widgets.inactive.corner_radius,
        visuals.text_edit_bg_color(),
        stroke,
        egui::StrokeKind::Inside,
    );
    let text = if focused {
        "Keys go to the program as you type them."
    } else {
        "Click here to type to the program."
    };
    ui.painter().text(
        rect.left_center() + vec2(4., 0.),
        egui::Align2::LEFT_CENTER,
        text,
        font,
        visuals.weak_text_color(),
    );
}

/// Whether a program in the active tab has the keyboard, so keys are its
/// rather than shortcuts: a full-screen one's screen has focus, or the input
/// box does while one reads keys as typed.
pub fn program_has_keys(state: &State, ctx: &Context) -> bool {
    grid::has_focus(ctx) || (state.keys_here() && ctx.memory(|m| m.has_focus(input_id())))
}

/// Whether the terminal has the keyboard: its input box, or a full-screen
/// program's screen.
pub fn has_focus(ctx: &Context) -> bool {
    grid::has_focus(ctx) || ctx.memory(|m| m.has_focus(input_id()))
}

/// Apply `edit` to the active tab's input, moving the input box's caret to
/// match.
fn edit_input(state: &mut State, ctx: &Context, edit: Edit) {
    let line = &mut state.ui.cli_input[state.ui.active_tab];
    line_edit::apply_in_box(ctx, input_id(), line, edit, &mut state.ui.kill_ring);
}

/// The "terminal" output pane: scrolls, sticks to the bottom so the latest
/// line stays in view, and colors rows by stream kind. While a full-screen
/// program runs in the tab, locally or on its remote, its screen instead.
pub fn term_out(state: &mut State, ui: &mut Ui) {
    set_mono_size(ui, state.font_size);
    state.ui.term_size = grid::size_in_cells(ui);
    let i = state.ui.active_tab;
    if let Some(cmd) = state.running[i].as_mut().filter(|c| c.full_screen()) {
        let paste = state.ui.clipboard.pending_text.take();
        let take_focus = std::mem::take(&mut cmd.term.grid_started);
        let keys = grid::show(cmd.term.screen(), take_focus, ui, paste);
        cmd.send(&keys);
        return;
    }
    if let Some(live) = state.remote[i]
        .as_mut()
        .and_then(Remote::live_mut)
        .filter(|l| l.grid_mode())
    {
        let paste = state.ui.clipboard.pending_text.take();
        let take_focus = std::mem::take(&mut live.grid_started);
        let keys = grid::show(live.screen.screen(), take_focus, ui, paste);
        live.session.send(&keys);
        return;
    }
    show(&mut state.ui.out[i], ui);
}

/// Override the `Monospace` text style's size on `ui` so the terminal panes
/// render at the user-chosen font size. Both panes resolve `Monospace` (the
/// output pane for its layout jobs, the input row for its prompt labels and
/// `TextEdit`), so setting it here is enough to scale all the terminal text.
fn set_mono_size(ui: &mut Ui, size: f32) {
    if let Some(font) = ui
        .style_mut()
        .text_styles
        .get_mut(&egui::TextStyle::Monospace)
    {
        font.size = size;
    }
}

const COLOR_PROMPT: Color32 = Color32::from_rgb(220, 220, 90);
pub const COLOR_STDOUT: Color32 = Color32::from_rgb(210, 210, 210);
const COLOR_STDERR: Color32 = Color32::from_rgb(240, 110, 110);
// Amber: stderr from a command that succeeded (warnings, progress), so red
// is reserved for failures.
pub const COLOR_STDERR_OK: Color32 = Color32::from_rgb(240, 180, 70);
