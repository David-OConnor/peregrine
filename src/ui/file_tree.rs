//! The Files panel's tree: its folders and files, left of the listing.

use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
};

use egui::{
    Align, Frame, Layout, Margin, Panel, Rect, ScrollArea, Sense, Ui, Vec2,
    collapsing_header::paint_default_icon, vec2,
};
use shell::{BrowserFile, read_browser_files};

use crate::{
    render_with_tilde,
    state::{State, listing_shows},
    ui::{
        ListAction,
        file_browser::{self, EntryLook, RowAction, RowMeasure},
        tree::{self, TreeRow},
    },
};

const DEFAULT_WIDTH: f32 = 220.;
/// Dragging its edge narrower than this hides it.
const MIN_WIDTH: f32 = 80.;
/// The most of the Files panel's width it takes.
const MAX_SHARE: f32 = 0.7;
/// Each level's indent, as a share of egui's.
const INDENT_SHARE: f32 = 0.5;

/// What the tree shows, and has read.
#[derive(Default)]
pub struct FileTree {
    /// The dir at the top. See [root_for].
    root: PathBuf,
    /// The folders open.
    expanded: HashSet<PathBuf>,
    /// Each open folder's entries, as the listing would show them. Read when
    /// first shown.
    entries: HashMap<PathBuf, Vec<BrowserFile>>,
    /// The cwd last revealed: the folders down to it opened, and its row
    /// scrolled to.
    revealed: PathBuf,
    /// Its row is still to be scrolled to.
    reveal_pending: bool,
    /// The scroll offset last frame.
    scroll: f32,
    /// A row's height, as last drawn.
    row_height: f32,
}

impl FileTree {
    /// Forget the entries read, so they're read again: they may have changed.
    pub fn invalidate(&mut self) {
        self.entries.clear();
    }

    fn toggle(&mut self, dir: PathBuf) {
        if !self.expanded.remove(&dir) {
            self.expanded.insert(dir);
        }
    }

    /// Follow a cwd change made outside the tree: pick the root for `cwd`,
    /// open the folders down to it, and scroll to it.
    fn reveal(&mut self, cwd: &Path, project_root: Option<&Path>, home: Option<&Path>) {
        if self.revealed == cwd {
            return;
        }

        let root = root_for(cwd, project_root, home);
        if root != self.root {
            self.expanded.insert(root.clone());
            self.root = root;
        }

        for dir in cwd.ancestors().skip(1) {
            if !dir.starts_with(&self.root) {
                break;
            }
            self.expanded.insert(dir.to_path_buf());
        }

        self.revealed = cwd.to_path_buf();
        self.reveal_pending = true;
    }

    /// Read the entries of `dir` and the open folders under it, where not
    /// read yet. `attr` and `dot` are the listing's filters (see
    /// [listing_shows]).
    fn load(&mut self, dir: &Path, attr: bool, dot: bool) {
        if !self.entries.contains_key(dir) {
            let mut files = read_browser_files(dir);
            files.retain(|f| listing_shows(f, attr, dot));
            self.entries.insert(dir.to_path_buf(), files);
        }

        let open: Vec<PathBuf> = self.entries[dir]
            .iter()
            .filter(|f| f.is_folder && self.expanded.contains(&f.path))
            .map(|f| f.path.clone())
            .collect();

        for d in open {
            self.load(&d, attr, dot);
        }
    }
}

/// The tree's root for `cwd`: its project's, or else home if it's under it,
/// or else its drive or file system root.
fn root_for(cwd: &Path, project_root: Option<&Path>, home: Option<&Path>) -> PathBuf {
    project_root
        .filter(|r| cwd.starts_with(r))
        .or(home.filter(|h| cwd.starts_with(h)))
        .or(cwd.ancestors().last())
        .unwrap_or(cwd)
        .to_path_buf()
}

/// What a click on the tree asks for.
enum TreeAction {
    /// Open or close the folder.
    Toggle(PathBuf),
    Row(RowAction),
    /// Go to the folder. Unlike other ways there, the tree stays as it is.
    Go(PathBuf),
    /// Go to the file's folder, if not there already, and select it as the
    /// listing's click does.
    Reveal(PathBuf, RowAction),
}

/// The tree, as a resizable panel left of the rest of `ui`, while
/// [crate::state::StateUi::files_tree] is set. Dragging its edge narrow
/// hides it.
pub(super) fn draw(state: &mut State, ui: &mut Ui) {
    let mut shown = state.ui.files_tree;
    let max = (ui.available_width() * MAX_SHARE).max(MIN_WIDTH);
    let frame = Frame::new().inner_margin(Margin {
        right: 4,
        ..Margin::ZERO
    });

    Panel::left("file_tree_panel")
        .resizable(true)
        .default_size(DEFAULT_WIDTH)
        .min_size(MIN_WIDTH)
        .max_size(max)
        .drag_to_open(false)
        .frame(frame)
        .show_collapsible(ui, &mut shown, |ui| contents(state, ui));

    state.ui.files_tree = shown;
}

/// The tree's rows, from its root down through the open folders. Folders
/// open and close with their ▶, or a double-click. A click on a folder goes
/// there, and a middle click opens it in a new tab. A click on a file shows
/// it in the listing, and a double-click opens it. Rows dragged from the
/// listing can be dropped on a folder. The cwd and selected entries are
/// highlighted.
fn contents(state: &mut State, ui: &mut Ui) {
    let cwd = state.cwd().to_path_buf();
    let home = state.home.clone();
    let (attr, dot) = (state.ui.show_hidden_attr, state.ui.show_dotfiles);

    let t = &mut state.ui.file_tree;
    t.reveal(&cwd, state.project_root.as_deref(), home.as_deref());

    let root = t.root.clone();
    if t.expanded.contains(&root) {
        t.load(&root, attr, dot);
    }

    let root_file = BrowserFile {
        disp_name: render_with_tilde(&root, home.as_deref()),
        path: root,
        is_folder: true,
        is_executable: false,
        hidden_attr: false,
    };

    let t = &state.ui.file_tree;
    let rows = tree::flatten(&[&root_file], |f| {
        if !f.is_folder || !t.expanded.contains(&f.path) {
            return Vec::new();
        }
        t.entries
            .get(&f.path)
            .map(|e| e.iter().collect())
            .unwrap_or_default()
    });

    // Rows butt up against each other, as the listing's.
    ui.spacing_mut().item_spacing.y = 0.;
    ui.spacing_mut().indent *= INDENT_SHARE;
    let row_h = t.row_height.max(ui.spacing().interact_size.y);

    let mut scroll = ScrollArea::vertical()
        .id_salt("file_tree_scroll")
        .auto_shrink([false, false]);

    // Scroll the cwd into view, if it's out of it.
    let reveal_at = t
        .reveal_pending
        .then(|| rows.iter().position(|r| r.item.path == cwd))
        .flatten();
    if let Some(n) = reveal_at {
        let top = n as f32 * row_h;
        let view = ui.available_height();
        if top < t.scroll || top + row_h > t.scroll + view {
            scroll = scroll.vertical_scroll_offset((top - (view - row_h) / 2.).max(0.));
        }
    }

    let cut = state.ui.clipboard.sys.cut_paths();
    let dark = ui.visuals().dark_mode;
    let look = |f: &BrowserFile| {
        let is_selected = f.path == cwd || state.selection.paths.contains(&f.path);
        let cut = cut.contains(&f.path);
        EntryLook::new(
            f,
            is_selected,
            cut,
            &state.dir_bookmarks,
            home.as_deref(),
            dark,
        )
    };
    let measure = RowMeasure::new(ui);
    let mut action = None;
    let mut tallest: f32 = 0.;

    let out = scroll.show_rows(ui, row_h, rows.len(), |ui, range| {
        file_browser::drag_autoscroll(ui);

        for row in &rows[range] {
            let open = t.expanded.contains(&row.item.path);
            let (h, a) = tree_row(ui, row, row_h, open, &look(row.item), &measure, &cwd);
            tallest = tallest.max(h);
            if a.is_some() {
                action = a;
            }
        }
    });

    let t = &mut state.ui.file_tree;
    t.scroll = out.state.offset.y;
    t.reveal_pending = false;
    if tallest > row_h {
        t.row_height = tallest;
        ui.ctx().request_repaint();
    }

    match action {
        Some(TreeAction::Toggle(dir)) => t.toggle(dir),
        Some(TreeAction::Row(a)) => file_browser::apply_row_action(state, ui, Some(a)),
        Some(TreeAction::Go(dir)) => {
            t.revealed = dir.clone();
            state.change_dir(dir);
        }
        Some(TreeAction::Reveal(path, select)) => {
            if let Some(dir) = path.parent().filter(|d| *d != cwd) {
                t.revealed = dir.to_path_buf();
                state.change_dir(dir.to_path_buf());
                state.select_file(&path);
            } else {
                file_browser::apply_row_action(state, ui, Some(select));
            }
        }
        None => {}
    }
}

/// Draw `row`, at least `row_h` tall, `open` if a folder that is. Returns its
/// height, and what it was clicked for.
fn tree_row(
    ui: &mut Ui,
    row: &TreeRow<&BrowserFile>,
    row_h: f32,
    open: bool,
    look: &EntryLook,
    measure: &RowMeasure,
    cwd: &Path,
) -> (f32, Option<TreeAction>) {
    let f = row.item;
    let indent = ui.spacing().indent;
    let left = ui.cursor().min.x;
    let size = vec2(ui.available_width(), row_h);
    let layout = Layout::left_to_right(Align::Center).with_main_align(Align::Min);

    // By path, so a row keeps its widgets' ids as the rows above it scroll
    // out of view.
    let drawn = ui.push_id(&f.path, |ui| {
        ui.allocate_ui_with_layout(size, layout, |ui| {
            ui.spacing_mut().item_spacing.x = 0.;
            ui.add_space(row.lines.len() as f32 * indent);

            // A folder's ▶ / ▼. A file leaves the space, so names line up.
            let sense = if f.is_folder {
                Sense::click()
            } else {
                Sense::hover()
            };
            let (slot, toggle) = ui.allocate_exact_size(vec2(indent, row_h), sense);
            let resp = file_browser::entry_row(ui, measure, f, &f.disp_name, look, usize::MAX);

            (slot, toggle, resp)
        })
    });
    let (slot, toggle, resp) = drawn.inner.inner;
    let rect = drawn.inner.response.rect;

    let mut end = slot.right();
    if f.is_folder {
        let mut icon = toggle.clone();
        let size = ui.spacing().icon_width.min(indent);
        icon.rect = Rect::from_center_size(slot.center(), Vec2::splat(size));
        paint_default_icon(ui, if open { 1. } else { 0. }, &icon);
        // As `paint_default_icon` sizes the arrow.
        end = slot.center().x - 0.375 * size - 1.;
    }
    tree::paint_lines(ui, &row.lines, left, end, rect.y_range(), 0.);

    let path = f.path.clone();
    let action = if f.is_folder {
        if let Some(d) = file_browser::drop_target(ui, &resp, &f.path) {
            Some(TreeAction::Row(RowAction::Drop(d)))
        } else if toggle.clicked() || resp.double_clicked() {
            Some(TreeAction::Toggle(path))
        } else if resp.middle_clicked() {
            Some(TreeAction::Row(RowAction::List(ListAction::NewTabDir(
                path,
            ))))
        } else if resp.clicked() && f.path != cwd {
            Some(TreeAction::Go(path))
        } else {
            None
        }
    } else if resp.double_clicked() {
        Some(TreeAction::Row(RowAction::List(ListAction::OpenFile(path))))
    } else if resp.clicked() {
        let m = ui.input(|i| i.modifiers);
        let select = if m.shift {
            RowAction::Range(path.clone(), m.command)
        } else if m.command {
            RowAction::Toggle(path.clone())
        } else {
            RowAction::Select(path.clone())
        };
        Some(TreeAction::Reveal(path, select))
    } else {
        None
    };

    (rect.height(), action)
}
