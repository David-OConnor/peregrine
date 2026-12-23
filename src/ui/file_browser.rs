use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

use eframe::epaint::text::cursor::CCursor;
use egui::{
    Align, Area, Atom, AtomExt, Button, Color32, DragAndDrop, Event, FontId, Frame, Id, Key,
    KeyboardShortcut, Layout, Modal, Modifiers, Panel, PointerButton, Popup, PopupKind, Pos2, Rect,
    Response, RichText, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, TextFormat, TextStyle, Ui,
    Vec2,
    text::{CCursorRange, LayoutJob, TextWrapping},
};
use shell::BrowserFile;

use crate::{
    OutType,
    clipboard::{self, OnConflict},
    drag_out,
    files::{self, FileSort, FilesView, SortKey},
    path_color, render_with_tilde,
    state::{Bookmarks, DirType, FileCreate, FileRename, State},
    ui,
    ui::{
        ListAction,
        dirs::{BOOKMARKED_TEXT, bookmarked_fill},
        file_icons, file_tree,
        global_search::Listed,
        path_bar, search, terminal,
    },
    viewer,
    wsl::{self, Here},
};

/// New folder, while the listing has the keyboard. Cmd+Option+N on Mac.
/// (Ctrl+Shift+N, Explorer's, focuses Deep search instead: see
/// [search::FOCUS_DEEP_SEARCH].)
const NEW_FOLDER: KeyboardShortcut =
    KeyboardShortcut::new(Modifiers::COMMAND.plus(Modifiers::ALT), Key::N);

/// Rename the one selected row in place, as its menu's Rename does.
const RENAME: KeyboardShortcut = KeyboardShortcut::new(Modifiers::NONE, Key::F6);

/// Primary component for the file browser pane.
pub(super) fn draw(state: &mut State, ui: &mut Ui) {
    // Measured before anything is laid out, so the details pane's share is
    // of the whole panel rather than of what's left under the header.
    let split = &mut state.ui.files_details_split;
    let divider = ui::Divider::begin(ui, "files_details_divider", split);
    // The whole pane, for the mouse Back/Forward buttons below.
    let pane_rect = ui.max_rect();

    // A click in this pane gives it typing, Enter, the arrow keys and
    // Ctrl+A / C / X / V; a click anywhere else takes them away.
    let modal_open = state.ui.delete_pending.is_some()
        || state.ui.paste_conflict.is_some()
        || ui.memory(|m| m.top_modal_layer().is_some());
    if !modal_open && ui.input(|i| i.pointer.any_pressed()) {
        state.ui.files_active = ui.rect_contains_pointer(pane_rect);
    }

    // Consume Enter before drawing the widgets, so the quick filter keeps
    // focus and a selected row's button doesn't take it as a click. Other
    // text boxes (including Deep search and rename) keep their Enter.
    let search_id = ui.make_persistent_id(egui::IdSalt::new("files_search"));

    let focused = ui.memory(|m| m.focused());
    let search_has_keys = !modal_open && state.ui.rename.is_none() && focused == Some(search_id);
    // Not while a path's typed in the path bar either: egui has already
    // taken the keyboard from its box for an Escape, which is the box's to
    // close it.
    let list_has_keys = !modal_open
        && state.ui.rename.is_none()
        && state.ui.path_edit.is_none()
        && state.ui.files_active
        && !ui.ctx().text_edit_focused();

    // Typing with the Files pane active starts its quick name filter. Give
    // the Search box focus before any pane widgets see the key, so it receives
    // the first text event too. The box then filters and selects the first
    // hit exactly as if it had been clicked. Leave shortcuts and other
    // editors (including a new file's name) alone.
    let type_to_search = list_has_keys
        && state.ui.create.is_none()
        && !state.ui.focus_input
        && !ui::terminal::program_has_keys(state, ui.ctx())
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.input(|i| {
            !i.pointer.any_pressed()
                && !i.modifiers.command
                && !i.modifiers.ctrl
                && !i.modifiers.alt
                && i.events.iter().any(|event| {
                    matches!(event, Event::Text(text) if text.chars().any(|c| !c.is_control()))
                })
        });
    if type_to_search {
        ui.memory_mut(|m| m.request_focus(search_id));
    }

    let open_selected = (search_has_keys || list_has_keys)
        && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Enter));

    // Likewise the arrow keys, which move the selection, or with Shift,
    // extend it: Up / Down from the quick filter too, but Left / Right only
    // from the listing, so they still move the filter's caret. Not while
    // Deep search results stand in for the listing.
    let mut arrows = Vec::new();
    if state.deep_search.is_none() {
        use Key::{ArrowDown, ArrowLeft, ArrowRight, ArrowUp};
        ui.input_mut(|i| {
            i.events.retain(|e| {
                let Event::Key {
                    key: key @ (ArrowUp | ArrowDown | ArrowLeft | ArrowRight),
                    pressed: true,
                    modifiers,
                    ..
                } = e
                else {
                    return true;
                };

                let shift = modifiers.matches_exact(Modifiers::SHIFT);
                let vertical = matches!(key, ArrowUp | ArrowDown);
                let ours = list_has_keys || (search_has_keys && vertical);

                if ours && (shift || modifiers.is_none()) {
                    arrows.push((*key, shift));
                    return false;
                }

                true
            });
        });
    }

    if !arrows.is_empty() {
        // egui would otherwise also move keyboard focus off the quick filter.
        ui.memory_mut(|m| m.move_focus(egui::FocusDirection::None));
    }

    if list_has_keys && ui.input_mut(|i| i.consume_key(Modifiers::COMMAND, Key::A)) {
        state.select_all_files();
    }

    // Explorer's shortcuts for typing a path into the path bar.
    let edit_path = list_has_keys
        && ui.input_mut(|i| {
            i.consume_key(Modifiers::COMMAND, Key::L) || i.consume_key(Modifiers::ALT, Key::D)
        });

    // Escape selects nothing, as Unselect does. egui has already taken the
    // keyboard from a text box for it, so from the quick filter one press does
    // both; a rename box keeps it, to cancel the rename, and an open menu, to
    // close.
    if list_has_keys
        && !state.selection.paths.is_empty()
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Escape))
    {
        state.clear_file_selection();
    }

    // No header here, to save vertical space; it's obvious this is the file browser.
    // ui::panel_header(ui, "Files", &mut state.ui.panel_vis.file_browser);

    let bookmarked = state.dir_bookmarks.iter().any(|p| p == state.cwd());
    let home = state.home.clone();

    let mut open_clicked = false;
    let mut star_clicked = false;
    let mut path_selected = false;

    ui.horizontal(|ui| {
        ui.with_layout(Layout::right_to_left(Align::TOP), |ui| {
            if ui
                .button("📂")
                .on_hover_text("Open this directory in the system file manager")
                .clicked()
            {
                open_clicked = true;
            }
            star_clicked = ui::dirs::bookmark_star(ui, "dir", bookmarked, false, true).clicked();

            // Left-aligned in whatever width the buttons leave.
            ui.with_layout(Layout::left_to_right(Align::TOP), |ui| {
                path_selected = path_bar::draw(state, ui, bookmarked, edit_path);
            });
        });
    });

    if star_clicked {
        let msg = state.toggle_bookmark_cwd();
        state.push_out(msg, OutType::StdOut);
        if !bookmarked {
            let cwd = state.cwd().to_path_buf();
            state.touch_recent_dir(&cwd);
        }
    }

    if open_clicked {
        let cwd = state.cwd().to_path_buf();
        shell::commands::open_dir(&cwd, &mut |kind, msg| {
            state.push_out(msg, crate::out_type_for(kind));
        });
        state.touch_recent_dir(&cwd);
    }

    // Browser-style navigation row. Up goes to the parent dir; Back/Forward
    // walk the per-tab history maintained in `State::change_dir`. Buttons are
    // disabled when there's nowhere to go in that direction.
    let i = state.ui.active_tab;
    let parent = state.cwd().parent().map(Path::to_path_buf);
    let project_root = state
        .project_root
        .as_ref()
        .filter(|root| *root != state.cwd());
    let can_back = !state.ui.nav_back[i].is_empty();
    let can_forward = !state.ui.nav_forward[i].is_empty();

    // Common-destination shortcuts (see [files::shortcuts]): 🏠 Home,
    // 🖥 Desktop, 📥 Downloads, 🗃 app data, 📦 programs, 💼 per-user
    // programs (Windows only), 🖴 root, 🗑 trash.
    // Each is only enabled when the target actually exists, so we never `cd`
    // into a missing dir and push a diagnostic. On Windows, 🖴 is a menu of
    // drives and 🗑 opens the Recycle Bin in Explorer. Rows dragged onto ⬆
    // or a shortcut go to that dir. The first five (six on Windows) have keys too (see
    // [terminal::folder_keys]). The one for the dir already shown is green.

    let shortcuts = files::shortcuts(home.as_deref());

    let cwd = state.cwd();
    let mut go_up = false;
    let mut go_back = false;
    let mut go_forward = false;
    let mut go_to: Option<PathBuf> = None;
    let mut new_tab = false;
    let mut dropped: Option<FileDrop> = None;

    #[cfg(windows)]
    let mut open_bin = false;

    // Wraps so the shortcuts drop to a second row in a narrow panel.
    ui.horizontal_wrapped(|ui| {
        let up = ui
            .add_enabled(parent.is_some(), Button::new("⬆"))
            .on_hover_text("Parent directory");
        go_up = up.clicked();
        if let Some(parent) = &parent
            && let Some(d) = drop_target(ui, &up, parent)
        {
            dropped = Some(d);
        }

        if ui
            .add_enabled(can_back, Button::new("⬅"))
            .on_hover_text("Previous directory")
            .clicked()
        {
            go_back = true;
        }

        if ui
            .add_enabled(can_forward, Button::new("➡"))
            .on_hover_text("Next directory")
            .clicked()
        {
            go_forward = true;
        }

        if let Some(root) = project_root
            && ui
                .button("Project root")
                .on_hover_text(format!("Go to project root: {}", root.display()))
                .clicked()
        {
            go_to = Some(root.clone());
        }

        ui.add_space(20.);

        for (i, s) in shortcuts.into_iter().enumerate() {
            let dir = s.dir.filter(|d| d.is_dir());
            let hover = match terminal::folder_shortcut(ui.ctx(), i) {
                Some(keys) => format!("{} ({})", s.hover, ui.ctx().format_shortcut(&keys)),
                None => s.hover.to_string(),
            };

            let here = dir.as_deref().is_some_and(|d| same_dir(d, cwd));
            let resp = ui
                .add_enabled(
                    dir.is_some(),
                    Button::new(shortcut_label(ui, s.glyph, here)),
                )
                .on_hover_text(hover);
            if let Some(dir) = &dir
                && let Some(d) = drop_target(ui, &resp, dir)
            {
                dropped = Some(d);
            }
            if resp.middle_clicked() {
                go_to = dir;
                new_tab = true;
            } else if resp.clicked() {
                go_to = dir;
            }
        }

        #[cfg(windows)]
        {
            // Read afresh each frame the menu is open, so a USB stick
            // plugged in meanwhile shows up. A drive with no media is still
            // listed, as in Explorer; picking it reports the `cd` error.
            // Green at a drive's root, the only dirs with no parent.
            ui.menu_button(shortcut_label(ui, "🖴", parent.is_none()), |ui| {
                for d in files::drives() {
                    if ui.button(format!("{} {}", d.glyph, d.name)).clicked() {
                        go_to = Some(d.root);
                    }
                }

                // Each WSL distro's files.
                let distros = crate::wsl::distros();
                if !distros.is_empty() {
                    ui.separator();
                }
                for d in distros {
                    if ui.button(format!("🐧 {}", d.name)).clicked() {
                        go_to = Some(crate::wsl::unc_root(&d.name));
                    }
                }
            })
            .response
            .on_hover_text("This PC: devices and drives, and WSL");
            if ui
                .button("🗑")
                .on_hover_text("Recycle Bin (opens in Explorer)")
                .clicked()
            {
                open_bin = true;
            }
        }
    });

    #[cfg(windows)]
    if open_bin && let Err(e) = files::open_recycle_bin() {
        state.push_out(
            format!("open: failed to open the Recycle Bin: {e}"),
            OutType::StdErr,
        );
    }

    // Mouse buttons 4/5 (Back/Forward) act like ⬅/➡ while the pointer is
    // anywhere over this pane.
    if ui.rect_contains_pointer(pane_rect) {
        ui.input(|i| {
            go_back |= i.pointer.button_pressed(egui::PointerButton::Extra1);
            go_forward |= i.pointer.button_pressed(egui::PointerButton::Extra2);
        });
    }

    if let Some(d) = dropped {
        state.drop_files(&d.srcs, &d.dest, d.copy, ui.ctx());
    }
    if go_up {
        state.nav_up();
    } else if go_back {
        state.nav_back();
    } else if go_forward {
        state.nav_forward();
    } else if let Some(target) = go_to {
        if new_tab {
            state.open_dir_in_new_tab(target);
        } else {
            state.change_dir(target);
        }
    }

    // Listing filters. Each button is highlighted while the entries it
    // covers are shown. The Hidden attribute is Windows-only, so elsewhere
    // only the dotfile filter appears. Then Cut / Copy / Paste / Delete, the
    // sort order (see [files::sort_browser_files]), and while anything's
    // selected, Unselect. Wraps so the latter drop to a second row
    // in a narrow panel.
    let has_sel = !state.selection.paths.is_empty();
    let busy = state.file_op_busy();
    let mut filters_changed = false;
    let mut new_sort: Option<FileSort> = None;

    let (mut cut, mut copy, mut paste, mut unselect) = (false, false, false, false);
    let mut new_file = false;

    let mut new_folder = list_has_keys && ui.input_mut(|i| i.consume_shortcut(&NEW_FOLDER));
    let mut delete = list_has_keys
        && has_sel
        && !busy
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.input_mut(|i| i.consume_key(Modifiers::NONE, Key::Delete));

    // Not from Deep search results, which can't be renamed in place.
    let rename = (search_has_keys || list_has_keys)
        && state.deep_search.is_none()
        && state.selection.summary.is_none()
        && state.selected_file.is_some()
        && !egui::Popup::is_any_open(ui.ctx())
        && ui.input_mut(|i| i.consume_shortcut(&RENAME));

    ui.horizontal_wrapped(|ui| {
        let mut toggle = |ui: &mut Ui, on: &mut bool, label: &str, what: &str| {
            let hover = if *on {
                format!("Showing {what}. Click to hide them.")
            } else {
                format!("Hiding {what}. Click to show them.")
            };

            if ui
                .add(Button::selectable(*on, label))
                .on_hover_text(hover)
                .clicked()
            {
                *on = !*on;
                filters_changed = true;
            }
        };

        #[cfg(windows)]
        toggle(
            ui,
            &mut state.ui.show_hidden_attr,
            "👁 Hidden",
            "files and folders with the Hidden attribute",
        );

        toggle(
            ui,
            &mut state.ui.show_dotfiles,
            "👁 .dot",
            "files and folders whose names start with \".\"",
        );

        ui.separator();

        let new_folder_keys = ui.ctx().format_shortcut(&NEW_FOLDER);
        new_folder |= ui
            .button("+📁")
            .on_hover_text(format!(
                "New folder, named in a box above the listing ({new_folder_keys})"
            ))
            .clicked();

        new_file = ui
            .button("+🗋")
            .on_hover_text("New empty file, named (extension and all) in a box above the listing")
            .clicked();

        ui.separator();

        cut = ui
            .add_enabled(has_sel, Button::new("✂"))
            .on_hover_text("Cut the selected items, to move them where they're pasted (Ctrl+X)")
            .clicked();

        copy = ui
            .add_enabled(has_sel, Button::new("🗐"))
            .on_hover_text("Copy the selected items to the clipboard (Ctrl+C)")
            .clicked();

        paste = ui
            .add_enabled(!busy, Button::new("📋"))
            .on_hover_text(
                "Paste files from the clipboard into this folder (Ctrl+V).                  Works with files copied or cut in the system file manager too.",
            )
            .clicked();

        let spacing = ui.spacing().item_spacing.x;
        ui.spacing_mut().item_spacing.x = 12.0;
        delete |= ui
            .add_enabled(has_sel && !busy, delete_button("🗑"))
            .on_hover_text("Move the selected items to the Recycle Bin / Trash (Delete)")
            .clicked();
        ui.spacing_mut().item_spacing.x = spacing;

        // Its space is kept while it's hidden, so it never wraps the row
        // anew and shifts the listing under the pointer as a click selects.
        unselect = ui
            .add_visible(has_sel, Button::new("Unselect"))
            .on_hover_text("Unselect all items (Esc)")
            .clicked();

        if busy {
            ui.spinner();
        }

        if let Some(job) = &state.zip_job {
            let hover = if job.extracting {
                "Stop extracting, and remove the partial folder"
            } else {
                "Stop compressing, and remove the partial archive"
            };
            let abort =
                Button::new(RichText::new("Abort").color(ui.visuals().error_fg_color)).small();
            if ui
                .add_enabled(!job.aborted(), abort)
                .on_hover_text(hover)
                .clicked()
            {
                job.abort();
            }
        }
    });

    ui.horizontal_wrapped(|ui| {
        view_toggle(ui, &mut state.ui.files_view);
        tree_toggle(ui, &mut state.ui.files_tree);
        ui.add_space(8.);
        sort_buttons(&mut new_sort, state.ui.files_sort, ui);
    });

    if filters_changed {
        state.refresh_browser_files();
    }

    if let Some(sort) = new_sort {
        state.set_files_sort(sort);
    }

    if new_folder || new_file {
        state.start_create(new_folder);
    }

    if cut || copy {
        state.copy_selected(cut);
    }

    if unselect {
        state.clear_file_selection();
    }

    if delete {
        state.request_delete_selected();
    }

    if rename && let Some(path) = state.selected_file.as_ref().map(|d| d.path.clone()) {
        state.start_rename(&path, false);
    }

    // The same from the keyboard, while this pane has it: it was clicked
    // last, and no text box elsewhere has taken the keyboard since. Its own
    // search boxes leave the keys to the files, but text selected in them,
    // or in the details pane, is copied as usual instead. Since egui only
    // copies that at the end of the frame, the files wait for the next one
    // to see whether it did (see `ui::clipboard::capture`).
    let deep_search_id = search::deep_search_id();
    let own_box_focused = focused.is_some_and(|id| id == search_id || id == deep_search_id);
    if !modal_open
        && state.ui.files_active
        && state.ui.rename.is_none()
        && (own_box_focused || !ui.ctx().text_edit_focused())
    {
        let mut paste_key = false;
        ui.input(|i| {
            for e in &i.events {
                match e {
                    Event::Cut => state.ui.files_copy_pending = Some(true),
                    Event::Copy => state.ui.files_copy_pending = Some(false),
                    // egui-winit swallows Ctrl+V's key press, and only sends
                    // a Paste event when there's text on the clipboard, which
                    // there isn't for copied files. So paste on its release.
                    Event::Key {
                        key: Key::V,
                        pressed: false,
                        modifiers,
                        ..
                    } if modifiers.command => paste_key = true,
                    _ => {}
                }
            }
        });
        if state.ui.files_copy_pending.is_some() {
            ui.ctx().request_repaint();
        }

        // In a search box, text on the clipboard was pasted into it.
        paste |=
            paste_key && (!own_box_focused || clipboard::get_files().is_ok_and(|f| f.is_some()));
    }

    if paste {
        let cwd = state.cwd().to_path_buf();
        state.paste_files(cwd, ui.ctx());
    }

    // Deep search follows the Search box on its row while there's room for
    // it there (see [search::deep_search_min_width]), or else gets the next.
    const SEARCH_GAP: f32 = 12.;
    let one_row = ui.available_width()
        >= search::QUICK_SEARCH_WIDTH
            + ui.spacing().item_spacing.x
            + SEARCH_GAP
            + search::deep_search_min_width(ui);

    let mut search_changed = false;
    ui.horizontal(|ui| {
        // Text filter on names in this dir; cleared on cd (see
        // [State::refresh_browser_files]). By `search_id`, as it's checked
        // for the keyboard above, outside this row.
        search_changed = search::search_box_with_id(ui, &mut state.ui.files_search, search_id);
        if search_changed {
            state.refresh_browser_files_filter();
        }
        if one_row {
            ui.add_space(SEARCH_GAP);
            search::deep_search_bar(state, ui);
        }
    });
    if !one_row {
        search::deep_search_bar(state, ui);
    }

    if search_changed {
        match state.shown_files().first().map(|p| p.to_path_buf()) {
            Some(path) => state.select_file(&path),
            None => state.clear_file_selection(),
        }
    }

    let arrow_moved = move_selection(state, &arrows);

    if open_selected {
        let action = state.selected_file.as_ref().map(|file| {
            if file.is_folder {
                ListAction::ChangeDir(file.path.clone())
            } else {
                ListAction::OpenFile(file.path.clone())
            }
        });
        ui::apply_action(state, action);
    }

    ui.separator();

    // A picture only while a single image is selected.
    let image = state
        .selected_file
        .as_ref()
        .filter(|d| state.selection.summary.is_none() && !d.is_folder && viewer::is_image(&d.path))
        .map(|d| (d.path.as_path(), d.modified));
    state.file_preview.set(ui.ctx(), image);

    // A rename in the details pane of an entry it no longer shows (another
    // row was clicked, say) is applied, as a click elsewhere would.
    let stale_rename = state.ui.rename.as_ref().is_some_and(|r| {
        r.in_details
            && (state.selection.summary.is_some()
                || state
                    .selected_file
                    .as_ref()
                    .is_none_or(|d| d.path != r.path))
    });
    if stale_rename {
        state.commit_rename();
    }

    // Added before the list so it claims the bottom of the panel; the list
    // then fills the space left above it.
    let details_height = divider.height(ui, state.ui.files_details_split, ui::MIN_SPLIT_HEIGHT);
    let details = Panel::bottom("file_details_panel")
        .resizable(false)
        .exact_size(details_height)
        .frame(Frame::new().inner_margin(egui::Margin::symmetric(0, 4)))
        .show(ui, |ui| {
            let home = state.home.as_deref();
            ui::file_details(
                state.selected_file.as_ref(),
                state.folder_size.as_ref(),
                state.selection.summary.as_ref(),
                state.ui.rename.as_mut().filter(|r| r.in_details),
                state.deep_search.is_none(),
                home,
                &state.file_preview,
                ui,
            )
        });
    match details.inner {
        Some(ui::DetailsAction::CalculateSize) => state.calculate_folder_size(ui.ctx()),
        Some(ui::DetailsAction::StartRename(p)) => state.start_rename(&p, true),
        Some(ui::DetailsAction::RenameDone(true)) => state.commit_rename(),
        Some(ui::DetailsAction::RenameDone(false)) => state.ui.rename = None,
        None => {}
    }

    // Left of the listing, above the details pane.
    file_tree::draw(state, ui);

    // A new folder or file being named. Outside the listing's scroll area,
    // so it stays in view.
    let mut created = false;
    if let Some(c) = &mut state.ui.create {
        match create_box(ui, c) {
            Some(true) => {
                state.commit_create();
                created = true;
            }
            Some(false) => state.ui.create = None,
            None => {}
        }
    }

    // While a Deep search is set, its results stand in for the listing.
    if let Some(search) = &state.deep_search {
        let home = state.home.as_deref();
        let tab_distro = state.here().map(|h| h.distro);
        let listed = state.ui.search_panel.listed(home);
        let action = search::deep_search_results(
            search,
            &state.ui.files_search,
            &state.selection.paths,
            &listed,
            state.bookmarks(),
            home,
            tab_distro.as_deref(),
            false,
            ui,
        );
        apply_row_action(state, ui, action);
    } else {
        // A new entry is scrolled into view, as the arrow keys' are, and so
        // is a file whose path was typed, or that Search showed here.
        let revealed = std::mem::take(&mut state.ui.files_reveal);
        file_list(
            state,
            ui,
            search_changed,
            arrow_moved || created || path_selected || revealed,
        );
    }

    // After the list, so the divider is on top of it for the pointer.
    divider.end(ui, details.response.rect, &mut state.ui.files_details_split);
}

/// Run after all panels have had a chance to accept a file drag.
pub(super) fn handle_drag(state: &mut State, ui: &Ui) {
    finish_saved_dir_drop(state, ui);
    drag_preview(ui);
    drag_out(state, ui);
}

/// A shortcut button's glyph, in green when `current`: when its dir is the
/// one already shown.
fn shortcut_label(ui: &Ui, glyph: &str, current: bool) -> RichText {
    let text = RichText::new(glyph);
    if !current {
        return text;
    }
    text.color(if ui.visuals().dark_mode {
        CURRENT_SHORTCUT_DARK
    } else {
        CURRENT_SHORTCUT_LIGHT
    })
}

/// Whether `a` and `b` name the same dir. Windows ignores case, so a typed
/// `cd downloads` leaves the cwd spelled that way and still counts.
fn same_dir(a: &Path, b: &Path) -> bool {
    a == b || (cfg!(windows) && a.as_os_str().eq_ignore_ascii_case(b.as_os_str()))
}

fn delete_button(label: &str) -> Button<'_> {
    Button::new(RichText::new(label).color(Color32::WHITE)).fill(Color32::from_rgb(180, 45, 45))
}

/// Shown outside the pane so it remains available if the pane is hidden.
pub(super) fn delete_popup(state: &mut State, ctx: &egui::Context) {
    let Some(paths) = &state.ui.delete_pending else {
        return;
    };
    let destination = if cfg!(windows) {
        "Recycle Bin"
    } else {
        "Trash"
    };

    let mut confirm = false;
    let mut cancel = false;

    let modal = Modal::new(Id::new("delete_files_popup")).show(ctx, |ui| {
        ui::scale_panel_fonts(ui, state.gui_font_size);
        ui.set_width(360.0_f32.min((ctx.content_rect().width() - 48.0).max(100.0)));
        ui.heading("Delete selected items?");

        let items = ui::plural(paths.len(), "item", "items");
        ui.label(format!("Move {items} to the {destination}?"));
        ui.add_space(4.0);

        ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
            for path in paths {
                ui.label(render_with_tilde(path, state.home.as_deref()));
            }
        });

        ui.add_space(8.0);
        ui.horizontal(|ui| {
            let delete = ui.add(delete_button("Delete"));
            let keep = ui.button("Cancel");
            // Keep keyboard focus in the modal, starting on Delete, so Enter confirms.
            if !delete.has_focus() && !keep.has_focus() {
                delete.request_focus();
            }
            confirm = delete.clicked();
            cancel = keep.clicked();
        });
    });

    if confirm {
        state.confirm_delete(ctx);
    } else if cancel || modal.should_close() {
        state.ui.delete_pending = None;
    }

    if state.ui.delete_pending.is_none() {
        ctx.request_repaint();
    }
}

/// Shown while a paste or drop is held back because some of the items' names
/// are taken where they're going (see [crate::state::PasteConflict]), as a file manager
/// asks: replace what's there (it goes to the Recycle Bin / Trash), keep
/// both under new names, skip those items, or paste nothing. Esc or a click
/// outside is Cancel. Outside the pane, like [delete_popup].
pub(super) fn paste_conflict_popup(state: &mut State, ctx: &egui::Context) {
    let Some(c) = &state.ui.paste_conflict else {
        return;
    };
    let home = state.home.as_deref();
    let trash = if cfg!(windows) {
        "Recycle Bin"
    } else {
        "Trash"
    };
    let n = c.clashes.len();
    let some_free = c.srcs.len() > n;
    // What Keep both names them, as for `notes.txt`.
    let renamed = if c.moving {
        "\"notes (2).txt\""
    } else {
        "\"notes - Copy.txt\""
    };

    let mut choice = None;
    let mut cancel = false;

    let modal = Modal::new(Id::new("paste_conflict_popup")).show(ctx, |ui| {
        ui::scale_panel_fonts(ui, state.gui_font_size);
        ui.set_width(380.0_f32.min((ctx.content_rect().width() - 48.0).max(100.0)));
        ui.heading(if n == 1 {
            "An item with this name is already there"
        } else {
            "Items with these names are already there"
        });

        let verb = if c.moving { "moved" } else { "pasted" };
        let mut lead = ui::path_job(ui, &c.dest, home);
        let body = egui::TextFormat {
            font_id: TextStyle::Body.resolve(ui.style()),
            color: Color32::PLACEHOLDER,
            ..Default::default()
        };
        let has = match n {
            1 => format!(" already has an item named as one being {verb}:"),
            n => format!(" already has {n} items named as ones being {verb}:"),
        };
        lead.append(&has, 0.0, body);
        ui.label(lead);
        ui.add_space(4.0);

        ScrollArea::vertical().max_height(180.0).show(ui, |ui| {
            for path in &c.clashes {
                let name = path.file_name().map_or_else(
                    || path.display().to_string(),
                    |n| n.to_string_lossy().into_owned(),
                );
                let text = if path.is_dir() {
                    format!("📁 {name}")
                } else {
                    name
                };
                ui.label(RichText::new(text).monospace());
            }
        });

        ui.add_space(8.0);
        ui.horizontal_wrapped(|ui| {
            let replace = ui.button("Replace").on_hover_text(format!(
                "Move the items already there to the {trash}, and put these in their place. \
                 A folder is replaced whole, not merged."
            ));
            let keep = ui.button("Keep both").on_hover_text(format!(
                "Put these beside the ones there, under new names: notes.txt becomes {renamed}"
            ));
            let skip = some_free.then(|| {
                ui.button("Skip these")
                    .on_hover_text("Leave these out, and go on with the rest")
            });
            let stop = ui.button("Cancel").on_hover_text("Do nothing");

            // Keep keyboard focus in the modal, starting on Keep both, which
            // touches nothing that's there, so Enter does that.
            let buttons = [Some(&replace), Some(&keep), skip.as_ref(), Some(&stop)];
            if !buttons.iter().flatten().any(|b| b.has_focus()) {
                keep.request_focus();
            }

            if replace.clicked() {
                choice = Some(OnConflict::Replace);
            } else if keep.clicked() {
                choice = Some(OnConflict::KeepBoth);
            } else if skip.is_some_and(|b| b.clicked()) {
                choice = Some(OnConflict::Skip);
            }
            cancel = stop.clicked();
        });
    });

    if choice.is_some() || cancel || modal.should_close() {
        state.resolve_paste_conflict(choice, ctx);
        ctx.request_repaint();
    }
}

/// Move the Files selection by `arrows`, each as [arrow_target] says, in the
/// listing as last laid out; those with Shift (`true`) extend it instead,
/// as Shift+click does. Returns whether it moved.
fn move_selection(state: &mut State, arrows: &[(Key, bool)]) -> bool {
    let mut moved = false;
    for &(key, shift) in arrows {
        let rows = &state.ui.browser_files_filter;
        let path_at = |k: usize| &state.browser_files[rows[k]].path;
        let from = state
            .selected_file
            .as_ref()
            .and_then(|d| (0..rows.len()).find(|&k| *path_at(k) == d.path));

        let columns = state.ui.files_columns;
        let to = match state.ui.files_view {
            FilesView::LargeIcons => grid_arrow_target(key, from, rows.len(), columns),
            FilesView::CompactText => arrow_target(key, from, rows.len(), columns),
        };
        let Some(to) = to.filter(|&to| Some(to) != from) else {
            continue;
        };

        let path = path_at(to).clone();
        if shift {
            state.select_range(&path, false);
        } else {
            state.select_file(&path);
        }
        moved = true;
    }

    moved
}

/// Where an arrow `key` moves the selection in a list of `len` items laid
/// out in `columns` columns by [ui::list_columns], from item `from` (or from
/// nothing selected, the first item, or for Up the last). Up and Down step
/// through the list, wrapping around at its ends: down a column, then on to
/// the top of the next. Left and Right move to the same row of the column
/// beside, or to the last item when that column is shorter. `None` when
/// there's nowhere to go.
fn arrow_target(key: Key, from: Option<usize>, len: usize, columns: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let Some(i) = from else {
        return Some(if key == Key::ArrowUp { len - 1 } else { 0 });
    };
    let per_col = ui::column_len(len, columns);
    match key {
        Key::ArrowUp => Some((i + len - 1) % len),
        Key::ArrowDown => Some((i + 1) % len),
        Key::ArrowLeft => i.checked_sub(per_col),
        Key::ArrowRight => ((i / per_col + 1) * per_col < len).then(|| (i + per_col).min(len - 1)),
        _ => None,
    }
}

/// As [arrow_target], for the icon grid, filled across rows of `columns`
/// as Explorer's is. Left and Right step through it; Up and Down move to
/// the row beside, or Down to the last item when that row is shorter.
fn grid_arrow_target(key: Key, from: Option<usize>, len: usize, columns: usize) -> Option<usize> {
    if len == 0 {
        return None;
    }
    let Some(i) = from else {
        return Some(if key == Key::ArrowUp { len - 1 } else { 0 });
    };

    let columns = columns.max(1);
    match key {
        Key::ArrowLeft => i.checked_sub(1),
        Key::ArrowRight => (i + 1 < len).then_some(i + 1),
        Key::ArrowUp => i.checked_sub(columns),
        Key::ArrowDown => ((i / columns + 1) * columns < len).then(|| (i + columns).min(len - 1)),
        _ => None,
    }
}

/// The Files panel's listing of its dir: one row per entry, in columns when
/// they fit, or a grid of icons (see [draw]). `search_changed` and
/// `arrow_moved` say the selection just moved, to be scrolled into view.
fn file_list(state: &mut State, ui: &mut Ui, search_changed: bool, arrow_moved: bool) {
    let listed = state.ui.search_panel.listed(state.home.as_deref());

    let cut = state.ui.clipboard.sys.cut_paths();
    let lead = state.selected_file.as_ref().map(|d| d.path.as_path());
    let tab_distro = state.here().map(|h| h.distro);
    let dark = ui.visuals().dark_mode;
    let mut action: Option<RowAction> = None;
    let mut background: Option<RowAction> = None;

    let mut rename_done: Option<bool> = None;

    let position = |path: &Path| {
        state
            .ui
            .browser_files_filter
            .iter()
            .position(|&i| state.browser_files[i].path == path)
    };

    let reveal = if search_changed || arrow_moved {
        lead.and_then(position)
    } else {
        None
    };
    let editing = state
        .ui
        .rename
        .as_ref()
        .filter(|r| !r.in_details)
        .and_then(|r| position(&r.path));

    let columns = ScrollArea::vertical()
        .id_salt("file_browser_scroll")
        .auto_shrink([false, false])
        .show_viewport(ui, |ui, viewport| {
            // Under the rows, so it only gets clicks between and below them.
            background = background_action(ui, true);
            drag_autoscroll(ui);

            let items = &state.ui.browser_files_filter;
            if items.is_empty() {
                if !state.ui.files_search.is_empty() {
                    ui.label(RichText::new("No matches.").italics().weak());
                }

                return 1;
            }

            let layout = FileLayout::new(ui, state.ui.files_view, items.len(), state.file_name_len);
            if let Some(n) = reveal {
                ui.scroll_to_rect(layout.cell(n), search_changed.then_some(Align::TOP));
            }

            for n in layout.visible(viewport, editing) {
                let f = &state.browser_files[items[n]];
                let id = ui.id().with(&f.path);
                let mut child =
                    ui.new_child(egui::UiBuilder::new().id(id).max_rect(layout.cell(n)));
                let ui = &mut child;

                let entry = EntryLook::new(
                    state,
                    f,
                    state.selection.paths.contains(&f.path),
                    cut.contains(&f.path),
                    dark,
                );
                let rename = row_rename(&mut state.ui.rename, &f.path);
                let resp = if let Some(grid) = &layout.icons {
                    let sense = if rename.is_some() {
                        Sense::hover()
                    } else {
                        Sense::click_and_drag()
                    };
                    let (rect, resp) = ui.allocate_exact_size(grid.tile, sense);
                    let (name_rect, elided) =
                        grid.paint_tile(ui, rect, &resp, f, &entry, rename.is_none());

                    if let Some(r) = rename {
                        let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(name_rect));
                        rename_done = bare_rename_box(&mut ui, r, f.is_folder);

                        continue;
                    }

                    resp.widget_info(|| {
                        egui::WidgetInfo::selected(
                            egui::WidgetType::Button,
                            true,
                            entry.is_selected,
                            &f.disp_name,
                        )
                    });

                    if elided {
                        resp.on_hover_text(&f.disp_name)
                    } else {
                        resp
                    }
                } else {
                    if let Some(r) = rename {
                        rename_done = rename_box(ui, r, f.is_folder);

                        continue;
                    }

                    entry_row(
                        ui,
                        &layout.measure,
                        f,
                        &f.disp_name,
                        &entry,
                        state.file_name_len,
                    )
                };

                let row_file = RowFile {
                    path: &f.path,
                    is_folder: f.is_folder,
                    tab_distro: tab_distro.as_deref(),
                    renamable: true,
                    global: false,
                    listed: &listed,
                    bookmarks: state.bookmarks(),
                };
                if let Some(a) = row_action(ui, &resp, row_file) {
                    action = Some(a);
                }
            }

            layout.columns
        })
        .inner;
    state.ui.files_columns = columns;

    match rename_done {
        Some(true) => state.commit_rename(),
        Some(false) => state.ui.rename = None,
        None => {}
    }

    apply_row_action(state, ui, action.or(background));
}

/// Fixed-size cells. Icons fill across, compact lists fill down.
struct FileLayout {
    icons: Option<IconGrid>,
    measure: RowMeasure,
    origin: Pos2,
    size: Vec2,
    step: Vec2,
    columns: usize,
    rows: usize,
    len: usize,
}

impl FileLayout {
    fn new(ui: &mut Ui, view: FilesView, len: usize, name_len: usize) -> Self {
        let measure = RowMeasure::new(ui);
        let icons = (view == FilesView::LargeIcons).then(|| IconGrid::new(ui));
        let (columns, size) = if let Some(grid) = &icons {
            ui.spacing_mut().item_spacing = Vec2::splat(2.);

            (ui::list_column_count(ui, grid.tile.x), grid.tile)
        } else {
            ui.spacing_mut().item_spacing.y = 0.;
            let min_width = name_len as f32 * measure.char_width + measure.extra;
            let columns = ui::list_column_count(ui, min_width);
            let spacing = ui.spacing();
            let width = (ui.available_width() - spacing.item_spacing.x * (columns - 1) as f32)
                / columns as f32;
            let height = measure
                .icon_slot
                .y
                .max(ui.text_style_height(&TextStyle::Monospace))
                + 2. * spacing.button_padding.y;

            (
                columns,
                egui::vec2(width, height.max(spacing.interact_size.y)),
            )
        };

        let rows = len.div_ceil(columns);
        let origin = ui.max_rect().min;
        let step = size + ui.spacing().item_spacing;
        ui.set_min_height(rows as f32 * step.y - ui.spacing().item_spacing.y);

        Self {
            icons,
            measure,
            origin,
            size,
            step,
            columns,
            rows,
            len,
        }
    }

    fn column_row(&self, n: usize) -> (usize, usize) {
        if self.icons.is_some() {
            (n % self.columns, n / self.columns)
        } else {
            (n / self.rows, n % self.rows)
        }
    }

    fn cell(&self, n: usize) -> Rect {
        let (col, row) = self.column_row(n);
        let pos = self.origin + egui::vec2(col as f32 * self.step.x, row as f32 * self.step.y);

        Rect::from_min_size(pos, self.size)
    }

    fn visible(&self, viewport: Rect, editing: Option<usize>) -> impl Iterator<Item = usize> {
        let first = (viewport.min.y / self.step.y).floor() as usize;
        let end = (viewport.max.y / self.step.y).ceil() as usize + 1;
        let rows = first.saturating_sub(1)..end.min(self.rows);

        // Keep the rename box focused even when scrolled out of view.
        let extra = editing.filter(|&n| !rows.contains(&self.column_row(n).1));

        rows.flat_map(move |row| {
            (0..self.columns).map(move |col| {
                if self.icons.is_some() {
                    row * self.columns + col
                } else {
                    col * self.rows + row
                }
            })
        })
        .filter(|&n| n < self.len)
        .chain(extra)
    }
}

/// How a Files entry is drawn, in either view, or the tree.
pub(super) struct EntryLook {
    is_selected: bool,
    bookmarked: bool,
    /// A bookmarked folder's category.
    dir_type: Option<DirType>,
    /// On the clipboard to be moved; its icon is ghosted.
    cut: bool,
    file_type: Option<file_icons::FileType>,
    /// Its name's color, if not the default.
    color: Option<Color32>,
}

impl EntryLook {
    /// `f`'s look when `is_selected`, and `cut` to the clipboard.
    pub(super) fn new(
        state: &State,
        f: &BrowserFile,
        is_selected: bool,
        cut: bool,
        dark: bool,
    ) -> Self {
        let bookmarked = state.bookmarks().contains(&f.path, f.is_folder);
        let dir_type = (f.is_folder && bookmarked).then(|| state.bookmark_type(&f.path));
        let file_type = if f.is_folder {
            None
        } else {
            file_icons::file_type(&f.path)
        };

        let mut color = (bookmarked && !is_selected && !dark).then_some(BOOKMARKED_TEXT);
        if f.is_folder {
            // Same color this folder has in any path shown elsewhere.
            let path = render_with_tilde(&f.path, state.home.as_deref());
            if let Some(c) = path_color::last_color(&path, Some("~"), dark) {
                color = Some(c);
            }
        } else if f.is_executable {
            color = Some(COLOR_EXECUTABLE);
        } else if let Some(t) = file_type {
            color = Some(t.name_color(dark));
        }

        Self {
            is_selected,
            bookmarked,
            dir_type,
            cut,
            file_type,
            color,
        }
    }

    fn highlight_bookmark(&self) -> bool {
        self.bookmarked && !self.is_selected
    }
}

/// Measures of an [entry_row], from the font.
pub(super) struct RowMeasure {
    icon_slot: Vec2,
    char_width: f32,
    /// A row's width besides its name: the icon, the gap after it, and the
    /// button's padding.
    extra: f32,
}

impl RowMeasure {
    pub(super) fn new(ui: &Ui) -> Self {
        let icon_slot = file_icons::slot_size(ui);
        let s = ui.spacing();

        Self {
            icon_slot,
            char_width: ui::chars_width(ui, TextStyle::Monospace, 1.),
            extra: icon_slot.x + s.icon_spacing + 2. * s.button_padding.x,
        }
    }
}

/// A compact list or tree row for `f`: its icon, then `name`, cut in the
/// middle to `max_len` chars, or what fits in `ui`'s width. As wide as that,
/// so the whole row is clickable and the selection highlight spans it.
pub(super) fn entry_row(
    ui: &mut Ui,
    m: &RowMeasure,
    f: &BrowserFile,
    name: &str,
    look: &EntryLook,
    max_len: usize,
) -> Response {
    let file_icon_id = Id::new("file_icon");
    let text = |s: &str| {
        let rich = RichText::new(s).monospace();
        match look.color {
            Some(c) => rich.color(c),
            None => rich,
        }
    };

    // A folder's 📁 in its name's color, ghosted if cut, or the space a
    // file's icon is painted in (see [file_icons]), so all the names line up.
    let icon = if f.is_folder && look.cut {
        let c = look
            .color
            .unwrap_or_else(|| ui.visuals().widgets.inactive.text_color());
        Atom::from(
            RichText::new("📁")
                .monospace()
                .color(c.gamma_multiply(file_icons::CUT_OPACITY)),
        )
    } else if f.is_folder {
        Atom::from(text("📁"))
    } else {
        Atom::custom(file_icon_id, m.icon_slot)
    };

    let fits = ((ui.available_width() - m.extra) / m.char_width).max(0.) as usize;
    let name = text(&truncate_middle(name, max_len.min(fits))).atom_shrink(true);

    let mut row = Button::selectable(look.is_selected, (icon, name))
        .truncate()
        .sense(Sense::click_and_drag())
        .min_size(egui::vec2(ui.available_width(), 0.0));
    if look.highlight_bookmark() {
        row = row
            .fill(bookmarked_fill(ui.visuals().dark_mode))
            .frame_when_inactive(true);
    }

    let out = row.atom_ui(ui);
    if let (Some(t), Some(slot)) = (look.file_type, out.rect(file_icon_id)) {
        file_icons::paint(ui, slot, t, look.cut);
    }

    out.response
}

/// The icon grid's measures, from the font: about Explorer's Medium icons.
struct IconGrid {
    /// An icon's height.
    icon: f32,
    /// Space around a tile's icon and name.
    pad: f32,
    tile: Vec2,
    font: FontId,
}

impl IconGrid {
    fn new(ui: &Ui) -> Self {
        let font = TextStyle::Body.resolve(ui.style());
        let row = ui.text_style_height(&TextStyle::Body);
        let icon = (3.8 * font.size).round();
        let pad = (0.3 * font.size).round();
        // Two lines of name under the icon.
        let tile = egui::vec2((1.7 * icon).round(), 3. * pad + icon + 2. * row);

        Self {
            icon,
            pad,
            tile,
            font,
        }
    }

    /// Paint `f`'s tile in `rect`: its highlight, icon, and `with_name`, its
    /// name, wrapped to two lines. Returns where the name goes, and whether
    /// it was cut short.
    fn paint_tile(
        &self,
        ui: &Ui,
        rect: Rect,
        resp: &Response,
        f: &BrowserFile,
        look: &EntryLook,
        with_name: bool,
    ) -> (Rect, bool) {
        let icon_rect = Rect::from_min_size(
            rect.min + egui::vec2(0., self.pad),
            egui::vec2(rect.width(), self.icon),
        );
        let name_rect = Rect::from_min_max(
            egui::pos2(rect.left() + self.pad, icon_rect.bottom() + self.pad),
            egui::pos2(rect.right() - self.pad, rect.bottom() - self.pad),
        );
        if !ui.is_rect_visible(rect) {
            return (name_rect, false);
        }

        // As a selectable button's frame.
        let visuals = ui.style().interact_selectable(resp, look.is_selected);
        if look.is_selected || look.bookmarked || resp.hovered() {
            let fill = if look.highlight_bookmark() {
                bookmarked_fill(ui.visuals().dark_mode)
            } else {
                visuals.weak_bg_fill
            };
            ui.painter().rect(
                rect,
                visuals.corner_radius,
                fill,
                visuals.bg_stroke,
                StrokeKind::Inside,
            );
        }

        if f.is_folder {
            file_icons::paint_folder(
                ui,
                icon_rect,
                self.icon,
                look.cut,
                look.dir_type.map(DirType::color),
            );
        } else {
            file_icons::paint_large(ui, icon_rect, look.file_type, self.icon, look.cut);
        }

        if !with_name {
            return (name_rect, false);
        }

        let color = look.color.unwrap_or_else(|| visuals.text_color());
        let mut job = LayoutJob::single_section(
            f.disp_name.clone(),
            TextFormat::simple(self.font.clone(), color),
        );
        job.wrap = TextWrapping {
            max_width: name_rect.width(),
            max_rows: 2,
            ..Default::default()
        };
        job.halign = Align::Center;
        let galley = ui.painter().layout_job(job);
        let elided = galley.elided;
        // Centered on this x, with `halign`.
        let pos = egui::pos2(name_rect.center().x, name_rect.top());
        ui.painter().galley(pos, galley, color);

        (name_rect, elided)
    }
}

/// What a click, drag or drop on a Files row asks for (in the listing, or
/// Deep search results), besides what the other lists' rows can.
pub(super) enum RowAction {
    /// Open the row, go into it, or open it in a new tab.
    List(ListAction),
    /// A plain click: select just this row.
    Select(PathBuf),
    /// Ctrl+click: add the row to the selection, or take it out.
    Toggle(PathBuf),
    /// Shift+click: select from the last row clicked to this one, adding to
    /// what's selected if Ctrl is held too (`true`).
    Range(PathBuf, bool),
    /// A right-click: select just this row, unless it's selected already, so
    /// the menu it opens acts on the selection, as in a file manager.
    RightClick(PathBuf),
    /// A click on the background, or right-click: select nothing.
    Deselect,
    /// An item picked from the right-click menu (see [context_menu]).
    Menu(MenuItem),
    /// A drag of this row began, taking the rest of the selection with it
    /// if it's selected.
    Drag(PathBuf),
    Drop(FileDrop),
}

/// A Files row's file or folder.
#[derive(Clone, Copy)]
pub(super) struct RowFile<'a> {
    pub path: &'a Path,
    pub is_folder: bool,
    /// The WSL distro the tab's in, if any.
    pub tab_distro: Option<&'a str>,
    /// Can be renamed in place: a listing row, not a Deep search hit.
    pub renamable: bool,
    /// A Search panel hit: its menu lacks the Files panel's cwd and
    /// selection items, and offers Open folder.
    pub global: bool,
    /// The Search panel's dirs, for a folder's Add to search.
    pub listed: &'a Listed,
    /// For Add / Remove bookmark.
    pub bookmarks: Bookmarks<'a>,
}

/// What `resp`, the Files row for `row`, was clicked, dragged or dropped on
/// for. A folder takes rows dropped on it (see [drop_target]).
pub(super) fn row_action(ui: &Ui, resp: &Response, row: RowFile) -> Option<RowAction> {
    let RowFile {
        path, is_folder, ..
    } = row;

    remember_drag_press(ui, resp, path);
    if is_folder && let Some(drop) = drop_target(ui, resp, path) {
        return Some(RowAction::Drop(drop));
    }
    if let Some(item) = context_menu(ui, resp, Some(row)) {
        return Some(RowAction::Menu(item));
    }
    let path = path.to_path_buf();
    if resp.drag_started_by(egui::PointerButton::Primary) {
        return Some(RowAction::Drag(path));
    }

    // A double-click's first click has already selected the row. Then a
    // folder navigates into it; a file opens with its associated program,
    // just like a desktop file manager. A middle click opens a folder in a
    // new tab.
    let action = if resp.secondary_clicked() {
        RowAction::RightClick(path)
    } else if is_folder && resp.middle_clicked() {
        RowAction::List(ListAction::NewTabDir(path))
    } else if resp.double_clicked() {
        RowAction::List(if is_folder {
            ListAction::ChangeDir(path)
        } else {
            ListAction::OpenFile(path)
        })
    } else if resp.clicked() {
        let m = ui.input(|i| i.modifiers);
        if m.shift {
            RowAction::Range(path, m.command)
        } else if m.command {
            RowAction::Toggle(path)
        } else {
            RowAction::Select(path)
        }
    } else {
        return None;
    };
    Some(action)
}

/// Register the visible part of a Files list's `ui` (a [ScrollArea]'s
/// contents) for clicks before its rows, so it gets those that miss them:
/// a plain one selects nothing, as in a file manager, and so does a
/// right-click, which opens its menu if `menu`.
pub(super) fn background_action(ui: &Ui, menu: bool) -> Option<RowAction> {
    let resp = ui.interact(
        view_rect(ui),
        ui.id().with("files_background"),
        Sense::click(),
    );
    if menu && let Some(item) = context_menu(ui, &resp, None) {
        return Some(RowAction::Menu(item));
    }

    let plain = ui.input(|i| !i.modifiers.command && !i.modifiers.shift);

    ((resp.clicked() && plain) || resp.secondary_clicked()).then_some(RowAction::Deselect)
}

/// What's picked from the Files right-click menu.
pub(super) enum MenuItem {
    /// Open the file in a viewer window.
    View(PathBuf),
    /// Open the file in a viewer window's editor, or an image in Paint.
    Edit(PathBuf),
    /// Open the file with the OS's default program.
    Open(PathBuf),
    /// Run the Linux program in this WSL distro.
    RunWsl(PathBuf, String),
    /// Run the script, in this WSL distro or the system shell.
    RunScript(PathBuf, Option<String>),
    /// Extract the zip archive into a folder beside it.
    Extract(PathBuf),
    NewFolder,
    NewFile,
    /// Compress the selected rows into a zip archive.
    Compress,
    /// Cut (`true`) or copy the selected rows.
    CutCopy(bool),
    /// Rename the row in place.
    Rename(PathBuf),
    /// Paste the clipboard's files into this folder, or with `None`, the
    /// tab's cwd.
    Paste(Option<PathBuf>),
    /// Go to the folder holding this Search panel hit, selecting it.
    OpenFolder(PathBuf),
    /// Add the folder to the Search panel's dirs, or remove it.
    ToggleSearch(PathBuf),
    /// Bookmark the folder, or remove its bookmark.
    ToggleBookmark(PathBuf),
    /// Likewise, for a file.
    ToggleFileBookmark(PathBuf),
}

/// Adds a right-click menu item, and returns its response.
type AddItem<'a> = dyn FnMut(&mut Ui, Button<'static>, MenuItem) -> Response + 'a;

/// How a file runs, for its right-click menu and a double-click.
#[derive(Clone)]
pub(super) enum Runs {
    /// It doesn't, or only as its default program opens it.
    Not,
    /// A program the OS runs: an `.exe` on Windows, or +x elsewhere.
    Native,
    /// A Linux program in a WSL tab, or in a distro: run in that distro.
    InWsl(String),
    /// A Linux program on a Windows drive: run in any distro, the default
    /// first.
    WithWsl(Vec<String>),
}

impl Runs {
    /// For the file at `path`, listed in a tab in `tab_distro`, if WSL. On
    /// Windows, reads its first bytes when it has no extension.
    pub(super) fn of(path: &Path, tab_distro: Option<&str>) -> Self {
        if wsl::is_linux_program(path)
            && let Some(dir) = path.parent()
        {
            if let Some(here) = Here::of(dir, tab_distro) {
                return Self::InWsl(here.distro);
            }

            let distros: Vec<String> = wsl::distros().into_iter().map(|d| d.name).collect();
            let reachable = distros
                .first()
                .is_some_and(|d| Here::of(dir, Some(d)).is_some());
            if reachable {
                return Self::WithWsl(distros);
            }
        }

        if files::is_executable_path(path) {
            Self::Native
        } else {
            Self::Not
        }
    }

    /// How the script at `path` runs from its menu's Run (see
    /// [files::script]): [Self::Native] in the system shell, or a `.sh` on
    /// Windows in the distro it's in, or any.
    fn of_script(path: &Path) -> Self {
        let Some(script) = files::script(path) else {
            return Self::Not;
        };
        if !cfg!(windows) || script != files::Script::Sh {
            return Self::Native;
        }
        let Some(dir) = path.parent() else {
            return Self::Not;
        };

        if let Some(here) = Here::of(dir, None) {
            return Self::InWsl(here.distro);
        }

        let distros: Vec<String> = wsl::distros().into_iter().map(|d| d.name).collect();
        let reachable = distros
            .first()
            .is_some_and(|d| Here::of(dir, Some(d)).is_some());

        if reachable {
            Self::WithWsl(distros)
        } else {
            Self::Not
        }
    }

    /// The distro a double-click runs it in, if a Linux program.
    pub(super) fn wsl_default(&self) -> Option<&str> {
        match self {
            Self::InWsl(d) => Some(d),
            Self::WithWsl(ds) => ds.first().map(String::as_str),
            _ => None,
        }
    }
}

/// Where the open right-click menu's file, and how it runs, are kept: worked
/// out once as it opens, since that may read the file.
fn menu_runs_id() -> Id {
    Id::new("files_menu_runs")
}

/// Whether the clipboard held files as the open right-click menu opened.
fn menu_can_paste_id() -> Id {
    Id::new("files_menu_can_paste")
}

/// The right-click menu of `resp`, a Files `row` or the background under
/// them. Returns what's picked from it. As in a file manager, only a row's
/// menu acts on the selection, and the file items at its top, on that row.
fn context_menu(ui: &Ui, resp: &Response, row: Option<RowFile>) -> Option<MenuItem> {
    let keys = |key| {
        ui.ctx()
            .format_shortcut(&KeyboardShortcut::new(Modifiers::COMMAND, key))
    };
    let new_folder_keys = ui.ctx().format_shortcut(&NEW_FOLDER);
    // Paste goes into a folder row, or from the background, the cwd. Not
    // offered on a file.
    let paste_dest = match row {
        None => Some(None),
        Some(r) if r.is_folder => Some(Some(r.path.to_path_buf())),
        Some(_) => None,
    };
    let mut picked = None;

    if resp.secondary_clicked() {
        ui.data_mut(|d| d.remove::<(PathBuf, Runs, Runs)>(menu_runs_id()));
        if paste_dest.is_some() {
            let can_paste = clipboard::get_files().is_ok_and(|f| f.is_some());
            ui.data_mut(|d| d.insert_temp(menu_can_paste_id(), can_paste));
        }
    }

    resp.context_menu(|ui| {
        let mut item = |ui: &mut Ui, button: Button, item: MenuItem| {
            let resp = ui.add(button);
            if resp.clicked() {
                picked = Some(item);
            }
            resp
        };

        if let Some(RowFile {
            path,
            is_folder: false,
            tab_distro,
            ..
        }) = row
        {
            let file = || path.to_path_buf();
            // Bold whichever of View, Open and Run a double-click does.
            let label = |text: &str, default: bool| {
                let text = RichText::new(text);
                Button::new(if default {
                    text.family(ui::bold_family())
                } else {
                    text
                })
            };

            // The second is how it runs as a script (see [Runs::of_script]).
            let cached = ui
                .data(|d| d.get_temp::<(PathBuf, Runs, Runs)>(menu_runs_id()))
                .filter(|(p, ..)| p == path);
            let (runs, script) = match cached {
                Some((_, runs, script)) => (runs, script),
                None => {
                    let runs = Runs::of(path, tab_distro);
                    let script = Runs::of_script(path);
                    let entry = (file(), runs.clone(), script.clone());
                    ui.data_mut(|d| d.insert_temp(menu_runs_id(), entry));
                    (runs, script)
                }
            };
            let in_wsl = runs.wsl_default().is_some();

            // View is offered for any file, as plain text if its type is unknown.
            let viewable = viewer::can_view(path);
            // What a double-click does goes first: View, unless the file runs.
            let view_first = viewable && !in_wsl;
            // Open, or Run as a double-click does.
            let open = |ui: &mut Ui, item: &mut AddItem<'_>| match &runs {
                Runs::InWsl(distro) => {
                    let hover = format!("In {distro}");
                    item(
                        ui,
                        label("Run", true),
                        MenuItem::RunWsl(file(), distro.clone()),
                    )
                    .on_hover_text(hover);
                }
                Runs::WithWsl(distros) => {
                    for distro in distros {
                        let text = format!("Run with {distro}");
                        item(
                            ui,
                            label(&text, true),
                            MenuItem::RunWsl(file(), distro.clone()),
                        );
                    }
                }
                Runs::Native if !viewable => {
                    item(ui, label("Run", true), MenuItem::Open(file()));
                }
                Runs::Native | Runs::Not => {
                    item(ui, label("Open", !viewable), MenuItem::Open(file()))
                        .on_hover_text("With its default program");
                }
            };

            if !view_first {
                open(ui, &mut item);
            }
            item(ui, label("View", view_first), MenuItem::View(file()));

            // After View.
            match script {
                Runs::Native => {
                    let resp = item(ui, Button::new("Run"), MenuItem::RunScript(file(), None));
                    if cfg!(windows) {
                        resp.on_hover_text("In PowerShell");
                    }
                }
                Runs::InWsl(distro) => {
                    let hover = format!("In {distro}");
                    item(
                        ui,
                        Button::new("Run"),
                        MenuItem::RunScript(file(), Some(distro)),
                    )
                    .on_hover_text(hover);
                }
                Runs::WithWsl(distros) => {
                    for distro in distros {
                        let text = format!("Run with {distro}");
                        item(
                            ui,
                            Button::new(text),
                            MenuItem::RunScript(file(), Some(distro)),
                        );
                    }
                }
                Runs::Not => {}
            }

            if viewable {
                if !viewer::is_image(path) {
                    item(ui, Button::new("Edit"), MenuItem::Edit(file()));
                } else if cfg!(windows) {
                    item(ui, Button::new("Edit"), MenuItem::Edit(file())).on_hover_text("In Paint");
                }
            }
            if view_first {
                open(ui, &mut item);
            }
            if files::is_zip(path) {
                item(ui, Button::new("Extract"), MenuItem::Extract(file()))
                    .on_hover_text("Into a new folder beside it");
            }
            ui.separator();
        }

        if let Some(r) = row.filter(|r| r.global) {
            item(
                ui,
                Button::new("📁 Open folder"),
                MenuItem::OpenFolder(r.path.to_path_buf()),
            )
            .on_hover_text("Show it in Files");
            ui.separator();
        }

        if row.is_some() {
            item(
                ui,
                Button::new("✂ Cut").shortcut_text(keys(Key::X)),
                MenuItem::CutCopy(true),
            );
            item(
                ui,
                Button::new("🗐 Copy").shortcut_text(keys(Key::C)),
                MenuItem::CutCopy(false),
            );
        }
        if let Some(dest) = paste_dest {
            let can_paste = ui.data(|d| d.get_temp(menu_can_paste_id()).unwrap_or(false));
            ui.add_enabled_ui(can_paste, |ui| {
                item(
                    ui,
                    Button::new("📋 Paste").shortcut_text(keys(Key::V)),
                    MenuItem::Paste(dest),
                )
                .on_disabled_hover_text("No files on the clipboard");
            });
        }
        if let Some(r) = row.filter(|r| r.renamable) {
            item(
                ui,
                Button::new("Rename").shortcut_text(ui.ctx().format_shortcut(&RENAME)),
                MenuItem::Rename(r.path.to_path_buf()),
            );
        }
        if let Some(r) = row {
            let label = if r.bookmarks.contains(r.path, r.is_folder) {
                "Remove bookmark"
            } else {
                "Add bookmark"
            };
            let path = r.path.to_path_buf();
            let toggle = if r.is_folder {
                MenuItem::ToggleBookmark(path)
            } else {
                MenuItem::ToggleFileBookmark(path)
            };
            item(ui, Button::new(label), toggle);
        }
        if let Some(r) = row.filter(|r| r.is_folder) {
            item(
                ui,
                Button::new(r.listed.toggle_label(r.path)),
                MenuItem::ToggleSearch(r.path.to_path_buf()),
            )
            .on_hover_text("The Search panel's folders");
        }
        // The rest act on the cwd or the Files selection.
        if row.is_some_and(|r| r.global) {
            return;
        }
        ui.separator();

        item(
            ui,
            Button::new("+📁 New folder").shortcut_text(new_folder_keys),
            MenuItem::NewFolder,
        );
        item(ui, Button::new("+🗋 New file"), MenuItem::NewFile);
        if row.is_some() {
            ui.separator();
            item(ui, Button::new("Compress to ZIP"), MenuItem::Compress);
        }
    });

    picked
}

/// Open `item`'s file as [MenuItem::View], [MenuItem::Edit] or
/// [MenuItem::Open] says. Its dir moves to the top of Recent dirs, as for a
/// double-click.
pub(super) fn open_from_menu(state: &mut State, item: MenuItem) {
    let (MenuItem::View(path) | MenuItem::Edit(path) | MenuItem::Open(path)) = &item else {
        return;
    };
    if let Some(dir) = path.parent() {
        state.touch_recent_dir(dir);
    }

    match item {
        MenuItem::View(p) => state.file_viewers.open(p),
        #[cfg(windows)]
        MenuItem::Edit(p) if viewer::is_image(&p) => match files::open_in_paint(&p) {
            Ok(()) => state.touch_recent_file(&p),
            Err(e) => {
                let msg = format!("open: failed to open {} in Paint: {e}", p.display());
                state.push_out(msg, OutType::StdErr);
            }
        },
        MenuItem::Edit(p) => state.file_viewers.edit(p),
        MenuItem::Open(p) => match files::open_with_default_app(&p) {
            Ok(()) => state.touch_recent_file(&p),
            Err(e) => {
                let msg = format!("open: failed to open {}: {e}", p.display());
                state.push_out(msg, OutType::StdErr);
            }
        },
        _ => {}
    }
}

/// Do what a click, drag or drop on a Files row asked for.
pub(super) fn apply_row_action(state: &mut State, ui: &Ui, action: Option<RowAction>) {
    let Some(action) = action else {
        return;
    };
    match action {
        RowAction::List(a) => ui::apply_action(state, Some(a)),
        RowAction::Select(p) => state.select_file(&p),
        RowAction::Toggle(p) => state.toggle_file(&p),
        RowAction::Range(p, add) => state.select_range(&p, add),
        RowAction::RightClick(p) => {
            if !state.selection.paths.contains(&p) {
                state.select_file(&p);
            }
        }
        RowAction::Deselect => state.clear_file_selection(),
        RowAction::Menu(item) => {
            // The click on the menu, over the pane, took the keyboard from it.
            state.ui.files_active = true;
            match item {
                MenuItem::Extract(p) => state.extract_zip(p, ui.ctx()),
                MenuItem::NewFolder => state.start_create(true),
                MenuItem::NewFile => state.start_create(false),
                MenuItem::Compress => state.compress_selected(ui.ctx()),
                MenuItem::CutCopy(cut) => state.copy_selected(cut),
                MenuItem::Rename(p) => state.start_rename(&p, false),
                MenuItem::Paste(dest) => {
                    let dest = dest.unwrap_or_else(|| state.cwd().to_path_buf());
                    state.paste_files(dest, ui.ctx());
                }
                MenuItem::RunWsl(p, distro) => state.run_linux_program(&p, &distro),
                MenuItem::RunScript(p, distro) => state.run_script(&p, distro.as_deref()),
                MenuItem::OpenFolder(p) => state.show_in_files(&p),
                MenuItem::ToggleSearch(p) => {
                    let home = state.home.clone();
                    state.ui.search_panel.toggle_listed(&p, home.as_deref());
                }
                MenuItem::ToggleBookmark(p) => {
                    let msg = state.toggle_bookmark(p);
                    state.push_out(msg, OutType::StdOut);
                }
                MenuItem::ToggleFileBookmark(p) => {
                    let msg = state.toggle_file_bookmark(p);
                    state.push_out(msg, OutType::StdOut);
                }
                item => open_from_menu(state, item),
            }
            ui.ctx().request_repaint();
        }
        RowAction::Drag(p) => {
            let (path, extend_selection) = drag_start(ui, p);
            if let Some(files) = files_to_drag(state, &path, extend_selection) {
                DragAndDrop::set_payload(ui.ctx(), files);
            }
        }
        RowAction::Drop(d) => state.drop_files(&d.srcs, &d.dest, d.copy, ui.ctx()),
    }
}

/// The drag-and-drop payload while Files rows are dragged: their paths.
struct FileDrag(Vec<PathBuf>);

/// Start dragging `paths` as Files rows.
pub(super) fn set_drag_payload(ui: &Ui, paths: Vec<PathBuf>) {
    if !paths.is_empty() {
        DragAndDrop::set_payload(ui.ctx(), FileDrag(paths));
    }
}

/// For a [RowAction::Drag] of `path`: the row the drag began on, and
/// whether it extends the selection (Ctrl held).
pub(super) fn drag_start(ui: &Ui, path: PathBuf) -> (PathBuf, bool) {
    take_drag_press(ui).map_or_else(
        || (path, ui.input(|i| i.modifiers.command)),
        |press| (press.path, press.extend_selection),
    )
}

/// The file under the primary press, in case egui receives the first
/// movement and the release in the same pass and never starts a drag.
#[derive(Clone)]
struct FileDragPress {
    path: PathBuf,
    position: Pos2,
    extend_selection: bool,
}

fn file_drag_press_id() -> Id {
    Id::new("files_drag_press")
}

fn primary_pointer_event(ui: &Ui, pressed: bool) -> Option<(Pos2, Modifiers)> {
    ui.input(|i| {
        if !i.focused {
            return None;
        }
        i.events.iter().rev().find_map(|event| match event {
            Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed: is_press,
                modifiers,
            } if *is_press == pressed => Some((*pos, *modifiers)),
            _ => None,
        })
    })
}

pub(super) fn prepare_drag(ui: &Ui) {
    if ui.input(|i| {
        i.pointer.primary_pressed()
            || !i.focused
            || i.raw.events.iter().any(|event| {
                matches!(
                    event,
                    Event::Key {
                        key: Key::Escape,
                        pressed: true,
                        ..
                    }
                )
            })
    }) {
        ui.data_mut(|d| d.remove::<FileDragPress>(file_drag_press_id()));
    }
}

fn point_on_row(ui: &Ui, rect: Rect, pos: Pos2) -> bool {
    let layer = ui.layer_id();
    ui.is_enabled()
        && rect.intersect(ui.clip_rect()).contains(pos)
        && ui.ctx().layer_id_at(pos) == Some(layer)
        && ui.memory(|m| m.allows_interaction(layer))
}

fn remember_drag_press(ui: &Ui, resp: &Response, path: &Path) {
    if let Some((position, modifiers)) = primary_pointer_event(ui, true)
        && resp.enabled()
        && point_on_row(ui, resp.interact_rect, position)
    {
        ui.data_mut(|d| {
            d.insert_temp(
                file_drag_press_id(),
                FileDragPress {
                    path: path.to_path_buf(),
                    position,
                    extend_selection: modifiers.command,
                },
            );
        });
    }
}

fn take_drag_press(ui: &Ui) -> Option<FileDragPress> {
    ui.data_mut(|d| {
        let press = d.get_temp::<FileDragPress>(file_drag_press_id());
        d.remove::<FileDragPress>(file_drag_press_id());
        press
    })
}

fn files_to_drag(state: &mut State, path: &Path, extend_selection: bool) -> Option<FileDrag> {
    if !state.shown_files().contains(&path) {
        return None;
    }
    if !state.selection.paths.contains(path) {
        if extend_selection {
            state.toggle_file(path);
        } else {
            state.select_file(path);
        }
    }
    let paths = state.selected_paths();
    (!paths.is_empty()).then_some(FileDrag(paths))
}

/// Files rows let go of over a folder (see [drop_target]).
pub(super) struct FileDrop {
    srcs: Vec<PathBuf>,
    dest: PathBuf,
    /// Copy them there, rather than move them.
    copy: bool,
}

/// What dropping the rows being dragged would do where the pointer is, as
/// [drop_target] found this frame, for [drag_preview].
#[derive(Clone, Default)]
struct DropHover {
    /// The folder's name.
    name: String,
    /// `None` when the destination is one of the dragged paths or inside one.
    action: Option<DropAction>,
}

#[derive(Clone, Copy)]
enum DropAction {
    Copy,
    Move,
    Choose,
}

#[derive(Clone)]
struct PendingDrop {
    files: Arc<FileDrag>,
    dest: PathBuf,
    position: Pos2,
}

fn drop_hover_id() -> Id {
    Id::new("files_drop_hover")
}

/// Let `resp`, a folder row or a button that goes to `dest`, take Files rows
/// dropped on it: while they're held over it, it's outlined if they can go
/// there, and [drag_preview] says what letting go does. Returns the drop
/// once they're let go of. As in a file manager, they're moved there, or
/// copied when it's on another drive; Ctrl (Option on a Mac) copies anyway,
/// and Shift (Cmd) moves anyway.
pub(super) fn drop_target(ui: &Ui, resp: &Response, dest: &Path) -> Option<FileDrop> {
    let drag = DragAndDrop::payload::<FileDrag>(ui.ctx())?;
    let release = primary_pointer_event(ui, false);
    let over_target = match release {
        Some((pos, _)) => point_on_row(ui, resp.interact_rect, pos),
        None => resp.contains_pointer(),
    };
    if !over_target {
        return None;
    }
    let m = ui.input(|i| i.modifiers);
    let mac = ui.ctx().os() == egui::os::OperatingSystem::Mac;
    let (copy_key, move_key) = if mac {
        (m.alt, m.mac_cmd)
    } else {
        (m.ctrl, m.shift)
    };
    let copy = copy_key
        || (!move_key
            && drag
                .0
                .first()
                .is_some_and(|src| !files::same_volume(src, dest)));
    let action = if copy {
        DropAction::Copy
    } else {
        DropAction::Move
    };
    if !highlight_drop_target(ui, resp.rect, dest, &drag, action) {
        return None;
    }
    release?;
    let drag = DragAndDrop::take_payload::<FileDrag>(ui.ctx())?;
    Some(FileDrop {
        srcs: drag.0.clone(),
        dest: dest.to_path_buf(),
        copy,
    })
}

/// Highlight a file drop target if the dragged paths can go there.
fn highlight_drop_target(
    ui: &Ui,
    rect: Rect,
    dest: &Path,
    drag: &FileDrag,
    action: DropAction,
) -> bool {
    let ok = !drag.0.iter().any(|src| dest.starts_with(src));
    let name = dest.file_name().map_or_else(
        || dest.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );

    ui.data_mut(|d| {
        d.insert_temp(
            drop_hover_id(),
            DropHover {
                name,
                action: ok.then_some(action),
            },
        );
    });
    if !ok {
        return false;
    }

    let visuals = ui.visuals();
    let stroke = Stroke::new(2.0, visuals.widgets.active.fg_stroke.color);
    let radius = visuals.widgets.hovered.corner_radius;
    ui.painter()
        .rect_stroke(rect, radius, stroke, StrokeKind::Inside);

    true
}

fn drop_menu_id() -> Id {
    Id::new("files_drop_menu")
}

fn saved_dir_release_id() -> Id {
    Id::new("files_saved_dir_release")
}

/// Record the destination under the release event. The Files pane may be
/// laid out after this row, so resolve the source after drawing both panes.
pub(super) fn saved_dir_drop_target(ui: &Ui, rect: Rect, dest: &Path) {
    if let Some((position, _)) = primary_pointer_event(ui, false) {
        if point_on_row(ui, rect, position) {
            ui.data_mut(|d| d.insert_temp(saved_dir_release_id(), dest.to_path_buf()));
        }
    } else if let Some(drag) = DragAndDrop::payload::<FileDrag>(ui.ctx())
        && ui.rect_contains_pointer(rect)
    {
        highlight_drop_target(ui, rect, dest, &drag, DropAction::Choose);
    }
}

fn finish_saved_dir_drop(state: &mut State, ui: &Ui) {
    let Some((position, _)) = primary_pointer_event(ui, false) else {
        return;
    };
    let dest = ui.data_mut(|d| d.remove_temp::<PathBuf>(saved_dir_release_id()));
    let press = take_drag_press(ui);
    let Some(dest) = dest else {
        return;
    };
    let ctx = ui.ctx();
    let files = if DragAndDrop::has_payload_of_type::<FileDrag>(ctx) {
        DragAndDrop::take_payload::<FileDrag>(ctx)
    } else {
        let threshold = ctx.options(|o| o.input_options.max_click_dist);
        press
            .filter(|p| p.position.distance(position) > threshold)
            .and_then(|p| files_to_drag(state, &p.path, p.extend_selection))
            .map(Arc::new)
    };
    if let Some(files) = files
        && !files.0.iter().any(|src| dest.starts_with(src))
    {
        ui.data_mut(|d| {
            d.insert_temp(
                drop_menu_id(),
                PendingDrop {
                    files,
                    dest,
                    position,
                },
            );
        });
        Popup::open_id(ctx, drop_menu_id());
    }
}

pub(super) fn drop_menu(state: &mut State, ui: &Ui) {
    let id = drop_menu_id();
    let Some(drop) = ui.data(|d| d.get_temp::<PendingDrop>(id)) else {
        return;
    };
    let ctx = ui.ctx();
    let choice = Popup::new(id, ctx.clone(), drop.position, ui.layer_id())
        .open_memory(None)
        .kind(PopupKind::Menu)
        .layout(Layout::top_down_justified(Align::Min))
        .style(egui::menu::menu_style)
        .show(|ui| {
            let mut choice = None;
            for (label, copy) in [("Copy", Some(true)), ("Cut", Some(false)), ("Cancel", None)] {
                if ui.button(label).clicked() {
                    choice = copy;
                    ui.close();
                }
            }
            choice
        })
        .and_then(|r| r.inner);
    if !Popup::is_id_open(ctx, id) {
        ui.data_mut(|d| d.remove::<PendingDrop>(id));
        if let Some(copy) = choice {
            state.drop_files(&drop.files.0, &drop.dest, copy, ctx);
        }
    }
}

/// While Files rows are dragged: a note by the pointer of what letting go
/// of them would do there, and a cursor to match.
fn drag_preview(ui: &Ui) {
    let ctx = ui.ctx();
    // Taken every frame, so it's only ever this frame's.
    let hover = ctx.data_mut(|d| d.remove_temp::<DropHover>(drop_hover_id()));
    let Some(drag) = DragAndDrop::payload::<FileDrag>(ctx) else {
        return;
    };

    // Out of the window, where [drag_out] hands them to the OS.
    let Some(pos) = ctx
        .pointer_latest_pos()
        .filter(|p| ctx.viewport_rect().contains(*p))
    else {
        return;
    };

    let what = match drag.0.as_slice() {
        [one] => one.file_name().map_or_else(
            || one.display().to_string(),
            |n| n.to_string_lossy().into_owned(),
        ),
        many => format!("{} items", many.len()),
    };

    let text = match hover {
        Some(h) => {
            let (icon, text) = match h.action {
                Some(DropAction::Copy) => {
                    (egui::CursorIcon::Copy, format!("Copy {what} to {}", h.name))
                }
                Some(DropAction::Move) => (
                    egui::CursorIcon::Grabbing,
                    format!("Move {what} to {}", h.name),
                ),
                Some(DropAction::Choose) => (
                    egui::CursorIcon::Grabbing,
                    format!("Drop {what} on {}", h.name),
                ),
                None => (
                    egui::CursorIcon::NoDrop,
                    format!("Can't move {} into itself", h.name),
                ),
            };
            ctx.set_cursor_icon(icon);
            text
        }
        None => what,
    };

    Area::new(Id::new("files_drag_preview"))
        .order(egui::Order::Tooltip)
        .interactable(false)
        .fixed_pos(pos + egui::vec2(16.0, 16.0))
        .show(ctx, |ui| {
            Frame::popup(ui.style()).show(ui, |ui| {
                ui.label(text);
            });
        });
}

/// Hand Files rows dragged out of the window to the OS, so they can be
/// dropped on other programs (see `crate::drag_out`). That's the frame after
/// the pointer leaves with them, so the window, which doesn't repaint while
/// the OS has the drag on Windows, isn't left showing [drag_preview]'s note.
/// Should the pointer come back, the drag carries on here. On Linux the OS
/// has it on another thread, while this keeps drawing, and asks after it
/// each frame till it's over.
///
/// Once they're dropped elsewhere, the listing is read again: the program
/// they went to may have moved them away. Explorer finishes doing that after
/// the drop, which `crate::dir_watch` picks up.
fn drag_out(state: &mut State, ui: &Ui) {
    let ctx = ui.ctx();
    let drag = DragAndDrop::payload::<FileDrag>(ctx);
    if let Some(going) = &mut state.ui.files_drag_out {
        // egui drops the rows for Escape, the button still held: so does
        // the OS. (Let go of, it's the OS's to say whether they dropped.)
        if drag.is_none() && ctx.input(|i| i.pointer.primary_down()) {
            going.cancel();
        }
        let Some(end) = going.poll() else {
            if let Some(icon) = going.cursor() {
                ctx.set_cursor_icon(icon);
            }
            return;
        };
        state.ui.files_drag_out = None;
        drag_ended(state, ctx, end);
        return;
    }

    let pending_id = Id::new("files_drag_out_pending");
    let out = ctx.input(|i| {
        i.pointer.primary_down()
            && i.pointer
                .latest_pos()
                .is_none_or(|p| !i.viewport_rect().contains(p))
    });
    let (Some(window), Some(drag), true) = (state.main_window, drag, out) else {
        ctx.data_mut(|d| d.remove_temp::<bool>(pending_id));
        return;
    };
    if !ctx
        .data_mut(|d| d.remove_temp::<bool>(pending_id))
        .unwrap_or(false)
    {
        ctx.data_mut(|d| d.insert_temp(pending_id, true));
        ctx.request_repaint();
        return;
    }

    let mut going = drag_out::start(window, &drag.0, ctx);
    match going.poll() {
        Some(end) => drag_ended(state, ctx, end),
        None => state.ui.files_drag_out = Some(going),
    }
    ctx.request_repaint();
}

/// What's left to do once a drag handed to the OS is over (see
/// [drag_out()]).
fn drag_ended(state: &mut State, ctx: &egui::Context, end: Result<drag_out::Outcome, String>) {
    match end {
        Ok(drag_out::Outcome::Returned) => {}
        Ok(drag_out::Outcome::Ended { dropped }) => {
            DragAndDrop::clear_payload(ctx);
            if dropped {
                state.refresh_browser_files();
            }
        }
        Err(e) => {
            DragAndDrop::clear_payload(ctx);
            state.push_out(e, OutType::StdErr);
        }
    }
    ctx.request_repaint();
}

/// Scroll a list's `ui` (a [ScrollArea]'s contents) while Files rows are
/// dragged near its top or bottom edge, the faster the closer, so they can
/// be dropped on folders out of view.
pub(super) fn drag_autoscroll(ui: &Ui) {
    if !DragAndDrop::has_payload_of_type::<FileDrag>(ui.ctx()) {
        return;
    }

    let Some(pos) = ui.ctx().pointer_latest_pos() else {
        return;
    };

    let view = view_rect(ui);
    let edge = 1.5 * ui.text_style_height(&TextStyle::Monospace);
    if !view.x_range().contains(pos.x) {
        return;
    }

    // How far into the band along an edge (or past it) the pointer is.
    let depth = if (view.top() - edge..view.top() + edge).contains(&pos.y) {
        view.top() + edge - pos.y
    } else if (view.bottom() - edge..view.bottom() + edge).contains(&pos.y) {
        view.bottom() - edge - pos.y
    } else {
        return;
    };

    let dt = ui.input(|i| i.stable_dt).min(0.1);

    ui.scroll_with_delta(egui::vec2(0.0, 12.0 * depth * dt));
    ui.ctx().request_repaint();
}

/// The visible part of a vertical [ScrollArea]'s contents, `ui`. Its clip
/// rect alone spans the whole panel across, the tree included.
fn view_rect(ui: &Ui) -> Rect {
    ui.clip_rect().intersect(ui.max_rect())
}

/// Toggles the listing between compact rows and a grid of large icons.
fn view_toggle(ui: &mut Ui, view: &mut FilesView) {
    let (hover, other) = match view {
        FilesView::LargeIcons => (
            "Showing large icons. Click for a compact list.",
            FilesView::CompactText,
        ),
        FilesView::CompactText => (
            "Showing a compact list. Click for large icons.",
            FilesView::LargeIcons,
        ),
    };

    let icons = *view == FilesView::LargeIcons;
    if ui
        .add(Button::selectable(icons, "▦"))
        .on_hover_text(hover)
        .clicked()
    {
        *view = other;
    }
}

/// Shows or hides the tree left of the listing.
fn tree_toggle(ui: &mut Ui, shown: &mut bool) {
    let hover = if *shown {
        "Showing the folder tree. Click to hide it."
    } else {
        "Show a folder tree beside the listing."
    };

    if ui
        .add(Button::selectable(*shown, "🌲"))
        .on_hover_text(hover)
        .clicked()
    {
        *shown = !*shown;
    }
}

fn sort_buttons(new_sort: &mut Option<FileSort>, files_sort: FileSort, ui: &mut Ui) {
    // The listing's order. Clicking the current one reverses it.
    let current = files_sort;

    for key in SortKey::ALL {
        let on = current.key == key;
        let label = match (on, current.descending) {
            (true, false) => format!("{} ⬆", key.label()),
            (true, true) => format!("{} ⬇", key.label()),
            (false, _) => key.label().to_owned(),
        };

        let hover = if on {
            format!("{}. Click to reverse the order.", key.hover())
        } else {
            key.hover().to_owned()
        };

        if ui
            .add(Button::selectable(on, label))
            .on_hover_text(hover)
            .clicked()
        {
            let descending = if on {
                !current.descending
            } else {
                key.default_descending()
            };

            *new_sort = Some(FileSort { key, descending });
        }
    }
}

/// The rename of the entry at `path` in its row, if that's where it's
/// being renamed.
fn row_rename<'a>(rename: &'a mut Option<FileRename>, path: &Path) -> Option<&'a mut FileRename> {
    rename.as_mut().filter(|r| r.path == path && !r.in_details)
}

/// The edit box that stands in for a Files row while it's being renamed.
/// Returns `Some(true)` once editing ends with Enter or a click elsewhere,
/// and `Some(false)` if Escape cancelled it.
pub fn rename_box(ui: &mut Ui, r: &mut FileRename, is_folder: bool) -> Option<bool> {
    let icon = is_folder.then_some("📁");
    name_box(
        ui,
        rename_id(),
        icon,
        &mut r.name,
        &mut r.focused,
        !is_folder,
        "",
    )
}

/// [rename_box] without the icon: under an icon grid tile's, or in the
/// details pane.
pub(super) fn bare_rename_box(ui: &mut Ui, r: &mut FileRename, is_folder: bool) -> Option<bool> {
    name_box(
        ui,
        rename_id(),
        None,
        &mut r.name,
        &mut r.focused,
        !is_folder,
        "",
    )
}

/// Not derived from a `ui`'s id, so a rename survives its row moving
/// between the list's columns (e.g. when a refresh changes the row count),
/// or between views.
fn rename_id() -> Id {
    Id::new("file_rename")
}

/// The edit box above the Files listing where a new folder or file is
/// named (see [State::start_create]). Returns as [rename_box] does.
fn create_box(ui: &mut Ui, c: &mut FileCreate) -> Option<bool> {
    let (icon, hint) = if c.folder {
        ("📁", "New folder name")
    } else {
        ("🗋", "New file name, e.g. notes.txt")
    };
    let id = egui::Id::new("file_create");
    name_box(ui, id, Some(icon), &mut c.name, &mut c.focused, false, hint)
}

/// A one-line edit box for a Files entry's `name`, after its `icon`, that
/// takes focus the first frame it's drawn (as `focused` records) with the
/// name selected, or with `select_stem`, all but its extension. Returns as
/// [rename_box] does.
fn name_box(
    ui: &mut Ui,
    id: egui::Id,
    icon: Option<&str>,
    name: &mut String,
    focused: &mut bool,
    select_stem: bool,
    hint: &str,
) -> Option<bool> {
    ui.horizontal(|ui| {
        if let Some(icon) = icon {
            ui.label(RichText::new(icon).monospace());
        }
        let mut out = TextEdit::singleline(name)
            .id(id)
            .font(TextStyle::Monospace)
            .hint_text(hint)
            .desired_width(f32::INFINITY)
            .show(ui);

        if !*focused {
            // Like Explorer, select the name but not its extension, so typing
            // replaces just the name; a folder's whole name is selected.
            *focused = true;

            out.response.request_focus();

            let end = if select_stem {
                Path::new(name.as_str())
                    .file_stem()
                    .map_or(0, |s| s.to_string_lossy().chars().count())
            } else {
                name.chars().count()
            };

            out.state
                .cursor
                .set_char_range(Some(CCursorRange::two(CCursor::new(0), CCursor::new(end))));
            out.state.store(ui.ctx(), id);
        }
        out.response
            .lost_focus()
            .then(|| !ui.input(|i| i.key_pressed(Key::Escape)))
    })
    .inner
}

// Executable-file color in the file-browser column.
pub const COLOR_EXECUTABLE: Color32 = Color32::from_rgb(120, 220, 120);
/// The shortcut button for the dir already shown: bright green, darkened on
/// a light background so it stays readable.
const CURRENT_SHORTCUT_DARK: Color32 = Color32::from_rgb(60, 255, 60);
const CURRENT_SHORTCUT_LIGHT: Color32 = Color32::from_rgb(0, 160, 0);

/// `name` cut to at most `max` chars by replacing its middle with `…`, so the
/// start and the end (with any extension) still show.
fn truncate_middle(name: &str, max: usize) -> String {
    let chars: Vec<char> = name.chars().collect();
    if chars.len() <= max {
        return name.to_owned();
    }
    if max == 0 {
        return String::new();
    }

    let keep = max - 1;
    let tail = keep / 2;
    let head = keep - tail;

    chars[..head]
        .iter()
        .chain(&['…'])
        .chain(&chars[chars.len() - tail..])
        .collect()
}

#[cfg(test)]
mod tests {
    use egui::{Context, FullOutput, RawInput, Shape, vec2};

    use super::*;

    fn draw_panes(ctx: &Context, state: &mut State, events: Vec<Event>) -> FullOutput {
        let mut output = ctx.run_ui(
            RawInput {
                screen_rect: Some(Rect::from_min_size(Pos2::ZERO, vec2(1500.0, 900.0))),
                events,
                ..Default::default()
            },
            |ui| {
                prepare_drag(ui);
                ui::panes::draw(state, ui);
                handle_drag(state, ui);
                drop_menu(state, ui);
            },
        );
        output.textures_delta.clear();
        output
    }

    fn label_position(output: &FullOutput, label: &str) -> Pos2 {
        output
            .shapes
            .iter()
            .filter_map(|shape| match &shape.shape {
                Shape::Text(text) if text.galley.text() == label => {
                    Some(text.pos + text.galley.size() * 0.5)
                }
                _ => None,
            })
            .min_by(|a, b| a.y.total_cmp(&b.y))
            .unwrap_or_else(|| panic!("Could not find {label:?}"))
    }

    fn primary_button(pos: Pos2, pressed: bool) -> Event {
        Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        }
    }

    #[test]
    fn saved_dir_drops_use_the_whole_row_and_the_release_event() {
        // The full application state needs more stack than a test thread's default.
        std::thread::Builder::new()
            .stack_size(16 * 1024 * 1024)
            .spawn(|| {
                let root = Path::new(env!("CARGO_MANIFEST_DIR"));
                let source = root.join("resources");
                let bookmark = root.join("src");
                let recent = root.join("target");
                let mut state = State::default();
                state.state_path = std::env::temp_dir()
                    .join(format!("peregrine-drop-test-{}.ss", std::process::id()));
                state.cwd[0] = source.clone();
                state.refresh_browser_files();
                state.dir_bookmarks = vec![bookmark.clone()];
                state.recent_dirs = vec![shell::RecentPath {
                    path: recent.clone(),
                    dt: jiff::Timestamp::now(),
                }];
                state.refresh_bookmarks_filter();
                state.refresh_recent_dirs_filter();

                for (name, dir, quick_drag) in
                    [("0: src", bookmark, true), ("0: target", recent, false)]
                {
                    let ctx = Context::default();
                    ui::install_fonts(&ctx);
                    let output = draw_panes(&ctx, &mut state, vec![]);
                    let from = label_position(&output, "icon.png");
                    // Drop in the blank part of the row, to the right of the buttons.
                    let to = label_position(&output, name) + vec2(100.0, 0.0);
                    let mut events = vec![Event::PointerMoved(from), primary_button(from, true)];
                    if !quick_drag {
                        draw_panes(&ctx, &mut state, std::mem::take(&mut events));
                        draw_panes(
                            &ctx,
                            &mut state,
                            vec![Event::PointerMoved(from + vec2(12.0, 0.0))],
                        );
                        assert!(DragAndDrop::has_payload_of_type::<FileDrag>(&ctx));
                    }
                    events.extend([
                        Event::PointerMoved(to),
                        primary_button(to, false),
                        Event::PointerMoved(egui::pos2(600.0, 450.0)),
                    ]);
                    draw_panes(&ctx, &mut state, events);
                    let drop = ctx
                        .data(|d| d.get_temp::<PendingDrop>(drop_menu_id()))
                        .unwrap_or_else(|| {
                            panic!("Drop from {from:?} to {name} at {to:?} did not open the menu")
                        });
                    assert!(Popup::is_id_open(&ctx, drop_menu_id()));
                    assert_eq!(drop.dest, dir);
                    assert_eq!(drop.position, to);
                    assert_eq!(drop.files.0, [source.join("icon.png")]);
                    assert_eq!(state.cwd(), source);
                    assert!(state.paste.is_none());
                    let output = draw_panes(&ctx, &mut state, vec![]);
                    for label in ["Copy", "Cut", "Cancel"] {
                        label_position(&output, label);
                    }
                }
            })
            .unwrap()
            .join()
            .unwrap();
    }
}
