//! This module contains code related to the "Bookmarks" and "Recent dirs" panels. It includes
//! code used by one or the other, and shared between them.

use std::{
    cmp::Reverse,
    path::{Path, PathBuf},
};

use eframe::epaint::{Color32, FontId, text::LayoutJob};
use egui::{
    Align2, Atom, AtomExt, Button, CornerRadius, CursorIcon, Modal, PointerButton, Pos2, Rangef,
    Rect, RichText, ScrollArea, Sense, Stroke, TextFormat, TextStyle, Ui,
};
use serde::{Deserialize, Serialize};
use shell::DirList;

use crate::{
    OutType, path_color,
    path_color::Part,
    render_with_tilde,
    state::{Bookmarks, DirType, SavedEntry, State},
    ui,
    ui::{
        ListAction, file_browser,
        file_icons::{self, FileType},
        search, terminal,
        tree::{self, TreeRow},
    },
};

/// Default max displayed length (in characters) of a Bookmarks / Recent dirs
/// path, until it's set in Settings. Longer paths are truncated from the
/// front (see [path_color::truncate_start]), e.g. `.../code/Bio/dynamics`.
pub const DEFAULT_DIR_LABEL_LEN: usize = 22;
/// Bounds the path-length controls clamp to. The minimum leaves room for a
/// few characters after the `...`.
pub const MIN_DIR_LABEL_LEN: usize = 8;
pub const MAX_DIR_LABEL_LEN: usize = 200;

/// How the Bookmarks panel orders its rows until the user picks a mode at
/// its top.
pub const DEFAULT_BOOKMARK_SORT: BookmarkSort = BookmarkSort::Proximity;

/// How the Bookmarks panel orders its rows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BookmarkSort {
    /// Oldest first, folders before files: the order [State::dir_bookmarks]
    /// and [State::file_bookmarks] keep them in.
    Added,
    /// Most recently visited first; see [State::bookmark_visits].
    Recent,
    /// By final name, ignoring case.
    Alpha,
    /// By path, so those in the same part of the tree sit together.
    Proximity,
    /// The order the user dragged them into; see [State::bookmark_order].
    Custom,
}

const DIR_TYPES: [(DirType, &str); 6] = [
    (DirType::CodeProject, "Code project"),
    (DirType::NonCodeProject, "Non-code project"),
    (DirType::Grouping, "Grouping"),
    (DirType::Documents, "Documents"),
    (DirType::Data, "Data"),
    (DirType::Other, "Other"),
];

impl DirType {
    fn tag(self) -> &'static str {
        match self {
            Self::CodeProject => "C",
            Self::NonCodeProject => "P",
            Self::Grouping => "G",
            Self::Documents => "Do",
            Self::Data => "Da",
            Self::Other => "O",
        }
    }

    pub(super) fn color(self) -> Color32 {
        match self {
            Self::CodeProject => Color32::from_rgb(103, 181, 255),
            Self::NonCodeProject => Color32::from_rgb(255, 133, 147),
            Self::Grouping => Color32::from_rgb(189, 151, 247),
            Self::Documents => Color32::from_rgb(255, 166, 91),
            Self::Data => Color32::from_rgb(74, 207, 169),
            Self::Other => Color32::from_rgb(168, 178, 192),
        }
    }
}

const MIN_TAG_WIDTH: f32 = 20.;

fn tag_width(ui: &Ui) -> f32 {
    MIN_TAG_WIDTH.max(1.7 * TextStyle::Button.resolve(ui.style()).size)
}

pub(super) const BOOKMARK_COL_WIDTH: f32 = RECENT_DIRS_COL_WIDTH + MIN_TAG_WIDTH;
/// Recent-dirs column. Paths are truncated like bookmarks, with the same
/// `"<i>: "` prefix and trailing `x`.
pub(super) const RECENT_DIRS_COL_WIDTH: f32 = 170.;

/// Background of a Recent dirs or Files row whose dir is also bookmarked,
/// per panel theme: pale green in light mode, a muted dark green in dark mode
/// so it doesn't stand out from the rest of the window.
const BOOKMARKED_FILL_LIGHT: Color32 = Color32::from_rgb(220, 240, 220);
const BOOKMARKED_FILL_DARK: Color32 = Color32::from_rgb(40, 90, 50);
/// Uncolored text (the index, separators) on a bookmarked row, or any
/// highlighted Bookmarks / Recent dirs row (see [RowHighlight]), in light
/// mode. In dark mode the row keeps the theme's own text color.
pub(super) const BOOKMARKED_TEXT: Color32 = Color32::from_gray(30);

/// Background of a Bookmarks / Recent dirs row whose dir is the active tab's
/// (gold), or another open tab's (blue), per panel theme: pale in light mode,
/// deep in dark mode. Each keeps every [path_color] stop at least as legible
/// as on an unhighlighted button.
const CWD_FILL_LIGHT: Color32 = Color32::from_rgb(252, 236, 180);
const CWD_FILL_DARK: Color32 = Color32::from_rgb(70, 56, 12);
const OPEN_TAB_FILL_LIGHT: Color32 = Color32::from_rgb(215, 232, 252);
const OPEN_TAB_FILL_DARK: Color32 = Color32::from_rgb(28, 55, 95);

/// The background of a bookmarked row (see [BOOKMARKED_FILL_LIGHT]).
pub(super) fn bookmarked_fill(dark: bool) -> Color32 {
    if dark {
        BOOKMARKED_FILL_DARK
    } else {
        BOOKMARKED_FILL_LIGHT
    }
}
/// Why a Bookmarks / Recent dirs row is drawn on a colored background. When
/// more than one applies, the first listed wins (see [row_highlight]).
#[derive(Clone, Copy)]
enum RowHighlight {
    /// The active tab's dir: gold.
    Cwd,
    /// Another open tab's dir: blue.
    OpenTab,
    /// A Recent dirs row that's also bookmarked: green.
    Bookmarked,
}

impl RowHighlight {
    fn fill(self, dark: bool) -> Color32 {
        match (self, dark) {
            (Self::Cwd, false) => CWD_FILL_LIGHT,
            (Self::Cwd, true) => CWD_FILL_DARK,
            (Self::OpenTab, false) => OPEN_TAB_FILL_LIGHT,
            (Self::OpenTab, true) => OPEN_TAB_FILL_DARK,
            (Self::Bookmarked, _) => bookmarked_fill(dark),
        }
    }
}

/// The slot at the left of a row's button.
#[derive(Clone, Copy)]
enum RowSlot {
    None,
    /// A bookmarked dir's category tag.
    Category(DirType),
    /// A file's type icon, in a slot this wide.
    File(f32),
}

/// How to highlight the row for `path`, if at all: as the active tab's dir,
/// another open tab's, or with `bookmarked`, a bookmark.
fn row_highlight(state: &State, path: &Path, bookmarked: bool) -> Option<RowHighlight> {
    if path == state.cwd() {
        Some(RowHighlight::Cwd)
    } else if state.cwd.iter().any(|c| c == path) {
        Some(RowHighlight::OpenTab)
    } else {
        bookmarked.then_some(RowHighlight::Bookmarked)
    }
}

/// The filled ★ of a bookmarked dir (see [bookmark_star]).
const STAR_COLOR: Color32 = Color32::from_rgb(225, 165, 0);
const STAR_ON: char = '★';
const STAR_OFF: char = '☆';

/// How a Bookmarks / Recent dirs panel labels its rows' dirs.
#[derive(Clone, Copy)]
struct DirLabelOpts<'a> {
    home: Option<&'a Path>,
    /// Max characters of each path or name; see [dir_label].
    max_len: usize,
    /// Show just each dir's final name ("Names"), not its path ("Paths").
    names: bool,
    /// With `names`, color each name as its parent dir rather than as
    /// itself, so dirs that share a parent read as a group.
    parent_color: bool,
}

/// What a Bookmarks / Recent dirs row shows of `path`: all of it as `~/...`,
/// color-coded by directory (see [path_color]), or with `opts.names`, just
/// its final directory, e.g. `molchanica` for `~/code/Bio/molchanica`, in
/// its own color or its parent's (see [DirLabelOpts::parent_color]). `dark`
/// picks the colors for the background it will be drawn on.
fn dir_parts(path: &Path, opts: DirLabelOpts, dark: bool) -> Vec<Part> {
    let mut parts = path_color::parts(&render_with_tilde(path, opts.home), Some("~"), dark);
    if opts.names
        && let Some(last) = parts.iter().rposition(|p| p.color.is_some())
    {
        let parent = parts[..last].iter().rev().find_map(|p| p.color);
        parts.drain(..last);
        // A dir with no parent (e.g. `~`) keeps its own color.
        if opts.parent_color && parent.is_some() {
            parts[0].color = parent;
        }
    }
    parts
}

/// Total characters in `parts`.
fn parts_len(parts: &[Part]) -> usize {
    parts.iter().map(|p| p.text.chars().count()).sum()
}

/// A Bookmarks / Recent dirs button label: `prefix` (the index), then `parts`
/// (see [dir_parts]) with the final directory bold, and truncated from the
/// front to `max_len` chars so the column stays narrow. Uncolored runs are
/// `text_color`.
fn dir_label(
    ui: &Ui,
    prefix: String,
    parts: Vec<Part>,
    max_len: usize,
    text_color: Color32,
) -> LayoutJob {
    let mut label = vec![Part::plain(prefix)];
    label.extend(path_color::truncate_start(parts, max_len));
    let font = TextStyle::Button.resolve(ui.style());
    let bold = FontId::new(font.size, ui::bold_family());
    path_color::layout_job(&label, font, Some(bold), text_color)
}

/// A Bookmarks / Recent dirs row's button, labelled as [dir_label]. With
/// `highlight` (see [row_highlight]), it's drawn on that one's background.
/// When the label doesn't show the whole path (it's just the name, or
/// truncated), the hover text does. With [RowSlot::File], `path`'s final part
/// is in its file type's color.
fn dir_button(
    ui: &mut Ui,
    prefix: String,
    path: &Path,
    opts: DirLabelOpts,
    highlight: Option<RowHighlight>,
    slot: RowSlot,
) -> egui::Response {
    let dark = ui.visuals().dark_mode;
    let text_color = if highlight.is_some() && !dark {
        BOOKMARKED_TEXT
    } else {
        Color32::PLACEHOLDER
    };
    let mut parts = dir_parts(path, opts, dark);
    let whole = !opts.names && parts_len(&parts) <= opts.max_len;

    let file_type = file_icons::file_type(path);
    if let RowSlot::File(_) = slot
        && let Some(name) = parts.iter_mut().rfind(|p| p.color.is_some())
    {
        name.color = Some(file_type.map_or(text_color, |t| t.name_color(dark)));
    }

    let slot_width = match slot {
        RowSlot::None => 0.,
        RowSlot::Category(_) => tag_width(ui),
        RowSlot::File(width) => width,
    };

    let label = dir_label(ui, prefix, parts, opts.max_len, text_color);
    let mut button = if slot_width > 0. {
        let space = Atom::default().atom_size(egui::vec2(slot_width, 0.));

        Button::new((space, label)).gap(0.)
    } else {
        Button::new(label)
    };

    if let Some(h) = highlight {
        button = button.fill(h.fill(dark));
    }

    let resp = ui.add(button);
    if ui.is_rect_visible(resp.rect) {
        let mut rect = resp.rect;
        rect.set_width(slot_width);

        match slot {
            RowSlot::None => {}
            RowSlot::Category(kind) => paint_category(ui, rect, kind, &resp),
            RowSlot::File(_) => {
                // Between the button's edge and the label.
                let rect = rect.translate(egui::vec2(ui.spacing().button_padding.x / 2., 0.));
                let t = file_type.unwrap_or(FileType::UNKNOWN);
                file_icons::paint(ui, rect, t, false);
            }
        }
    }

    if whole {
        resp
    } else {
        resp.on_hover_text(ui::path_job(ui, path, opts.home))
    }
}

/// Paint the tag for `kind` over the left end, `rect`, of a row's button.
fn paint_category(ui: &Ui, rect: Rect, kind: DirType, button: &egui::Response) {
    let radius = CornerRadius {
        ne: 0,
        se: 0,
        ..ui.style().interact(button).corner_radius
    };
    ui.painter().rect_filled(rect, radius, kind.color());

    let size = TextStyle::Button.resolve(ui.style()).size;
    ui.painter().text(
        rect.center(),
        Align2::CENTER_CENTER,
        kind.tag(),
        FontId::new(size, ui::bold_family()),
        BOOKMARKED_TEXT,
    );
}

/// What a click on a Bookmarks / Recent dirs row (`list`) for `path` does: a
/// left click cd's there, a middle click opens it in a new tab. For a file, a
/// left click opens it.
fn row_click(
    resp: &egui::Response,
    entry: SavedEntry,
    path: &Path,
    list: DirList,
) -> Option<ListAction> {
    if let SavedEntry::File(_) = entry {
        return resp
            .clicked()
            .then(|| ListAction::OpenSavedFile(path.to_path_buf(), list));
    }

    if resp.middle_clicked() {
        Some(ListAction::NewTabSavedDir(path.to_path_buf(), list))
    } else if resp.clicked() {
        Some(ListAction::ChangeSavedDir(path.to_path_buf(), list))
    } else {
        None
    }
}

/// The Files, Recent dirs and viewer button that adds a `what` (`dir` or
/// `file`) to the bookmarks, or removes it: a gold ★ while it's bookmarked,
/// otherwise ☆. `small` as for [Ui::small_button]. With `cwd` it's for the active tab's dir, which
/// [terminal::TOGGLE_BOOKMARK] toggles too, so the hover text names that.
pub(super) fn bookmark_star(
    ui: &mut Ui,
    what: &str,
    bookmarked: bool,
    small: bool,
    cwd: bool,
) -> egui::Response {
    let (text, hover) = if bookmarked {
        (
            RichText::new(STAR_ON.to_string()).color(STAR_COLOR),
            format!("Remove this {what} from bookmarks"),
        )
    } else {
        (
            RichText::new(STAR_OFF.to_string()),
            format!("Bookmark this {what}"),
        )
    };
    let hover = if cwd {
        format!("{hover} ({})", bookmark_shortcut(ui))
    } else {
        hover
    };

    let mut button = Button::new(text);
    if small {
        button = button.small();
    }
    ui.add(button).on_hover_text(hover)
}

/// [terminal::TOGGLE_BOOKMARK] as this OS writes it, e.g. `Ctrl+B`.
fn bookmark_shortcut(ui: &Ui) -> String {
    ui.ctx().format_shortcut(&terminal::TOGGLE_BOOKMARK)
}

/// The Bookmarks panel button that toggles the current dir's bookmark, named
/// by its final directory: "☆ Bookmark synthesis" for `~/code/bio_web/synthesis`,
/// or "x Rem synthesis" once it's bookmarked. The hover text has the full path,
/// and the shortcut that does the same from anywhere.
fn cwd_bookmark_button(ui: &mut Ui, state: &State) -> egui::Response {
    let cwd = state.cwd();
    let bookmarked = state.dir_bookmarks.iter().any(|p| p == cwd);
    // A root (e.g. `C:\`) has no final name; show it whole.
    let name = cwd.file_name().map_or_else(
        || cwd.display().to_string(),
        |n| n.to_string_lossy().into_owned(),
    );

    let (text, hover) = if bookmarked {
        (
            format!("x Rem {name}"),
            "Remove the current directory from bookmarks",
        )
    } else {
        (
            format!("{STAR_OFF} {name}"),
            "Make the current directory a bookmark",
        )
    };

    let hover = format!("{hover} ({})", bookmark_shortcut(ui));
    let path = ui::path_job(ui, cwd, state.home.as_deref());
    ui.button(text).on_hover_ui(|ui| {
        ui.label(hover);
        ui.label(path);
    })
}

/// The most characters any of `paths` takes in its [dir_label]:
/// `opts.max_len`, unless they're all shorter, as names usually are. Taken
/// over the whole list, not just the rows the search box leaves, so the
/// columns don't shift while typing.
fn dir_label_chars<'a>(
    ui: &Ui,
    paths: impl Iterator<Item = &'a Path>,
    opts: DirLabelOpts,
) -> usize {
    let dark = ui.visuals().dark_mode;
    paths
        .map(|p| parts_len(&dir_parts(p, opts, dark)))
        .max()
        .unwrap_or(0)
        .min(opts.max_len)
}

/// The `Paths | Names` selector at the top of the Bookmarks / Recent dirs
/// panels: whether each row shows its path or just its final name. How many
/// characters of it to show is in the Settings window. `what` names the
/// panel's rows, for the tooltips. Added to `ui`'s row, for the caller to lay
/// out.
fn dir_label_mode_control(ui: &mut Ui, names: &mut bool, what: &str) {
    ui.selectable_value(names, false, "Paths")
        .on_hover_text(format!(
            "Show each {what}'s path, e.g. ~/code/Bio/molchanica"
        ));

    ui.selectable_value(names, true, "Names")
        .on_hover_text(format!(
            "Show just each {what}'s final name, e.g. molchanica"
        ));
}

/// Width of a (non-small) button labelled `text`, padding included.
pub(super) fn button_width(ui: &Ui, text: &str) -> f32 {
    button_text_width(ui, text) + 2.0 * ui.spacing().button_padding.x
}

fn button_text_width(ui: &Ui, text: &str) -> f32 {
    let font = TextStyle::Button.resolve(ui.style());

    ui.ctx().fonts_mut(|f| {
        f.layout_no_wrap(text.to_owned(), font, Color32::PLACEHOLDER)
            .size()
            .x
    })
}

/// The Bookmarks / Recent dirs "Cleanup" button, for `list`. Returns
/// true when clicked.
pub(super) fn cleanup_missing_button(ui: &mut Ui) -> bool {
    ui.button("Cleanup")
        .on_hover_text(
            "Remove bookmarks, and recent directories and files, that no longer exist on disk. Only the lists \
             change; nothing on disk is touched.",
        )
        .clicked()
}

/// Width a Bookmarks / Recent dirs column needs so none of its rows spill into
/// the next: a `prefix_chars`-long index, a `label_chars`-long path or name
/// (see [dir_label_chars]), then a small button for each of `buttons` (e.g.
/// the `x`).
fn dir_col_width(ui: &Ui, prefix_chars: usize, label_chars: usize, buttons: &[char]) -> f32 {
    let s = ui.spacing();
    let font = TextStyle::Button.resolve(ui.style());
    let glyphs: f32 = ui
        .ctx()
        .fonts_mut(|f| buttons.iter().map(|&c| f.glyph_width(&font, c)).sum());

    // Every button's padding, and the gaps between them.
    let n = buttons.len() as f32;

    let extra = 2.0 * (n + 1.0) * s.button_padding.x + n * s.item_spacing.x;
    ui::chars_width(ui, TextStyle::Button, (prefix_chars + label_chars) as f32) + glyphs + extra
}

/// A row of the Bookmarks panel, in [sort_bookmarks]'s order.
pub type BookmarkRow = TreeRow<BookmarkItem>;

#[derive(Clone, Copy, Debug)]
pub struct BookmarkItem {
    pub entry: SavedEntry,
    /// Nested under a dir that isn't its direct parent: those between aren't
    /// bookmarked.
    pub skips_dirs: bool,
}

/// The order the Bookmarks panel lists `bookmarks` in for `sort`. A bookmark
/// is nested under its nearest bookmarked ancestor, among its siblings in that
/// order. `custom` is the order for [BookmarkSort::Custom]; bookmarks
/// it doesn't name (added since) follow it, as for [BookmarkSort::Added].
/// `visits` is for [BookmarkSort::Recent], most recent last; a bookmark goes
/// by the latest visit to it or anything nested under it. Unvisited ones
/// follow, as for Added.
pub fn sort_bookmarks(
    bookmarks: Bookmarks,
    sort: BookmarkSort,
    custom: &[PathBuf],
    visits: &[PathBuf],
) -> Vec<BookmarkRow> {
    // Dirs come first, so a dir's index here is its index in `bookmarks.dirs`.
    let (entries, paths): (Vec<SavedEntry>, Vec<&Path>) = bookmarks.entries().unzip();

    // Each bookmark's nearest bookmarked ancestor.
    let parent: Vec<Option<usize>> = paths
        .iter()
        .map(|b| {
            b.ancestors()
                .skip(1)
                .find_map(|a| bookmarks.dirs.iter().position(|o| o == a))
        })
        .collect();

    let mut order: Vec<usize> = (0..paths.len()).collect();

    // These sorts are stable, so ties stay in the order added.
    match sort {
        BookmarkSort::Added => {}
        BookmarkSort::Recent => {
            let own: Vec<Option<usize>> = paths
                .iter()
                .map(|b| visits.iter().position(|p| p == b))
                .collect();

            // Rank each by its own or a descendant's visit, so a recently
            // visited one rises as far as its nesting allows.
            let mut latest = own.clone();
            for (i, &visit) in own.iter().enumerate() {
                let mut up = parent[i];
                while let Some(p) = up {
                    latest[p] = latest[p].max(visit);
                    up = parent[p];
                }
            }

            order.sort_by_key(|&i| Reverse(latest[i]));
        }
        // The same name in two places goes by path.
        BookmarkSort::Alpha => {
            order.sort_by_cached_key(|&i| (dir_name_key(paths[i]), tree_key(paths[i])))
        }
        BookmarkSort::Proximity => order.sort_by_cached_key(|&i| tree_key(paths[i])),
        BookmarkSort::Custom => order.sort_by_cached_key(|&i| {
            custom
                .iter()
                .position(|p| p == paths[i])
                .unwrap_or(usize::MAX)
        }),
    }

    // Each bookmark's children, and those with no bookmarked ancestor, in order.
    let mut children = vec![Vec::new(); paths.len()];
    let mut top = Vec::new();
    for &i in &order {
        match parent[i] {
            Some(p) => children[p].push(i),
            None => top.push(i),
        }
    }

    tree::flatten(&top, |i| children[i].clone())
        .into_iter()
        .map(|r| TreeRow {
            item: BookmarkItem {
                entry: entries[r.item],
                skips_dirs: parent[r.item]
                    .is_some_and(|p| paths[r.item].parent() != Some(paths[p])),
            },
            lines: r.lines,
        })
        .collect()
}

/// `path`'s final name, lowercased, to sort by. A root (e.g. `C:\`), which
/// has none, sorts as itself.
fn dir_name_key(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .to_lowercase()
}

/// `path`'s components, lowercased, to sort by: each one then comes right
/// after its parent, among its siblings, so those near each other in the tree
/// sit together. Sorting the path as text wouldn't quite: `a b` would split
/// `a` from `a/x`, since a space sorts before the separator.
fn tree_key(path: &Path) -> Vec<String> {
    path.components()
        .map(|c| c.as_os_str().to_string_lossy().to_lowercase())
        .collect()
}

/// The Bookmarks panel's sort modes, with each button's label and hover text.
const BOOKMARK_SORTS: [(BookmarkSort, &str, &str); 5] = [
    (BookmarkSort::Alpha, "A-Z", "Alphabetically, by final name"),
    (
        BookmarkSort::Added,
        "Added",
        "In the order they were bookmarked, oldest first, folders before files",
    ),
    (
        BookmarkSort::Recent,
        "Recent",
        "Most recently visited or opened first",
    ),
    (
        BookmarkSort::Proximity,
        "Prox",
        "By path, so those in the same part of the file system sit together",
    ),
    (
        BookmarkSort::Custom,
        "Custom",
        "In the order you drag them into. Drag a row to move it",
    ),
];

/// Width of the line marking where a dragged bookmark will land.
const BOOKMARK_DROP_MARKER_WIDTH: f32 = 2.;

/// The `Sort: A-Z | Added | Recent | Prox | Custom` selector at the top of the
/// Bookmarks panel (see [BOOKMARK_SORTS]), wrapping when the panel is narrow.
/// Returns the mode picked, if it changed.
fn bookmark_sort_control(ui: &mut Ui, current: BookmarkSort) -> Option<BookmarkSort> {
    let mut sort = current;

    ui.horizontal_wrapped(|ui| {
        ui.label("Sort:");
        for (mode, label, hover) in BOOKMARK_SORTS {
            ui.selectable_value(&mut sort, mode, label)
                .on_hover_text(hover);
        }
    });

    (sort != current).then_some(sort)
}

/// Where a bookmark dragged to `pos` would land: the gap before or after the
/// row nearest it, as a place in the Bookmarks panel's order, with the `y`
/// and x range to mark that gap at. `rows` are the rows drawn, by number,
/// each as wide as its column. `gap` is the space between rows.
fn bookmark_drop_slot(rows: &[(usize, Rect)], pos: Pos2, gap: f32) -> Option<(usize, f32, Rangef)> {
    let &(n, rect) = rows.iter().min_by(|a, b| {
        a.1.distance_sq_to_pos(pos)
            .total_cmp(&b.1.distance_sq_to_pos(pos))
    })?;

    let (slot, y) = if pos.y < rect.center().y {
        (n, rect.top() - gap / 2.)
    } else {
        (n + 1, rect.bottom() + gap / 2.)
    };

    Some((slot, y, rect.x_range()))
}

/// Display bookmarks as a clickable list, in columns when the panel is wide
/// enough, in the order picked at the top (see [sort_bookmarks]), with each
/// bookmark nested under its nearest bookmarked ancestor. A dotted connector
/// marks unbookmarked dirs between the two. The active tab's dir has a gold
/// background, and other open tabs' dirs a blue one (see [RowHighlight]).
/// Clicking a row cd's to that bookmark, and middle-clicking opens it in a new
/// tab; a file's row opens the file. In Custom order, dragging a row moves it.
/// The `x` removes it from the list, and "Cleanup" removes every bookmark
/// that's gone from disk. The search box filters by case-insensitive substring
/// against the full path.
pub(super) fn dir_bookmarks(state: &mut State, ui: &mut Ui) {
    ui::panel_header(ui, "Bookmarks", &mut state.ui.panel_vis.bookmarks);

    ui.horizontal(|ui| dir_label_mode_control(ui, &mut state.bookmark_names, "bookmark"));

    if let Some(sort) = bookmark_sort_control(ui, state.bookmark_sort) {
        state.set_bookmark_sort(sort);
    }

    // The search box shares the button's row, as much of it as the button
    // leaves.
    let (toggle, searched) = ui
        .horizontal_wrapped(|ui| {
            let toggle = cwd_bookmark_button(ui, state).clicked();
            let searched =
                search::inline_search_box(ui, &mut state.ui.bookmarks_search, "bookmarks_search");
            (toggle, searched)
        })
        .inner;

    if toggle {
        let msg = state.toggle_bookmark_cwd();
        state.push_out(msg, OutType::StdOut);
    }
    if searched {
        state.refresh_bookmarks_filter();
    }
    ui.separator();

    let home = state.home.clone();
    let opts = DirLabelOpts {
        home: home.as_deref(),
        max_len: state.bookmark_label_len,
        names: state.bookmark_names,
        parent_color: false,
    };
    let listed = state.ui.search_panel.listed(home.as_deref());
    let mut action: Option<ListAction> = None;

    ScrollArea::vertical()
        .id_salt("bookmarks_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            file_browser::drag_autoscroll(ui);
            let bookmarks = state.bookmarks();
            let sorted = &state.ui.bookmarks_sorted;
            // `"<n>: "`, sized for the largest number.
            let prefix_chars = sorted.len().to_string().len() + 2;
            let label_chars = dir_label_chars(ui, bookmarks.entries().map(|(_, p)| p), opts);
            let indent = ui.spacing().indent;
            let depth = sorted.iter().map(|r| r.lines.len()).max().unwrap_or(0);
            let min_width = dir_col_width(ui, prefix_chars, label_chars, &['x'])
                + tag_width(ui)
                + depth as f32 * indent;
            let single_column =
                state.ui.bookmarks_filter.len() == 1 || ui::list_column_count(ui, min_width) == 1;

            // A search leaves gaps in the tree, so it lists matches flat.
            let nest = state.ui.bookmarks_search.is_empty();
            let gap = ui.spacing().item_spacing.y;

            // Rows move by dragging only in Custom order.
            let draggable = state.bookmark_sort == BookmarkSort::Custom;
            // Each row drawn, by number, for placing a drop.
            let mut rows = Vec::new();
            // The row being dragged, or let go of this frame.
            let mut dragged = None;
            let mut dropped = None;

            // Rows are numbered by their place in the panel's order, which is
            // what `bm <n>` takes.
            ui::list_columns(ui, &state.ui.bookmarks_filter, min_width, |ui, n| {
                let Some(TreeRow { item, lines }) = sorted.get(n) else {
                    return;
                };
                let entry = item.entry;
                let Some(bm) = bookmarks.path(entry) else {
                    return;
                };

                // For a dir.
                let kind = matches!(entry, SavedEntry::Dir(_)).then(|| state.bookmark_type(bm));
                let lines: &[bool] = if nest { lines } else { &[] };
                let left = ui.cursor().min.x;

                let row = ui.horizontal(|ui| {
                    ui.add_space(lines.len() as f32 * indent);

                    let highlight = row_highlight(state, bm, false);
                    let slot = kind.map_or(RowSlot::File(tag_width(ui)), RowSlot::Category);
                    let mut resp = dir_button(ui, format!("{n}: "), bm, opts, highlight, slot);
                    if draggable {
                        // A press that moves becomes a drag; one that doesn't
                        // is still a click.
                        resp = resp.interact(Sense::drag());
                        if resp.dragged_by(PointerButton::Primary) {
                            dragged = Some(n);
                        }
                        if resp.drag_stopped_by(PointerButton::Primary) {
                            dropped = Some(n);
                        }
                    }

                    if let Some(a) = row_click(&resp, entry, bm, DirList::Bookmarks) {
                        action = Some(a);
                    }
                    resp.context_menu(|ui| {
                        if let Some(kind) = kind {
                            if ui.button(listed.toggle_label(bm)).clicked() {
                                action = Some(ListAction::ToggleSearch(bm.to_path_buf()));
                            }

                            ui.separator();
                            if let Some(category) = category_menu(ui, kind) {
                                let bm = bm.to_path_buf();
                                action = Some(ListAction::SetBookmarkType(bm, category));
                                ui.close();
                            }
                            ui.separator();
                        }

                        if ui.button("Remove from bookmarks").clicked() {
                            action = Some(ListAction::RemoveBookmark(entry));
                        }
                    });

                    if ui.small_button("x").clicked() {
                        action = Some(ListAction::RemoveBookmark(entry));
                    }
                });

                let end = left + lines.len() as f32 * indent - 2.;
                let y = row.response.rect.y_range();
                tree::paint_lines(ui, lines, left, end, y, gap, item.skips_dirs);

                if kind.is_some() {
                    let rect = drop_row_rect(ui, y, single_column);
                    file_browser::saved_dir_drop_target(ui, rect, bm);
                }
                rows.push((n, Rect::from_x_y_ranges(ui.max_rect().x_range(), y)));
            });

            let pointer = ui.input(|i| i.pointer.latest_pos());
            if let (Some(from), Some(pos)) = (dragged.or(dropped), pointer)
                && let Some((slot, y, x_range)) = bookmark_drop_slot(&rows, pos, gap)
            {
                if dragged.is_some() {
                    ui.ctx().set_cursor_icon(CursorIcon::Grabbing);
                    // Mark where the row would land, unless that's where it is.
                    if slot != from && slot != from + 1 {
                        let color = ui.visuals().selection.bg_fill;
                        let stroke = Stroke::new(BOOKMARK_DROP_MARKER_WIDTH, color);
                        ui.painter().hline(x_range, y, stroke);
                    }
                } else {
                    // Taking the row out first shifts the later places up.
                    let to = if slot > from { slot - 1 } else { slot };
                    if to != from {
                        action = Some(ListAction::MoveBookmark(from, to));
                    }
                }
            }
        });

    ui::apply_action(state, action);
}

/// The category choices in a bookmarked dir's menu. Returns the one picked.
fn category_menu(ui: &mut Ui, current: DirType) -> Option<DirType> {
    let size = egui::vec2(tag_width(ui), ui.text_style_height(&TextStyle::Body));
    let mut picked = None;

    for (category, label) in DIR_TYPES {
        let tag = RichText::new(format!(" {} ", category.tag()))
            .background_color(category.color())
            .color(BOOKMARKED_TEXT)
            .atom_size(size);

        if ui.radio(current == category, (tag, label)).clicked() {
            picked = Some(category);
        }
    }

    picked
}

/// Display recent directories we've executed a command from or acted on in
/// the Files panel (see [State::touch_recent_dir]), and files we've opened, as
/// a clickable list, in columns when the panel is wide enough. Newest first.
/// Only dirs are numbered, as `cd <n>` takes them. The active tab's dir
/// has a gold background, other open tabs' dirs a blue one, and other rows
/// that are also bookmarked a green one (see [RowHighlight]). In "Names" mode
/// each dir's name takes its parent's color, so siblings group visually.
/// Clicking a row cd's there, and middle-clicking opens it in a new tab; a
/// file's row opens the file. The ★ adds the row to Bookmarks or removes it
/// (see [bookmark_star]), as does a file's right-click menu. The `x` removes a
/// row from the list, and "Cleanup" removes every row that's gone from disk.
/// The search box filters by case-insensitive substring against the full path.
pub(super) fn dir_history(state: &mut State, ui: &mut Ui) {
    ui::panel_header(ui, "Recent dirs", &mut state.ui.panel_vis.recent_dirs);

    // The search box shares the selector's row, as much of it as that leaves.
    let searched = ui
        .horizontal_wrapped(|ui| {
            dir_label_mode_control(ui, &mut state.recent_dir_names, "row");
            search::inline_search_box(ui, &mut state.ui.recent_dirs_search, "recent_dirs_search")
        })
        .inner;

    if searched {
        state.refresh_recent_dirs_filter();
    }
    ui.separator();

    let home = state.home.clone();
    let opts = DirLabelOpts {
        home: home.as_deref(),
        max_len: state.recent_dir_label_len,
        names: state.recent_dir_names,
        parent_color: true,
    };
    let mut action: Option<ListAction> = None;

    ScrollArea::vertical()
        .id_salt("recent_dirs_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            file_browser::drag_autoscroll(ui);
            let rows = &state.ui.recent_dirs_filter;
            // `"<i>: "`, sized for the largest index.
            let digits = state.recent_dirs.len().to_string().len();
            let paths = state.recent_dirs.iter().chain(&state.recent_files);
            let label_chars = dir_label_chars(ui, paths.map(|r| r.path.as_path()), opts);
            let min_width = dir_col_width(ui, digits + 2, label_chars, &[STAR_OFF, 'x']);
            let single_column = rows.len() == 1 || ui::list_column_count(ui, min_width) == 1;
            // A file's icon takes the place of the number.
            let icon_width = button_text_width(ui, &format!("{}: ", "0".repeat(digits)))
                .max(file_icons::slot_size(ui).x + ui.spacing().button_padding.x);

            // Rows are all one height, so once one's drawn, those out of view are
            // skipped: the list can be long.
            let mut row_height = None;

            ui::list_columns(ui, rows, min_width, |ui, entry| {
                if let Some(height) = row_height {
                    let size = egui::vec2(1., height);
                    if !ui.is_rect_visible(Rect::from_min_size(ui.cursor().min, size)) {
                        ui.allocate_space(size);
                        return;
                    }
                }

                let (recent, is_dir) = match entry {
                    SavedEntry::Dir(i) => (state.recent_dirs.get(i), true),
                    SavedEntry::File(i) => (state.recent_files.get(i), false),
                };
                let Some(r) = recent else {
                    return;
                };

                let bookmarked = state.bookmarks().contains(&r.path, is_dir);
                let toggle = || {
                    if is_dir {
                        ListAction::ToggleBookmark(r.path.clone())
                    } else {
                        ListAction::ToggleFileBookmark(r.path.clone())
                    }
                };

                let row = ui.horizontal(|ui| {
                    let highlight = row_highlight(state, &r.path, bookmarked);
                    let (prefix, slot) = match entry {
                        SavedEntry::Dir(i) => (format!("{i}: "), RowSlot::None),
                        SavedEntry::File(_) => (String::new(), RowSlot::File(icon_width)),
                    };
                    let resp = dir_button(ui, prefix, &r.path, opts, highlight, slot);
                    if let Some(a) = row_click(&resp, entry, &r.path, DirList::RecentDirs) {
                        action = Some(a);
                    }

                    if !is_dir {
                        resp.context_menu(|ui| {
                            let label = if bookmarked {
                                "Remove bookmark"
                            } else {
                                "Add bookmark"
                            };
                            if ui.button(label).clicked() {
                                action = Some(toggle());
                            }
                        });
                    }

                    let what = if is_dir { "dir" } else { "file" };
                    if bookmark_star(ui, what, bookmarked, true, false).clicked() {
                        action = Some(toggle());
                    }

                    if ui
                        .small_button("x")
                        .on_hover_text("Remove from recent dirs")
                        .clicked()
                    {
                        action = Some(ListAction::RemoveRecentDir(r.path.clone()));
                    }
                });
                row_height = Some(row.response.rect.height());

                if is_dir {
                    let rect = drop_row_rect(ui, row.response.rect.y_range(), single_column);
                    file_browser::saved_dir_drop_target(ui, rect, &r.path);
                }
            });
        });

    ui::apply_action(state, action);
}

fn drop_row_rect(ui: &Ui, y: Rangef, single_column: bool) -> Rect {
    // A narrow list's content can be only as wide as the labels. Its clip
    // rect still spans the panel. Multiple columns use their own bounds.
    let x = if single_column {
        ui.clip_rect().x_range()
    } else {
        ui.max_rect().x_range()
    };
    Rect::from_x_y_ranges(x, y)
}

/// Popup shown while `state.ui.stale_dir` is set: a Recent dirs / Bookmarks
/// entry no longer exists, so ask whether to remove it from its list. Esc or
/// a click outside the popup keeps it, as the Keep button does.
pub(super) fn stale_dir_popup(state: &mut State, ctx: &egui::Context) {
    let Some((path, list)) = state.ui.stale_dir.clone() else {
        return;
    };
    let home = state.home.clone();
    let shown = render_with_tilde(&path, home.as_deref());
    let gui_font_size = state.gui_font_size;

    let is_file = match list {
        DirList::Bookmarks => state.file_bookmarks.contains(&path),
        DirList::RecentDirs => state.recent_files.iter().any(|r| r.path == path),
    };
    let entry_name = match list {
        DirList::RecentDirs if is_file => "recent file",
        _ => list.entry_name(),
    };

    // `Some(true)` to remove, `Some(false)` to keep.
    let mut remove = None;
    let modal = Modal::new(egui::Id::new("stale_dir_popup")).show(ctx, |ui| {
        ui::scale_panel_fonts(ui, gui_font_size);
        ui.heading(if is_file {
            "File not found"
        } else {
            "Directory not found"
        });
        ui.add_space(4.);

        let mut msg = ui::path_job(ui, &path, home.as_deref());
        let body = TextFormat {
            font_id: TextStyle::Body.resolve(ui.style()),
            color: Color32::PLACEHOLDER,
            ..Default::default()
        };

        msg.append(
            &format!(" doesn't exist. Remove it from {}?", list.name()),
            0.,
            body,
        );

        ui.label(msg);
        ui.add_space(8.);

        ui.horizontal_wrapped(|ui| {
            let font_id = TextStyle::Button.resolve(ui.style());
            let mut label = LayoutJob::default();
            label.append(
                "🗙 ",
                0.,
                TextFormat {
                    font_id: font_id.clone(),
                    color: ui.visuals().error_fg_color,
                    ..Default::default()
                },
            );

            label.append(
                &format!("Remove {shown} from {}", list.name()),
                0.,
                TextFormat {
                    font_id,
                    color: Color32::PLACEHOLDER,
                    ..Default::default()
                },
            );

            let remove_btn = ui.button(label);
            let keep_btn = ui.button(format!("Keep this {entry_name}"));

            // Hold keyboard focus inside the popup, starting on Keep: the
            // input row behind it would otherwise keep its focus and take
            // typing (and Enter) while the popup is up. Tab switches between
            // the two; Enter or Space presses the focused one.
            if !remove_btn.has_focus() && !keep_btn.has_focus() {
                keep_btn.request_focus();
            }
            if remove_btn.clicked() {
                remove = Some(true);
            }
            if keep_btn.clicked() {
                remove = Some(false);
            }
        });
    });

    if remove.is_none() && modal.should_close() {
        remove = Some(false);
    }

    match remove {
        Some(true) => state.remove_stale_dir(),
        Some(false) => state.ui.stale_dir = None,
        None => return,
    }
    state.ui.focus_input = true;
}
