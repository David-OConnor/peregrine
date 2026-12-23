//! The Search panel: Deep search across a chosen set of dirs, rather than
//! the Files panel's cwd.

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
};

use eframe::emath::Align;
use egui::{Button, CollapsingHeader, Id, Key, Layout, RichText, TextEdit, Ui};
use serde::{Deserialize, Serialize};

use super::{
    file_browser::{self, MenuItem, RowAction},
    line_edit,
    panes::Pane,
    search::{self, DeepSearchInput},
};
use crate::{
    deep_search::{self, DeepSearch},
    files,
    state::{Bookmarks, State},
};

pub(super) const COL_WIDTH: f32 = 340.;

/// A dir the Search panel can search, under it and its subdirs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SearchDir {
    /// As typed or picked; `~` stands for the home dir.
    pub path: String,
    /// Searched; unchecked ones stay listed for later.
    pub on: bool,
}

pub struct Panel {
    pub query: String,
    /// When `query` was last edited, until its search starts.
    edited: Option<f64>,
    pub opts: deep_search::Options,
    /// Built-in presets that are on, and the user's own folders, on or off.
    pub dirs: Vec<SearchDir>,
    /// The Add folder box, while open.
    new_dir: Option<String>,
    /// The checked dirs changed outside the panel; search again.
    dirty: bool,
    /// Focus the search box once a frame passes without a click, which would
    /// take the focus back.
    focus_pending: bool,
    /// Why the last search left dirs out, or couldn't run, or why a folder
    /// couldn't be added.
    notice: Option<String>,
    search: Option<DeepSearch>,
    /// Hits selected, as in the Files panel; see [file_browser::row_action].
    selected: HashSet<PathBuf>,
    /// Where Shift+click selects from.
    anchor: Option<PathBuf>,
    /// Preset buttons besides `~`, as (label, path, hover); read once, as
    /// listing drives can be slow.
    presets: Option<Vec<(String, String, String)>>,
}

impl Default for Panel {
    fn default() -> Self {
        Self {
            query: String::new(),
            edited: None,
            opts: Default::default(),
            dirs: vec![SearchDir {
                path: "~".to_owned(),
                on: true,
            }],
            new_dir: None,
            dirty: false,
            focus_pending: false,
            notice: None,
            search: None,
            selected: HashSet::new(),
            anchor: None,
            presets: None,
        }
    }
}

impl Panel {
    /// Start a search for `query` in the checked dirs, replacing any earlier
    /// one; an empty query just ends it.
    fn start(&mut self, home: Option<&Path>, ctx: &egui::Context) {
        self.edited = None;
        self.notice = None;
        self.search = None;
        self.clear_selection();

        if self.query.is_empty() {
            return;
        }

        let mut missing = Vec::new();
        let mut roots: Vec<PathBuf> = Vec::new();
        for d in self.dirs.iter().filter(|d| d.on) {
            match resolve(&d.path, home).filter(|p| p.is_dir()) {
                Some(p) => roots.push(p),
                None => missing.push(d.path.as_str()),
            }
        }
        if !missing.is_empty() {
            self.notice = Some(format!("Not found: {}", missing.join(", ")));
        }

        // A dir inside another checked one would be searched twice.
        roots.sort_by_key(|p| p.components().count());
        let mut kept: Vec<PathBuf> = Vec::new();
        for root in roots {
            if !kept.iter().any(|k| root.starts_with(k)) {
                kept.push(root);
            }
        }

        if kept.is_empty() {
            if self.notice.is_none() {
                self.notice = Some("Select a folder above to search in.".to_owned());
            }
            return;
        }

        self.search = Some(DeepSearch::start(kept, &self.query, self.opts, ctx.clone()));
    }

    /// The index in `dirs` of the one naming `path`.
    fn find_dir(&self, path: &str, home: Option<&Path>) -> Option<usize> {
        let key = dir_key(path, home)?;
        self.dirs
            .iter()
            .position(|d| dir_key(&d.path, home).as_ref() == Some(&key))
    }

    /// Add `path`, checked, or check it if it's listed already. Returns
    /// whether the checked dirs changed.
    fn add_dir(&mut self, path: &str, home: Option<&Path>) -> bool {
        let path = path.trim();
        if path.is_empty() {
            return false;
        }
        if !resolve(path, home).is_some_and(|p| p.is_dir()) {
            self.notice = Some(format!("No such folder: {path}"));
            return false;
        }

        self.notice = None;
        match self.find_dir(path, home) {
            Some(i) => !std::mem::replace(&mut self.dirs[i].on, true),
            None => {
                self.dirs.push(SearchDir {
                    path: normalize(path),
                    on: true,
                });
                true
            }
        }
    }

    /// Focus the search box, as the pane opens.
    pub fn request_focus(&mut self) {
        self.focus_pending = true;
    }

    /// The listed dirs, for the Files menu's Add to search / Rm from search.
    pub fn listed(&self, home: Option<&Path>) -> Listed {
        Listed(
            self.dirs
                .iter()
                .filter_map(|d| dir_key(&d.path, home))
                .collect(),
        )
    }

    /// Add `path` to the listed dirs, checked, or remove it if listed.
    pub fn toggle_listed(&mut self, path: &Path, home: Option<&Path>) {
        let path = tilde_path(path, home);

        match self.find_dir(&path, home) {
            Some(i) => self.dirty |= self.dirs.remove(i).on,
            None => self.dirty |= self.add_dir(&path, home),
        }
    }

    fn clear_selection(&mut self) {
        self.selected.clear();
        self.anchor = None;
    }

    fn select(&mut self, path: PathBuf) {
        self.selected = HashSet::from([path.clone()]);
        self.anchor = Some(path);
    }

    fn toggle(&mut self, path: PathBuf) {
        if !self.selected.remove(&path) {
            self.selected.insert(path.clone());
        }
        self.anchor = Some(path);
    }

    /// Select the hits from the anchor to `path`, adding to the selection
    /// if `add`.
    fn select_range(&mut self, path: PathBuf, add: bool) {
        let Some(search) = &self.search else {
            return;
        };
        let index = |p: &Path| search.hits.iter().position(|h| h.path == p);
        let Some(to) = index(&path) else {
            return;
        };

        let from = self.anchor.as_deref().and_then(index).unwrap_or(to);
        let range: Vec<PathBuf> = search.hits[from.min(to)..=from.max(to)]
            .iter()
            .map(|h| h.path.clone())
            .collect();
        if !add {
            self.selected.clear();
        }
        if from == to {
            self.anchor = Some(path);
        }
        self.selected.extend(range);
    }

    /// The selected hits, in the order they're shown.
    fn selected_paths(&self) -> Vec<PathBuf> {
        let Some(search) = &self.search else {
            return Vec::new();
        };

        search
            .hits
            .iter()
            .filter(|h| self.selected.contains(&h.path))
            .map(|h| h.path.clone())
            .collect()
    }
}

/// The Search panel's listed dirs, by [dir_key].
pub struct Listed(Vec<String>);

impl Listed {
    pub fn contains(&self, path: &Path) -> bool {
        dir_key(&path.to_string_lossy(), None).is_some_and(|k| self.0.contains(&k))
    }

    /// A folder's right-click item that adds it, or removes it.
    pub fn toggle_label(&self, path: &Path) -> &'static str {
        if self.contains(path) {
            "Rm from search"
        } else {
            "Add to search"
        }
    }
}

/// `path` as listed: under `home`, starting `~`.
fn tilde_path(path: &Path, home: Option<&Path>) -> String {
    match home.and_then(|h| path.strip_prefix(h).ok()) {
        Some(rest) if rest.as_os_str().is_empty() => "~".to_owned(),
        Some(rest) => normalize(&format!("~/{}", rest.to_string_lossy())),
        None => normalize(&path.to_string_lossy()),
    }
}

/// `path` as a dir: `~` expanded to `home`.
fn resolve(path: &str, home: Option<&Path>) -> Option<PathBuf> {
    if path == "~" {
        return home.map(Path::to_path_buf);
    }
    if let Some(rest) = path.strip_prefix("~/").or_else(|| path.strip_prefix("~\\")) {
        return home.map(|h| h.join(rest));
    }

    Some(PathBuf::from(path))
}

/// What two spellings of a dir share, to tell they're the same one: `C:/`
/// and `C:\`, say, or on Windows, `c:/`.
fn dir_key(path: &str, home: Option<&Path>) -> Option<String> {
    let p: PathBuf = resolve(path, home)?.components().collect();
    let s = p.to_string_lossy().into_owned();

    Some(if cfg!(windows) { s.to_lowercase() } else { s })
}

/// `path` as listed: forward slashes on Windows, as the rest of the app
/// shows paths after `~`.
fn normalize(path: &str) -> String {
    if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.to_owned()
    }
}

/// The preset buttons besides `~`: the drives (or `/`), and where
/// programs are installed.
fn read_presets() -> Vec<(String, String, String)> {
    let mut presets = Vec::new();

    #[cfg(windows)]
    for d in files::drives() {
        let path = normalize(&d.root.to_string_lossy());
        presets.push((path.clone(), path, d.name));
    }
    #[cfg(not(windows))]
    presets.push(("/".to_owned(), "/".to_owned(), "Filesystem root".to_owned()));

    let programs = files::programs();
    if let Some(dir) = programs.dir {
        let path = normalize(&dir.to_string_lossy());
        presets.push((programs.hover.to_owned(), path.clone(), path));
    }

    presets
}

fn search_box_id() -> Id {
    Id::new("global_search")
}

pub(super) fn draw(state: &mut State, ui: &mut Ui) {
    super::panel_header(ui, Pane::Search.title(), &mut state.ui.panel_vis.search);
    if !state.ui.panel_vis.search {
        return;
    }

    let home = state.home.clone();
    let home = home.as_deref();
    let cwd = state.cwd().to_path_buf();
    let tab_distro = state.here().map(|h| h.distro);
    let panel = &mut state.ui.search_panel;

    if panel.focus_pending && !ui.input(|i| i.pointer.any_click()) {
        panel.focus_pending = false;
        state.ui.focus_input = false;
        line_edit::select_all(ui.ctx(), search_box_id(), &panel.query);
        ui.memory_mut(|m| m.request_focus(search_box_id()));
    }

    let input = DeepSearchInput {
        query: &mut panel.query,
        edited: &mut panel.edited,
        opts: &mut panel.opts,
    };
    let mut run = search::deep_search_input(ui, input, search_box_id(), true);
    run |= dirs_section(panel, home, &cwd, ui);
    run |= std::mem::take(&mut panel.dirty);

    if run {
        panel.start(home, ui.ctx());
    }
    if let Some(s) = &mut panel.search {
        s.poll();
    }

    if let Some(notice) = &panel.notice {
        ui.label(RichText::new(notice).color(ui.visuals().warn_fg_color));
    }
    ui.separator();

    let Some(search) = &panel.search else {
        if panel.notice.is_none() {
            ui.label(
                RichText::new("Type above to search the checked folders.")
                    .italics()
                    .weak(),
            );
        }
        return;
    };

    let listed = panel.listed(home);
    let action = search::deep_search_results(
        search,
        "",
        &panel.selected,
        &listed,
        Bookmarks {
            dirs: &state.dir_bookmarks,
            files: &state.file_bookmarks,
        },
        home,
        tab_distro.as_deref(),
        true,
        ui,
    );
    apply_row_action(state, ui, action);
}

/// Toggles for the dirs to search: built-in presets, then the user's own
/// (right-click one to remove it). Current dir and `+` add one. Returns
/// whether the checked dirs changed.
fn dirs_section(panel: &mut Panel, home: Option<&Path>, cwd: &Path, ui: &mut Ui) -> bool {
    let checked: Vec<&str> = panel
        .dirs
        .iter()
        .filter(|d| d.on)
        .map(|d| d.path.as_str())
        .collect();
    let summary = if checked.is_empty() {
        "none".to_owned()
    } else {
        checked.join(", ")
    };
    let home_preset = ("~".to_owned(), "~".to_owned(), "Home directory".to_owned());
    let builtins: Vec<_> = std::iter::once(home_preset)
        .chain(panel.presets.get_or_insert_with(read_presets).clone())
        .collect();
    let builtin_keys: Vec<String> = builtins
        .iter()
        .filter_map(|(_, path, _)| dir_key(path, home))
        .collect();
    let mut changed = false;

    CollapsingHeader::new(format!("In: {summary}"))
        .id_salt("global_search_dirs")
        .default_open(true)
        .show(ui, |ui| {
            let mut opened = false;

            ui.horizontal_wrapped(|ui| {
                for (label, path, hover) in &builtins {
                    let i = panel.find_dir(path, home);
                    let on = i.is_some_and(|i| panel.dirs[i].on);
                    let resp = ui.add(Button::selectable(on, label)).on_hover_text(hover);
                    if !resp.clicked() {
                        continue;
                    }

                    match i {
                        Some(i) if on => {
                            panel.dirs.remove(i);
                        }
                        Some(i) => panel.dirs[i].on = true,
                        None => panel.dirs.push(SearchDir {
                            path: path.clone(),
                            on: true,
                        }),
                    }
                    changed = true;
                }

                let mut remove = None;
                for (i, d) in panel.dirs.iter_mut().enumerate() {
                    let builtin = dir_key(&d.path, home).is_some_and(|k| builtin_keys.contains(&k));
                    if builtin {
                        continue;
                    }

                    let resp = ui
                        .add(Button::selectable(d.on, &d.path))
                        .on_hover_text("Right-click to remove");
                    if resp.clicked() {
                        d.on = !d.on;
                        changed = true;
                    }
                    resp.context_menu(|ui| {
                        if ui.button("Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                }
                if let Some(i) = remove {
                    changed |= panel.dirs.remove(i).on;
                }

                let here = tilde_path(cwd, home);
                if ui
                    .button("Current dir")
                    .on_hover_text(format!("Add {here}"))
                    .clicked()
                {
                    changed |= panel.add_dir(&here, home);
                }

                let adding = panel.new_dir.is_some();
                if ui
                    .add(Button::selectable(adding, "+"))
                    .on_hover_text("Add a folder")
                    .clicked()
                {
                    panel.new_dir = (!adding).then(String::new);
                    opened = !adding;
                }
            });

            let Some(new_dir) = &mut panel.new_dir else {
                return;
            };

            let mut add = false;
            let mut close = false;
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                add = ui.button("Add").clicked();
                let resp = ui.add(
                    TextEdit::singleline(new_dir)
                        .hint_text("Folder, e.g. ~/code")
                        .desired_width(f32::INFINITY),
                );
                if opened {
                    resp.request_focus();
                }

                let (enter, escape) =
                    ui.input(|i| (i.key_pressed(Key::Enter), i.key_pressed(Key::Escape)));
                add |= resp.lost_focus() && enter;
                close = resp.lost_focus() && escape;
            });

            if add {
                let path = new_dir.clone();
                changed |= panel.add_dir(&path, home);
                close = path.trim().is_empty() || panel.notice.is_none();
            }
            if close {
                panel.new_dir = None;
            }
        });

    changed
}

/// Do what a click, drag or drop on a hit asked for. Selection is the
/// panel's own; the rest is as in the Files panel.
fn apply_row_action(state: &mut State, ui: &Ui, action: Option<RowAction>) {
    let Some(action) = action else {
        return;
    };

    let panel = &mut state.ui.search_panel;
    match action {
        RowAction::Select(p) => panel.select(p),
        RowAction::Toggle(p) => panel.toggle(p),
        RowAction::Range(p, add) => panel.select_range(p, add),
        RowAction::RightClick(p) => {
            if !panel.selected.contains(&p) {
                panel.select(p);
            }
        }
        RowAction::Deselect => panel.clear_selection(),
        RowAction::Drag(p) => {
            let (path, extend_selection) = file_browser::drag_start(ui, p);
            if !panel.selected.contains(&path) {
                if extend_selection {
                    panel.toggle(path);
                } else {
                    panel.select(path);
                }
            }
            file_browser::set_drag_payload(ui, panel.selected_paths());
        }
        RowAction::Menu(MenuItem::CutCopy(cut)) => {
            let paths = panel.selected_paths();
            state.copy_paths(paths, cut);
        }
        action => file_browser::apply_row_action(state, ui, Some(action)),
    }
}
