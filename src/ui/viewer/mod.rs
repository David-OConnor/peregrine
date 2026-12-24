//! The file viewer window on screen: its folder and file tabs, each tab's
//! toolbar and contents, and the Files panel's image preview. The files and
//! their state are `crate::viewer`'s.

use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Instant,
};

use egui::{
    Atom, Button, CentralPanel, Color32, ComboBox, Context, CursorIcon, DragValue, Frame, Id, Key,
    Margin, Modal, Modifiers, Panel, PointerButton, Rect, Response, RichText, ScrollArea, Sense,
    Shape, Stroke, TextEdit, TextStyle, Ui, UiBuilder, Vec2, ViewportBuilder, ViewportCommand,
    ViewportId,
    emath::GuiRounding,
    os::OperatingSystem,
    pos2, scroll_area,
    text::{CCursor, CCursorRange},
    vec2,
};
use egui_commonmark::CommonMarkCache;
use jiff::tz::TimeZone;
use shell::RecentPath;

use crate::{
    files::format_size,
    markdown::{self, Details},
    placement::Placement,
    ui::{
        DEFAULT_FONT_SIZE, MAX_FONT_SIZE, MIN_FONT_SIZE, dirs, line_edit, scale_panel_fonts,
        scratchpad,
        tab_keys::{self, TabAction},
        tabs::{TAB_ACTIVE_FILL, TAB_DROP_MARKER_WIDTH},
        zoom,
    },
    viewer::{
        Action, Content, Doc, FileViewers, ImagePreview, Inner, Kind, MAX_BYTES, Open, Picture,
        RELOAD_POLL, Zoom, lock, lsp::Jump, name, open_link, window_id,
    },
};

pub(crate) mod editor;
pub(crate) mod goto;
mod gutter;
pub(crate) mod lsp;
pub(crate) mod search;
pub(crate) mod selection;

const WINDOW_SIZE: [f32; 2] = [820., 900.];
const MIN_WINDOW_SIZE: [f32; 2] = [300., 200.];
/// The window opens at its last size, but no smaller than this.
const MIN_REMEMBERED_SIZE: Vec2 = vec2(500., 400.);

/// Zoom limits for images, in screen pixels per image pixel.
const MIN_ZOOM: f32 = 0.02;
const MAX_ZOOM: f32 = 32.;

/// The most of the Recent menu shown at once, in points; the rest scrolls.
const RECENT_HEIGHT: f32 = 400.;

impl FileViewers {
    /// Keep the viewer window alive while it has tabs. Call once per pass of
    /// the main window: egui closes any viewport that isn't shown in its
    /// parent's pass.
    pub fn show(&self, ctx: &Context) {
        let (title, opened_at) = {
            let mut inner = self.lock();
            inner.drop_closed();
            for open in std::mem::take(&mut inner.to_open) {
                inner.open_now(ctx, open);
            }
            // The window's closed: its servers aren't needed.
            if inner.docs.is_empty() {
                inner.servers.stop_all();
            }
            if ctx.input(|i| i.viewport().close_requested()) && inner.docs.iter().any(Doc::dirty) {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                inner.quit_pending = true;
            }
            inner.confirm_quit(ctx);
            let Some(doc) = inner.docs.get(inner.active) else {
                return;
            };
            (doc.title(), inner.opened_at)
        };

        // The lock is released first: without native multi-window support
        // egui runs the callback right here, embedded in the main window.
        let mut builder = ViewportBuilder::default()
            .with_title(title)
            .with_inner_size(WINDOW_SIZE)
            .with_min_inner_size(MIN_WINDOW_SIZE)
            .with_icon(crate::app_icon());
        if let Some(p) = opened_at {
            builder = builder
                .with_position(p.pos)
                .with_inner_size(p.size.max(MIN_REMEMBERED_SIZE));
        }
        let inner = Arc::clone(&self.inner);
        ctx.show_viewport_deferred(window_id(), builder, move |ui, _class| {
            lock(&inner).show_window(ui);
        });
    }
}

impl ImagePreview {
    /// Draw the preview in all the space left in `ui`: as big as fits
    /// without changing its shape, across the middle and at the top. A
    /// spinner while it decodes.
    pub fn show(&self, ui: &mut Ui) {
        if self.file.is_none() {
            return;
        }
        let picture = match &self.picture {
            Some(Ok(picture)) => picture,
            Some(Err(e)) => {
                ui.label(RichText::new(e).color(ui.visuals().error_fg_color));
                return;
            }
            None => {
                ui.spinner();
                return;
            }
        };
        let space = ui.available_rect_before_wrap();
        let size = vec2(picture.size[0] as f32, picture.size[1] as f32);
        let scale = (space.width() / size.x).min(space.height() / size.y);
        if !(scale > 0.) {
            return;
        }
        let size = size * scale;
        let min = pos2(space.center().x - size.x / 2., space.top());
        let rect = Rect::from_min_size(min, size).round_to_pixels(ui.ctx().pixels_per_point());
        ui.allocate_rect(space, Sense::hover());
        let uv = Rect::from_min_max(pos2(0., 0.), pos2(1., 1.));
        ui.painter()
            .image(picture.texture.id(), rect, uv, Color32::WHITE);
    }
}

impl Doc {
    /// Ctrl+G's go-to-line box, for text with line numbers: source and plain
    /// text, or anything in edit mode.
    fn go_to_line(&mut self, ctx: &Context) {
        let (text, text_id) = match (&self.editor, &self.content) {
            (Some(editor), _) => (editor.text(), editor::id(self.id)),
            (None, Ok(Content::Text(text))) if self.kind != Kind::Markdown => {
                (text.as_ref(), text_id(self.id))
            }
            _ => return,
        };
        if self.pending.is_none() {
            self.goto.keys(ctx);
        }

        let editing = self.editor.is_some();
        self.goto.show(ctx, self.id, text, text_id, editing);
    }

    /// Put the caret at `jump`, where go to definition went, and scroll
    /// there. In View mode, which draws no caret, select the name there.
    pub(crate) fn reveal(&mut self, ctx: &Context, jump: &Jump) {
        let (text, box_id) = match (&self.editor, &self.content) {
            (Some(editor), _) => (editor.text(), editor::id(self.id)),
            (None, Ok(Content::Text(text))) if self.kind != Kind::Markdown => {
                (text.as_ref(), text_id(self.id))
            }
            _ => return,
        };
        let at = jump.char_index(text);
        let range = if self.editor.is_some() {
            CCursorRange::one(CCursor::new(at))
        } else {
            let name = text
                .chars()
                .skip(at)
                .take_while(|&c| c.is_alphanumeric() || c == '_');
            CCursorRange::two(CCursor::new(at), CCursor::new(at + name.count().max(1)))
        };
        line_edit::set_selection(ctx, box_id, range);
        ctx.memory_mut(|m| m.request_focus(box_id));
        self.goto.reveal(at);
    }

    fn confirm_pending(&mut self, ctx: &Context) {
        let Some(action) = self.pending else {
            return;
        };
        let mut save = false;
        let mut discard = false;
        let mut cancel = false;
        let modal = Modal::new(Id::new(("viewer_unsaved", self.id))).show(ctx, |ui| {
            ui.set_max_width(420.);
            ui.heading("Save changes?");
            ui.label(format!(
                "{} has unsaved edits.",
                self.path.file_name().unwrap_or_default().to_string_lossy()
            ));
            if let Some(error) = &self.notice {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
            ui.horizontal(|ui| {
                save = ui.button(self.save_label()).clicked();
                discard = ui.button("Discard edits").clicked();
                cancel = ui.button("Cancel").clicked();
            });
        });
        if discard || (save && self.save(ctx)) {
            self.perform(ctx, action);
        } else if cancel || modal.should_close() {
            self.pending = None;
            ctx.memory_mut(|m| m.request_focus(editor::id(self.id)));
        }
    }
}

impl Inner {
    fn confirm_quit(&mut self, ctx: &Context) {
        if !self.quit_pending {
            return;
        }
        match confirm_unsaved(
            ctx,
            Id::new("viewer_unsaved_quit"),
            &mut self.docs,
            "Save changes before quitting?",
            "Discard edits and quit",
        ) {
            Some(true) => {
                self.quit_pending = false;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            Some(false) => self.quit_pending = false,
            None => {}
        }
    }

    /// As [Self::confirm_quit], for the viewer window being closed.
    fn confirm_close(&mut self, ctx: &Context) {
        if !self.close_pending {
            return;
        }
        match confirm_unsaved(
            ctx,
            Id::new("viewer_unsaved_close"),
            &mut self.docs,
            "Save changes before closing?",
            "Discard edits and close",
        ) {
            Some(true) => self.close_all(ctx),
            Some(false) => self.close_pending = false,
            None => {}
        }
    }

    /// Act on the tab shortcuts (see [tab_keys]) pressed in the window this
    /// pass, and remove their key events. Next and previous go through
    /// every tab, folder by folder; numbers pick from the file row.
    fn take_tab_keys(&mut self, ctx: &Context) {
        let mac = ctx.os() == OperatingSystem::Mac;
        let n = self.docs.len();
        for action in ctx.input_mut(|i| tab_keys::take_actions(&mut i.events, mac)) {
            let row = file_row(&self.docs, self.active);
            match action {
                TabAction::Close => self.docs[self.active].request(ctx, Action::Close),
                TabAction::Next => self.active = (self.active + 1) % n,
                TabAction::Prev => self.active = (self.active + n - 1) % n,
                // A number past the last tab does nothing, as in a browser.
                TabAction::Select(i) if i < row.len() => self.active = row[i],
                TabAction::Last => self.active = *row.last().unwrap_or(&self.active),
                // Files open from the main window; there's no empty tab.
                TabAction::Select(_) | TabAction::New | TabAction::Reopen => {}
            }
        }
    }

    /// Render the viewer window: its tab strip, and the tab in front. Runs in
    /// the window's own pass.
    fn show_window(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();

        if let Some(now) = Placement::of(&ctx) {
            self.placement = Some(now);
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            if self.docs.iter().any(Doc::dirty) {
                ctx.send_viewport_cmd(ViewportCommand::CancelClose);
                self.close_pending = true;
            } else {
                self.close_all(&ctx);
            }
        }
        self.drop_closed();
        let Some(doc) = self.docs.get(self.active) else {
            return;
        };
        let title = doc.title();

        if !self.close_pending && doc.pending.is_none() && !doc.goto.is_open() {
            self.take_tab_keys(&ctx);
        }
        let clicked = Panel::top(Id::new("viewer_tabs"))
            .resizable(false)
            .show(ui, |ui| tab_bar(ui, &self.docs, self.active))
            .inner;
        match clicked {
            Some(TabClick::Select(i)) => self.active = i,
            Some(TabClick::Close(i)) => {
                let doc = &mut self.docs[i];
                // To its Save / Discard / Cancel, if it has unsaved edits.
                if doc.dirty() {
                    self.active = i;
                }
                doc.request(&ctx, Action::Close);
            }
            Some(TabClick::Move { order, front }) => {
                self.reorder(&order, front);
                // The strip was drawn in the old order.
                ctx.request_repaint();
            }
            None => {}
        }
        self.drop_closed();
        if self.docs.is_empty() {
            return;
        }

        let Self {
            docs,
            active,
            shown,
            to_open,
            cache,
            servers,
            font_size,
            bookmarks,
            recent,
            opened,
            toggled,
            ..
        } = self;
        let font_size = font_size.get_or_insert(DEFAULT_FONT_SIZE);
        // Every tab editing source, so each keeps its problems up to date.
        servers.poll();
        for doc in docs.iter_mut() {
            if let Some(editor) = &mut doc.editor {
                editor.link_lsp(&ctx, servers, &doc.path, doc.kind);
            }
        }
        let doc = &mut docs[*active];
        let id = doc.id;
        if shown.replace(id) != Some(id) {
            doc.fronted = Instant::now();
            // Brought to the front: straight back to typing, if editing. The
            // tab strip was drawn before the change, so draw it again.
            if doc.editor.is_some() {
                ctx.memory_mut(|m| m.request_focus(editor::id(id)));
            }
            ctx.request_repaint();
        }

        if doc.pending.is_none() && ctx.input_mut(|i| i.consume_key(Modifiers::NONE, Key::F5)) {
            doc.request(&ctx, Action::Reload);
        } else {
            doc.reload_if_changed(&ctx);
        }
        let save_key = doc.editor.is_some()
            && doc.pending.is_none()
            && ctx.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::S));
        if doc.kind == Kind::Image {
            let step = ctx.input_mut(|i| {
                isize::from(i.consume_key(Modifiers::NONE, Key::ArrowRight))
                    - isize::from(i.consume_key(Modifiers::NONE, Key::ArrowLeft))
            });
            if step != 0 {
                doc.navigate(&ctx, step);
            }
        } else {
            // An image's Ctrl+scroll zooms it instead.
            step_font_size(font_size, zoom::take(&ctx));
        }
        // Before find's keys: it would take the box's Escape.
        doc.go_to_line(&ctx);
        if doc.pending.is_none()
            && !doc.goto.is_open()
            && let Some(editor) = &mut doc.editor
            && editor.take_lsp_escape(ui)
        {
            ctx.memory_mut(|m| m.request_focus(editor::id(id)));
        }
        if doc.kind != Kind::Image && doc.pending.is_none() && !doc.goto.is_open() {
            doc.search.keys(&ctx, doc.id, doc.editor.is_some());
        }
        doc.receive_image(&ctx);
        // Keep polling for edits while the window is idle.
        ctx.request_repaint_after(RELOAD_POLL);

        // Panel and scroll state live in context-wide memory, so salt their
        // ids with the tab's: each tab keeps its own scroll position.
        let clicked = Panel::top(Id::new(("viewer_toolbar", id)))
            .resizable(false)
            .show(ui, |ui| toolbar(doc, bookmarks, recent, font_size, ui))
            .inner;
        match clicked {
            Some(ToolbarClick::Bookmark) => {
                toggled.push(doc.listed.clone());
                // The main window's pass is what toggles it.
                ctx.request_repaint_of(ViewportId::ROOT);
            }
            Some(ToolbarClick::Recent(path)) => {
                if open_link(doc, path.clone(), to_open, &ctx) {
                    // No tab opens to record it.
                    opened.push(path);
                    ctx.request_repaint_of(ViewportId::ROOT);
                }
            }
            None => {}
        }

        let mut margin = Margin::symmetric(16, 8);
        if matches!(doc.kind, Kind::Code(_) | Kind::Text) || doc.editor.is_some() {
            // The line numbers' gutter starts at the window's edge.
            margin.left = 0;
        }
        CentralPanel::default()
            .frame(Frame::central_panel(ui.style()).inner_margin(margin))
            .show(ui, |ui| {
                scale_panel_fonts(ui, *font_size);

                if let Some(editor) = &mut doc.editor {
                    let (search, goto) = (&mut doc.search, &mut doc.goto);
                    editor.show(ui, doc.kind, doc.tab, search, goto, id, cache);
                    return;
                }
                match &doc.content {
                    Ok(Content::Text(text)) if doc.kind == Kind::Markdown => {
                        ScrollArea::vertical()
                            .id_salt(("viewer_scroll", id))
                            .animated(false)
                            .auto_shrink([false, false])
                            .show(ui, |ui| {
                                let cache = cache.get_or_insert_with(CommonMarkCache::default);
                                let top_left = ui.max_rect().min;
                                let width = ui.available_width();
                                let mut details = Details::Shown(&mut doc.details_open);
                                // Selection must survive labels scrolling off
                                // screen; the viewer keeps its own endpoints.
                                ui.style_mut().interaction.selectable_labels = false;
                                markdown::show(
                                    ui,
                                    text,
                                    &doc.blocks,
                                    &doc.path,
                                    cache,
                                    id,
                                    &mut details,
                                );
                                let layout = search::Layout::markdown(
                                    text,
                                    width,
                                    ui.min_rect().height(),
                                    &doc.details_open,
                                );
                                doc.selection.show(ui, top_left, layout, id, |ui| {
                                    let mut details = Details::Measured(&doc.details_open);
                                    markdown::show(
                                        ui,
                                        text,
                                        &doc.blocks,
                                        &doc.path,
                                        cache,
                                        id,
                                        &mut details,
                                    );
                                });
                                let layout = search::Layout::markdown(
                                    text,
                                    width,
                                    ui.min_rect().height(),
                                    &doc.details_open,
                                );
                                doc.search.markdown(ui, top_left, layout, id, |ui| {
                                    let mut details = Details::Measured(&doc.details_open);
                                    markdown::show(
                                        ui,
                                        text,
                                        &doc.blocks,
                                        &doc.path,
                                        cache,
                                        id,
                                        &mut details,
                                    );
                                });
                            });
                    }
                    Ok(Content::Text(text)) => {
                        let text = Arc::clone(text);
                        show_text(ui, &text, doc);
                    }
                    Ok(Content::Image(picture)) => show_image(ui, picture, &mut doc.zoom, id),
                    Ok(Content::Loading) => {
                        ui.spinner();
                    }
                    Err(e) => {
                        ui.label(RichText::new(e).color(ui.visuals().error_fg_color));
                    }
                }
            });

        if save_key && doc.editor.is_some() && doc.pending.is_none() {
            doc.save(&ctx);
        }
        // Go to definition, in another file: a tab of its own.
        if let Some(jump) = doc.editor.as_mut().and_then(|e| e.take_jump()) {
            to_open.push(Open {
                path: jump.path.clone(),
                edit: jump.edit,
                jump: Some(jump),
            });
            ctx.request_repaint_of(ViewportId::ROOT);
        }
        if doc.kind == Kind::Markdown && doc.editor.is_none() {
            let base_dir = doc.path.parent().unwrap_or(Path::new(""));
            for path in markdown::take_local_links(&ctx, base_dir) {
                open_link(doc, path, to_open, &ctx);
            }
        }
        doc.confirm_pending(&ctx);
        let new_title = doc.title();
        if new_title != title {
            ctx.send_viewport_cmd(ViewportCommand::Title(new_title));
        }
        self.confirm_close(&ctx);
    }
}

/// Ask about every doc in `docs` with unsaved edits, in a modal headed
/// `heading`: Save all, discard (labelled `discard`), or Cancel. `Some(true)`
/// once they're saved or their edits are dropped, `Some(false)` if
/// cancelled, `None` while it waits, or if a save failed (the error shows
/// under its file).
fn confirm_unsaved(
    ctx: &Context,
    id: Id,
    docs: &mut [Doc],
    heading: &str,
    discard: &str,
) -> Option<bool> {
    let mut save = false;
    let mut discarded = false;
    let mut cancel = false;
    let modal = Modal::new(id).show(ctx, |ui| {
        ui.set_max_width(480.);
        ui.heading(heading);
        for doc in docs.iter().filter(|d| d.dirty()) {
            ui.label(doc.path.display().to_string());
            if let Some(error) = &doc.notice {
                ui.colored_label(ui.visuals().error_fg_color, error);
            }
        }
        ui.horizontal(|ui| {
            save = ui.button("Save all").clicked();
            discarded = ui.button(discard).clicked();
            cancel = ui.button("Cancel").clicked();
        });
    });
    if save {
        let mut saved = true;
        for doc in docs.iter_mut().filter(|d| d.dirty()) {
            saved &= doc.save(ctx);
        }
        if !saved {
            return None;
        }
    }
    if save || discarded {
        for doc in docs {
            doc.editor = None;
        }
        Some(true)
    } else if cancel || modal.should_close() {
        Some(false)
    } else {
        None
    }
}

/// What was clicked, or dragged, in the tab strip.
enum TabClick {
    Select(usize),
    Close(usize),
    /// A tab was dropped: the new order of `docs`, by index, and the one to
    /// bring to the front.
    Move {
        order: Vec<usize>,
        front: usize,
    },
}

/// Each folder with files open, and the indices into `docs` of its files.
fn folders(docs: &[Doc]) -> Vec<(&Path, Vec<usize>)> {
    let mut folders: Vec<(&Path, Vec<usize>)> = Vec::new();
    for (i, doc) in docs.iter().enumerate() {
        match folders.iter_mut().find(|(dir, _)| *dir == doc.folder()) {
            Some((_, files)) => files.push(i),
            None => folders.push((doc.folder(), vec![i])),
        }
    }

    folders
}

/// Whether the tabs are grouped by folder: once a folder has more than one
/// file open.
fn grouped(folders: &[(&Path, Vec<usize>)]) -> bool {
    folders.iter().any(|(_, files)| files.len() > 1)
}

/// The indices into `docs` of the file row's tabs: `docs[active]`'s folder's
/// files when grouped, otherwise all.
fn file_row(docs: &[Doc], active: usize) -> Vec<usize> {
    let folders = folders(docs);
    if !grouped(&folders) {
        return (0..docs.len()).collect();
    }

    let front = docs.get(active).map(Doc::folder);

    folders
        .into_iter()
        .find(|(dir, _)| Some(*dir) == front)
        .map_or_else(Vec::new, |(_, files)| files)
}

/// The tab strip across the top of the window, `docs[active]` in front.
/// Once a folder has more than one file open, a row of folder tabs goes
/// above the files', which then has only the front folder's.
fn tab_bar(ui: &mut Ui, docs: &[Doc], active: usize) -> Option<TabClick> {
    let folders = folders(docs);
    let mut clicked = None;
    if grouped(&folders) {
        ui.horizontal_wrapped(|ui| {
            clicked = folder_tabs(ui, docs, &folders, active);
        });
    }
    let row = file_row(docs, active);

    ui.horizontal_wrapped(|ui| file_tabs(ui, docs, &row, active).or(clicked))
        .inner
}

/// A tab per folder, labelled with its name (see [short_names]), plus ` *`
/// while any of its files has unsaved edits, and showing its path on hover.
/// Clicking one brings forward its file that was in front last; dragging
/// one moves it, with its files.
fn folder_tabs(
    ui: &mut Ui,
    docs: &[Doc],
    folders: &[(&Path, Vec<usize>)],
    active: usize,
) -> Option<TabClick> {
    let last_front = |files: &[usize]| files.iter().copied().max_by_key(|&i| docs[i].fronted);

    let mut clicked = None;
    let mut tabs = Vec::with_capacity(folders.len());
    let dirs: Vec<&Path> = folders.iter().map(|(dir, _)| *dir).collect();
    for ((dir, files), name) in folders.iter().zip(short_names(&dirs)) {
        let changed = if files.iter().any(|&i| docs[i].dirty()) {
            " *"
        } else {
            ""
        };
        let tab = Button::selectable(files.contains(&active), format!("📁 {name}{changed}"))
            .sense(Sense::click_and_drag());
        let tab = ui.add(tab).on_hover_text(dir.display().to_string());
        if tab.clicked() {
            clicked = last_front(files).map(TabClick::Select);
        }
        tabs.push(tab);
    }

    if let Some((from, to)) = drag_tabs(ui, &tabs)
        && let Some(front) = last_front(&folders[from].1)
    {
        let mut moved: Vec<&Vec<usize>> = folders.iter().map(|(_, files)| files).collect();
        let files = moved.remove(from);
        moved.insert(to, files);

        let order = moved.into_iter().flatten().copied().collect();
        clicked = Some(TabClick::Move { order, front });
    }

    clicked
}

/// The tabs of `row`, indices into `docs`. Each is labelled with its file's
/// name (see [short_names]), plus ` *` while it has unsaved edits, and shows
/// the file's path on hover. Clicking a tab brings it to the front; dragging
/// it moves it along the row; its `x`, or middle-clicking it, closes it.
fn file_tabs(ui: &mut Ui, docs: &[Doc], row: &[usize], active: usize) -> Option<TabClick> {
    let mut clicked = None;
    let mut tabs = Vec::with_capacity(row.len());
    let close_size = Vec2::splat(ui.text_style_height(&TextStyle::Button));
    let close_hover = format!(
        "Close tab ({} or middle click)",
        ui.ctx().format_shortcut(&tab_keys::CLOSE_TAB)
    );
    let paths: Vec<&Path> = row.iter().map(|&i| docs[i].path.as_path()).collect();

    for (&i, name) in row.iter().zip(short_names(&paths)) {
        let doc = &docs[i];
        let label = if doc.dirty() { name + " *" } else { name };
        // Room for the `x`, which goes over the tab: its click wins.
        let close_id = Id::new(("viewer_tab_close", doc.id));
        let tab = Button::selectable(i == active, (label, Atom::custom(close_id, close_size)))
            .sense(Sense::click_and_drag())
            .atom_ui(ui);
        let close = tab.rect(close_id);
        let tab = tab.response.on_hover_text(doc.path.display().to_string());
        if tab.clicked() {
            clicked = Some(TabClick::Select(i));
        }
        if tab.middle_clicked() {
            clicked = Some(TabClick::Close(i));
        }
        if let Some(rect) = close
            && ui
                .place(rect, Button::new("x").small().frame_when_inactive(false))
                .on_hover_text(&close_hover)
                .clicked()
        {
            clicked = Some(TabClick::Close(i));
        }
        tabs.push(tab);
    }

    if let Some((from, to)) = drag_tabs(ui, &tabs) {
        let mut moved = row.to_vec();
        let front = moved.remove(from);
        moved.insert(to, front);

        // The row's tabs trade places among themselves; other folders' stay put.
        let mut order: Vec<usize> = (0..docs.len()).collect();
        for (&at, i) in row.iter().zip(moved) {
            order[at] = i;
        }
        clicked = Some(TabClick::Move { order, front });
    }

    clicked
}

/// Dragging along `tabs`, a row that may wrap: marks where the dragged one
/// would land. Once it's dropped, returns its index, and its new one.
fn drag_tabs(ui: &Ui, tabs: &[Response]) -> Option<(usize, usize)> {
    let from = tabs.iter().position(|t| {
        t.dragged_by(PointerButton::Primary) || t.drag_stopped_by(PointerButton::Primary)
    })?;
    let pos = tabs[from].interact_pointer_pos()?;

    // The line of tabs the pointer is nearest, and the gap in it: `slot` is
    // how many tabs go before.
    let distance = |t: &Response| (t.rect.center().y - pos.y).abs();
    let line = tabs
        .iter()
        .min_by(|a, b| distance(a).total_cmp(&distance(b)))?
        .rect;
    let on_line = |t: &Response| t.rect.y_range().contains(line.center().y);
    let slot = tabs
        .iter()
        .filter(|t| t.rect.bottom() < line.center().y || (on_line(t) && t.rect.center().x < pos.x))
        .count();

    if tabs[from].drag_stopped() {
        // Taking the tab out first shifts the later slots left.
        let to = if slot > from { slot - 1 } else { slot };
        return Some((from, to));
    }

    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
    // Mark where the tab would land, unless that's where it is.
    if slot != from && slot != from + 1 {
        let half_gap = ui.spacing().item_spacing.x / 2.;
        let x = match tabs.get(slot).filter(|t| on_line(t)) {
            Some(next) => next.rect.left() - half_gap,
            None => tabs[slot - 1].rect.right() + half_gap,
        };
        let stroke = Stroke::new(TAB_DROP_MARKER_WIDTH, TAB_ACTIVE_FILL);
        ui.painter().vline(x, line.y_range(), stroke);
    }

    None
}

/// Each tab's label: the last part of its path, after its parent's where
/// another of `paths` ends the same, e.g. `viewer/mod.rs` and `ui/mod.rs`.
fn short_names(paths: &[&Path]) -> Vec<String> {
    let names: Vec<String> = paths.iter().map(|p| name(p)).collect();

    paths
        .iter()
        .zip(&names)
        .map(|(path, name)| {
            let shared = names.iter().filter(|n| *n == name).count() > 1;
            match path.parent().and_then(Path::file_name) {
                Some(dir) if shared => format!("{}/{name}", dir.to_string_lossy()),
                _ => name.clone(),
            }
        })
        .collect()
}

/// The read-only text box of source or plain text in the viewer tab `doc`.
fn text_id(doc: Id) -> Id {
    Id::new(("viewer_text", doc))
}

/// Show `text`, `doc`'s source or plain text, its lines numbered down its
/// left like an editor's, with find's matches highlighted. Source scrolls
/// sideways; plain text wraps to the window instead.
fn show_text(ui: &mut Ui, text: &Arc<str>, doc: &mut Doc) {
    let Doc {
        id,
        kind,
        lines,
        layout,
        search,
        goto,
        ..
    } = doc;
    search.find_in_text(ui.ctx(), text);
    let language = match *kind {
        Kind::Code(language) => Some(language),
        _ => None,
    };
    let scroll = match language {
        Some(_) => ScrollArea::both(),
        None => ScrollArea::vertical(),
    };
    let space = ui.available_rect_before_wrap();
    let (gutter, body) = space.split_left_right_at_x(space.left() + gutter::width(ui, *lines));
    let output = ui
        .scope_builder(UiBuilder::new().max_rect(body), |ui| {
            scroll
                .id_salt(("viewer_scroll", *id))
                .animated(false)
                .auto_shrink([false, false])
                .show(ui, |ui| {
                    let wrap_width = match language {
                        Some(_) => f32::INFINITY,
                        None => ui.available_width(),
                    };
                    // Highlights go under the text, so they're drawn first.
                    let behind = ui.painter().add(Shape::Noop);
                    let mut buffer = text.as_ref();
                    let mut layouter = |ui: &Ui, _: &dyn egui::TextBuffer, _| {
                        layout.galley(ui, text, language, wrap_width)
                    };

                    // TextEdit handles copy before updating a drag selection.
                    let box_id = text_id(*id);
                    let copy = ui.memory(|m| m.has_focus(box_id)) && selection::take_copy(ui);

                    // An immutable TextBuffer keeps the current view read-only
                    // while retaining a selection outside the visible rows.
                    let output = TextEdit::multiline(&mut buffer)
                        .id(box_id)
                        .font(TextStyle::Monospace)
                        .cursor_at_end(false)
                        .desired_width(f32::INFINITY)
                        .min_size(ui.available_size())
                        .margin(0)
                        .frame(Frame::NONE)
                        .layouter(&mut layouter)
                        .show(ui);
                    selection::text(ui, &output.response, language.is_some());

                    if copy
                        && let Some(range) = output.state.cursor.char_range()
                        && !range.is_empty()
                    {
                        ui.ctx().copy_text(range.slice_str(text).to_owned());
                    }

                    let (galley, pos) = (output.galley, output.galley_pos);
                    search.paint_text(ui, &galley, pos, behind);
                    goto.scroll(ui, &galley, pos);
                    (galley, pos)
                })
        })
        .inner;
    let (galley, pos) = output.inner;
    // Level with the text, not the sideways scroll bar under it.
    let gutter = Rect::from_x_y_ranges(gutter.x_range(), output.inner_rect.y_range());
    gutter::paint(ui, gutter, &galley, pos, |_| None);
}

/// What was clicked in the toolbar that [toolbar] doesn't handle itself.
enum ToolbarClick {
    Bookmark,
    /// A file picked from the Recent menu.
    Recent(PathBuf),
}

/// Path, notices, the Recent menu, and the bookmark / Reload / Open externally
/// buttons, plus previous / next and zoom controls for an image, or
/// `font_size`'s controls and the find bar under them for text.
fn toolbar(
    doc: &mut Doc,
    bookmarks: &[PathBuf],
    recent: &[RecentPath],
    font_size: &mut f32,
    ui: &mut Ui,
) -> Option<ToolbarClick> {
    let mut clicked = None;

    ui.horizontal_wrapped(|ui| {
        clicked = recent_menu(ui, &doc.listed, bookmarks, recent).map(ToolbarClick::Recent);
        ui.separator();

        if doc.kind != Kind::Image {
            let editing = doc.editor.is_some();
            if ui
                .add_enabled(editing, Button::selectable(!editing, "View"))
                .clicked()
            {
                doc.request(ui.ctx(), Action::View);
            }
            if ui
                .add_enabled(
                    !editing && doc.can_edit(),
                    Button::selectable(editing, "Edit"),
                )
                .on_hover_text("Edit the complete text file; files open in read-only View mode")
                .clicked()
            {
                doc.start_editing(ui.ctx());
            }
            if editing {
                if ui
                    .add_enabled(doc.dirty(), Button::new(doc.save_label()))
                    .on_hover_text("Save changes (Ctrl+S; Cmd+S on Mac)")
                    .clicked()
                {
                    doc.save(ui.ctx());
                }
                let (label, hover) = if doc.dirty() {
                    ("Discard edits", "Discard the draft and return to View mode")
                } else {
                    ("View only mode", "Return to View mode")
                };
                if ui.button(label).on_hover_text(hover).clicked() {
                    doc.perform(ui.ctx(), Action::View);
                }
                if doc.dirty() {
                    ui.colored_label(ui.visuals().warn_fg_color, "Unsaved edits");
                }
                ui.separator();
                // Tab and 4 spaces, not Focus term: the CLI input is in the
                // main window.
                let modes = &scratchpad::TAB_MODES[..2];
                if let Some(tab) = scratchpad::tab_mode_control(ui, doc.tab, modes) {
                    doc.tab = tab;
                    // Back to the text, from the button.
                    ui.ctx().memory_mut(|m| m.request_focus(editor::id(doc.id)));
                }
                if let Some(lsp) = doc.editor.as_mut().and_then(|e| e.lsp_mut()) {
                    ui.separator();
                    lsp.toolbar(ui);
                }
            }
            ui.separator();
        }
        if doc.kind == Kind::Image {
            if ui
                .button("⬅")
                .on_hover_text("Previous image in this folder (Left arrow)")
                .clicked()
            {
                doc.navigate(ui.ctx(), -1);
            }
            if ui
                .button("➡")
                .on_hover_text("Next image in this folder (Right arrow)")
                .clicked()
            {
                doc.navigate(ui.ctx(), 1);
            }
            ui.separator();
        }
        if ui
            .button("⟳ Reload")
            .on_hover_text("Re-read the file (F5)")
            .clicked()
        {
            doc.request(ui.ctx(), Action::Reload);
        }
        if ui
            .button("Open with OS default")
            .on_hover_text("Open with the default program for this file type")
            .clicked()
        {
            doc.request(ui.ctx(), Action::OpenExternal);
        }
        match &doc.content {
            Ok(Content::Image(picture)) => zoom_controls(ui, picture, &mut doc.zoom),
            _ if doc.kind != Kind::Image => font_controls(ui, font_size),
            _ => {}
        }
        let bookmarked = bookmarks.contains(&doc.listed);
        if dirs::bookmark_star(ui, "file", bookmarked, false, false).clicked() {
            clicked = Some(ToolbarClick::Bookmark);
        }
        ui.label(RichText::new(doc.path.display().to_string()).weak());
    });
    if doc.kind != Kind::Image {
        doc.search.bar(ui, doc.id, doc.editor.is_some());
    }
    if let Some(size) = doc.truncated {
        let msg = format!(
            "Showing the first {} MB of {}. Open externally to see it all.",
            MAX_BYTES >> 20,
            format_size(size)
        );
        ui.label(RichText::new(msg).color(ui.visuals().warn_fg_color));
    }
    if let Ok(Content::Image(picture)) = &doc.content {
        let [w, h] = picture.texture.size();
        if [w as u32, h as u32] != picture.size {
            let msg = format!(
                "Showing at {w} × {h}, the largest image the graphics card takes. \
                 Open with the default application to see it all."
            );
            ui.label(RichText::new(msg).color(ui.visuals().warn_fg_color));
        }
    }
    if let Some(notice) = &doc.notice {
        ui.label(RichText::new(notice).color(ui.visuals().error_fg_color));
    }

    clicked
}

/// A drop-down of the `recent` files other than `current`, newest first, each
/// with when it was last opened. Bookmarked ones are green. Returns the one
/// picked.
fn recent_menu(
    ui: &mut Ui,
    current: &Path,
    bookmarks: &[PathBuf],
    recent: &[RecentPath],
) -> Option<PathBuf> {
    let mut picked = None;

    let menu = ComboBox::from_id_salt("viewer_recent")
        .selected_text("Recent")
        .height(RECENT_HEIGHT)
        .show_ui(ui, |ui| {
            let files: Vec<_> = recent.iter().rev().filter(|r| r.path != current).collect();
            if files.is_empty() {
                ui.weak("No other recent files");
                return;
            }

            let dark = ui.visuals().dark_mode;
            let paths: Vec<&Path> = files.iter().map(|r| r.path.as_path()).collect();
            for (file, name) in files.iter().zip(short_names(&paths)) {
                let bookmarked = bookmarks.contains(&file.path);
                let mut name = RichText::new(name);
                if bookmarked && !dark {
                    name = name.color(dirs::BOOKMARKED_TEXT);
                }

                let opened = file.dt.to_zoned_datetime(TimeZone::system());
                let opened = opened.strftime("%Y-%m-%d %H:%M");
                let mut button = Button::selectable(false, name).shortcut_text(opened.to_string());
                if bookmarked {
                    button = button
                        .fill(dirs::bookmarked_fill(dark))
                        .frame_when_inactive(true);
                }

                let row = ui
                    .add(button)
                    .on_hover_text(file.path.display().to_string());
                if row.clicked() {
                    picked = Some(file.path.clone());
                }
            }
        });
    menu.response.on_hover_text("Reopen a recent file");

    picked
}

/// − / + buttons for the text's font size, and the size between them, which
/// can also be dragged or typed.
fn font_controls(ui: &mut Ui, size: &mut f32) {
    ui.separator();
    if ui
        .button("−")
        .on_hover_text("Smaller text. Also Ctrl+scroll, or Ctrl+minus")
        .clicked()
    {
        step_font_size(size, -1);
    }

    let mut val = size.round() as i32;
    let response = ui
        .add(
            DragValue::new(&mut val)
                .range(MIN_FONT_SIZE..=MAX_FONT_SIZE)
                .speed(0.25)
                .suffix(" pt")
                .update_while_editing(false),
        )
        .on_hover_text("Font size. Drag, or click to type");
    if response.changed() {
        *size = val as f32;
    }

    if ui
        .button("+")
        .on_hover_text("Larger text. Also Ctrl+scroll, or Ctrl+plus")
        .clicked()
    {
        step_font_size(size, 1);
    }
    ui.separator();
}

/// Step `size` by `n` points, within the app's font size limits.
fn step_font_size(size: &mut f32, n: i32) {
    *size = (*size + n as f32).clamp(MIN_FONT_SIZE, MAX_FONT_SIZE);
}

/// Fit / 100% toggles, and the image's size and zoom.
fn zoom_controls(ui: &mut Ui, picture: &Picture, zoom: &mut Zoom) {
    ui.separator();
    if ui
        .selectable_label(zoom.set.is_none(), "Fit")
        .on_hover_text("Shrink to fit the window. Ctrl+scroll to zoom, drag to pan")
        .clicked()
    {
        zoom.set = None;
    }
    if ui
        .selectable_label(zoom.set == Some(1.), "100%")
        .on_hover_text("Actual size: one image pixel per screen pixel")
        .clicked()
    {
        zoom.set = Some(1.);
    }
    let [w, h] = picture.size;
    ui.label(format!("{w} × {h} at {:.0}%", zoom.shown * 100.));
    ui.separator();
}

/// Draw `picture` centred in the viewer tab with id `doc`, at `zoom`. Ctrl+scroll
/// (or pinch) zooms about the pointer; scrolling or dragging pans.
fn show_image(ui: &mut Ui, picture: &Picture, zoom: &mut Zoom, doc: Id) {
    let ppp = ui.ctx().pixels_per_point();
    // Its size in points at 100%: one image pixel per screen pixel.
    let actual = vec2(picture.size[0] as f32, picture.size[1] as f32) / ppp;
    let viewport = ui.available_rect_before_wrap();
    let fit = (viewport.width() / actual.x)
        .min(viewport.height() / actual.y)
        .min(1.);
    let mut scale = zoom.set.unwrap_or(fit);

    let scroll_salt = ("viewer_scroll", doc);
    let mut scroll = ScrollArea::both()
        .id_salt(scroll_salt)
        .auto_shrink([false, false]);
    let factor = ui.input(|i| i.zoom_delta());

    let pointer = ui
        .ctx()
        .pointer_hover_pos()
        .filter(|p| viewport.contains(*p));

    if let Some(pointer) = pointer
        && factor != 1.
    {
        let new_scale = (scale * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        // Scroll so the image point under the pointer stays there.
        let offset = scroll_area::State::load(ui.ctx(), ui.make_persistent_id(scroll_salt))
            .map_or(Vec2::ZERO, |s| s.offset);

        let at = pointer - viewport.min;
        let point = (offset + at - padding(actual * scale, viewport.size())) / scale;
        let offset = point * new_scale + padding(actual * new_scale, viewport.size()) - at;

        scroll = scroll.scroll_offset(offset.max(Vec2::ZERO));
        scale = new_scale;
        zoom.set = Some(new_scale);
    }

    if zoom.shown != scale {
        zoom.shown = scale;
        // For the toolbar, already drawn this pass.
        ui.ctx().request_repaint();
    }

    let size = actual * scale;
    // Fitted, the image is never bigger than the viewport, so float error
    // mustn't add scroll bars.
    let content = match zoom.set {
        Some(_) => size.max(viewport.size()),
        None => viewport.size(),
    };

    scroll.show(ui, |ui| {
        let (rect, _) = ui.allocate_exact_size(content, Sense::hover());
        let image_rect = Rect::from_center_size(rect.center(), size).round_to_pixels(ppp);
        let uv = Rect::from_min_max(pos2(0., 0.), pos2(1., 1.));
        ui.painter()
            .image(picture.texture.id(), image_rect, uv, Color32::WHITE);
    });
}

/// The margin around an image of `size` centred in a viewport of
/// `viewport`: none along an axis where it overflows.
fn padding(size: Vec2, viewport: Vec2) -> Vec2 {
    ((viewport - size) / 2.).max(Vec2::ZERO)
}
