use std::{
    collections::{HashMap, HashSet, VecDeque},
    env, io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::SystemTime,
};

use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use shell::{
    BrowserFile, CompletionSources, DirList, HintCache, HistoryItem, InputHint, NavState, OpenTabs,
    RecentPath, RemoteTerminal, SavedFiles, apply_completion, complete_input, current_branch,
    dir_missing, get_home, project_root, read_browser_files, remove_missing_recent_dirs,
    remove_saved_dir, save_data,
    ssh::{self, ConnectError, ConnectRequest, secrets},
    stale_dir_list, truncate_branch,
};

use crate::{
    OutType,
    clipboard::{self, OnConflict, Paste},
    cmd_color::CmdColors,
    completion,
    deep_search::{self, DeepSearch},
    dir_watch::DirWatch,
    drag_out,
    files::{
        self, Delete, FileDetails, FileSort, FilesView, FolderSize, SelectionSummary, ZipJob,
        sort_browser_files,
    },
    path_color, prefs,
    project::{Branches, Project},
    remote::{LiveRemote, Remote},
    running::RunningCmd,
    terminal::{self, Output},
    ui::{
        self,
        dirs::{BookmarkRow, BookmarkSort},
        panes::{PANE_COUNT, Pane, PanelVis},
        path_panel::{PathPanel, PathWindow},
    },
    viewer::{FileViewers, ImagePreview, can_view},
    wsl::{self, Here},
};

/// State specific to the GUI: the current input buffer, the captured terminal
/// output, and a "please focus the input next frame" flag we use after
/// running a command so the user can keep typing.
pub struct StateUi {
    pub clipboard: ui::clipboard::ClipboardPane,
    /// The About window and its last folder-opening error. Not persisted.
    pub about: bool,
    pub about_folder_error: Option<String>,
    /// The Settings window, opened from the tab strip's gear button. Not
    /// persisted.
    pub settings: bool,
    /// The project bar's Projects window. Not persisted.
    pub projects: ui::projects::ProjectsWindow,
    /// Checking for, downloading, and installing a newer release, from the
    /// About window. Not persisted.
    pub updater: software_manager::Updater,
    /// By tab
    pub cli_input: Vec<String>,
    /// Bounded terminal scrollback per tab.
    pub out: Vec<Output>,
    /// Which tab in `State::cwd` / `cli_input` / `out` is currently shown.
    /// Always a valid index into those parallel vectors; we maintain the
    /// invariant that there is at least one tab.
    pub active_tab: usize,
    /// Set when something programmatic should pull keyboard focus to the
    /// input box on the next frame (e.g. just after running a command).
    pub focus_input: bool,
    /// A submitted command that's been echoed but not yet run. Set by
    /// `submit_command` and taken at the start of the next frame, so the echo
    /// paints before a built-in that blocks (`sync`, say) starts.
    pub pending_cmd: Option<String>,
    /// By tab: the rest of a multi-line input (a pasted script, say), run a
    /// line at a time as the tab goes idle. See [State::run_queued].
    pub queued_lines: Vec<VecDeque<String>>,
    /// The input after a Tab that left several candidates. A second Tab on
    /// the same input lists them, as the CLI does.
    pub tab_list_pending: Option<String>,
    /// The last greyed suggestion worked out, so repaints don't read the
    /// disk again. See [State::input_hint].
    pub hint_cache: HintCache,
    /// Likewise in WSL, for the line and dir it's for.
    pub wsl_hint: Option<(String, PathBuf, Option<InputHint>)>,
    /// Text deleted from the CLI input with Shell's line-editing keys, for
    /// Ctrl+Y to paste back. One for all tabs, as the CLI's line editor has.
    pub kill_ring: ui::line_edit::KillRing,
    /// The Scratchpad window's notes. Its text is saved in the state file.
    pub scratchpad: ui::scratchpad::Scratchpad,
    pub system_status: crate::system_status::Monitor,
    pub applications: ui::applications::Panel,
    pub git: ui::git::Panel,
    pub search_panel: ui::global_search::Panel,

    /// Search text for each sidebar panel. Empty = "show everything". Updated
    /// in-place by the panel's TextEdit.
    pub bookmarks_search: String,
    pub recent_dirs_search: String,
    pub history_search: String,
    pub cwd_history_search: String,

    /// The Bookmarks panel's rows, in the order it lists them, per
    /// [State::bookmark_sort]. A bookmark's place in this is the number the
    /// panel shows for it, which `bm <n>` and `del bm <n>` take. Re-derived
    /// with `bookmarks_filter`.
    pub bookmarks_sorted: Vec<BookmarkRow>,
    /// Indices into the corresponding source list (`history`; for bookmarks,
    /// `bookmarks_sorted`) that match the current search.
    /// Re-derived whenever the search text or the source list changes via the
    /// `refresh_*_filter` helpers, so the render loop can just iterate these
    /// indices without re-running the filter every frame.
    pub bookmarks_filter: Vec<usize>,
    /// The Recent dirs panel's rows, newest first: `recent_dirs` and
    /// `recent_files` entries.
    pub recent_dirs_filter: Vec<SavedEntry>,
    pub history_filter: Vec<usize>,
    /// History indices restricted to the active tab's cwd. Refreshed on
    /// cwd changes, tab switches, and new history entries.
    pub cwd_history_filter: Vec<usize>,

    /// Per-tab arrow-key recall state: Up/Down walks `history`, Left/Right
    /// walks `recent_dirs`. See [NavState].
    pub history_nav: Vec<NavState>,
    pub panel_vis: PanelVis,
    /// The panes, left to right. See [ui::panes].
    pub pane_order: [Pane; PANE_COUNT],

    /// Per-tab browser-style back/forward navigation stacks (parallel to
    /// `State::cwd`). `nav_back` holds dirs we can return to (most recent on
    /// top); `nav_forward` holds dirs we can re-visit after going Back.
    /// Populated whenever the cwd changes via [State::change_dir]; not
    /// persisted (a fresh session starts with empty stacks).
    pub nav_back: Vec<Vec<PathBuf>>,
    pub nav_forward: Vec<Vec<PathBuf>>,

    /// A Recent dirs / Bookmarks entry, a dir or a file, found to no longer
    /// exist when it was picked, and the list it's in. While set, a popup asks
    /// whether to remove it (see [State::change_saved_dir]).
    pub stale_dir: Option<(PathBuf, DirList)>,

    /// Files-panel listing filters, toggled independently by the buttons
    /// above the listing; persisted. `show_hidden_attr` covers entries
    /// with the Windows Hidden attribute ([BrowserFile::hidden_attr]);
    /// `show_dotfiles` covers names starting with `.`.
    pub show_hidden_attr: bool,
    pub show_dotfiles: bool,
    /// The Files-panel listing's order, picked with the Name / Modified /
    /// Type / Size buttons. Not persisted.
    pub files_sort: FileSort,
    /// How the Files listing is shown. Persisted.
    pub files_view: FilesView,
    /// Show the Files panel's tree left of its listing. Persisted.
    pub files_tree: bool,
    /// The tree's open folders and what it's read. Not persisted.
    pub file_tree: ui::file_tree::FileTree,
    /// Files-panel text filter: case-insensitive substring match against
    /// entry names. Empty = show everything. Cleared when the listing moves
    /// to a different directory (see [State::refresh_browser_files]).
    pub files_search: String,
    /// Indices into `State::browser_files` matching `files_search`, kept
    /// current by [State::refresh_browser_files_filter].
    pub browser_files_filter: Vec<usize>,
    /// The Files-panel entry being renamed, in its row or the details pane,
    /// if any.
    pub rename: Option<FileRename>,
    /// The new Files-panel folder or file being named, if any.
    pub create: Option<FileCreate>,
    /// The path being typed into the Files panel's path bar, if any.
    pub path_edit: Option<PathEdit>,
    /// Snapshot of the selected paths awaiting the delete confirmation.
    pub delete_pending: Option<Vec<PathBuf>>,
    /// A paste or drop waiting on the user to say what to do with items
    /// whose names are taken where they're going.
    pub paste_conflict: Option<PasteConflict>,
    /// Set while the last click was in the Files panel, so Ctrl+C / X / V
    /// act on its files rather than on whatever else has the keyboard.
    pub files_active: bool,
    /// A Ctrl+C (`false`) or Ctrl+X (`true`) in the Files panel last frame,
    /// which copies or cuts its selected rows unless egui copied text for it
    /// instead (see `ui::clipboard::capture`).
    pub files_copy_pending: Option<bool>,
    /// Scroll the Files listing to its lead row next frame.
    pub files_reveal: bool,
    /// How many columns the Files listing (or its icon grid) was last laid
    /// out in, for the arrow keys to move across.
    pub files_columns: usize,
    /// Files rows dragged out of the window, while the OS has them on a
    /// thread of its own (Linux; see [crate::drag_out]). Not persisted.
    pub files_drag_out: Option<drag_out::Drag>,
    /// The fraction of the Files panel's height its details pane takes, and
    /// likewise for the PATH window's; see [ui::Divider]. Persisted.
    pub files_details_split: f32,
    pub path_details_split: f32,
    /// Where the PATH window is, and opens. Persisted.
    pub path_window: PathWindow,
    /// Files-panel Deep search text, looked for in the contents (or names)
    /// of every file under the listed dir (see [State::start_deep_search]).
    /// Empty = off, and the panel lists the dir as usual. Cleared on cd,
    /// like `files_search`.
    pub deep_search: String,
    /// When `deep_search` was last edited (egui's `InputState::time`), until
    /// the search it calls for starts once typing pauses.
    pub deep_search_edited: Option<f64>,
    /// Regex or not, names or contents: the toggles beside the box.
    pub deep_search_opts: deep_search::Options,
    /// The branch name typed beside the Files panel's Git Branch button.
    pub git_branch_input: String,

    /// Remote-panel "add / edit remote" form state. `remote_form_open` shows
    /// the form; the text fields hold the in-progress entry; `remote_edit_idx`
    /// is `Some(i)` when editing an existing saved remote rather than adding a
    /// new one.
    pub remote_form_open: bool,
    pub remote_host: String,
    pub remote_port: String,
    pub remote_user: String,
    pub remote_password: String,
    pub remote_edit_idx: Option<usize>,

    /// Recently closed tabs, most recent last, for
    /// [State::reopen_closed_tab]. Capped at [CLOSED_TABS_MAX]; not
    /// persisted.
    pub closed_tabs: Vec<DetachedTab>,

    /// The output pane's size in characters (columns, rows) as last drawn,
    /// which remote terminals are kept at.
    pub term_size: (u16, u16),
    /// Where the terminal pane and the tab strip's CLI font control were last
    /// drawn, for [ui::zoom]. Nothing while the terminal's hidden.
    pub term_rect: egui::Rect,
    pub cli_font_rect: egui::Rect,
}

/// Most closed tabs kept for [State::reopen_closed_tab].
const CLOSED_TABS_MAX: usize = 20;

/// A tab's own state while it's out of the tab strip: one just closed, kept
/// so it can be reopened, or a new one about to go in. A running command or
/// SSH session ends with its tab, so neither is kept.
pub struct DetachedTab {
    /// Where it sits (or sat) in the strip.
    index: usize,
    cwd: PathBuf,
    cli_input: String,
    out: Output,
    nav_back: Vec<PathBuf>,
    nav_forward: Vec<PathBuf>,
    wsl: Option<String>,
}

impl DetachedTab {
    /// A fresh tab at `cwd`, in WSL `distro` if any, to go in at `index`.
    fn new(index: usize, cwd: PathBuf, wsl: Option<String>) -> Self {
        Self {
            index,
            cwd,
            wsl,
            cli_input: String::new(),
            out: Output::default(),
            nav_back: Vec::new(),
            nav_forward: Vec::new(),
        }
    }
}

fn trim_closed_output(tabs: &mut [DetachedTab]) {
    let mut held: usize = tabs.iter().map(|t| t.out.retained_bytes()).sum();
    for tab in tabs {
        if held <= terminal::CLOSED_BYTES {
            break;
        }
        let before = tab.out.retained_bytes();
        tab.out.clear();
        held -= before - tab.out.retained_bytes();
    }
}

/// Where the tab at `i` ends up once the tab at `from` moves to `to`.
fn moved_tab_index(i: usize, from: usize, to: usize) -> usize {
    if i == from {
        to
    } else if from < i && i <= to {
        i - 1
    } else if to <= i && i < from {
        i + 1
    } else {
        i
    }
}

impl Default for StateUi {
    fn default() -> Self {
        Self {
            clipboard: ui::clipboard::ClipboardPane::default(),
            about: false,
            about_folder_error: None,
            settings: false,
            projects: Default::default(),
            updater: Default::default(),
            cli_input: vec![String::new()],
            out: vec![Output::default()],
            active_tab: 0,
            focus_input: true,
            pending_cmd: None,
            queued_lines: vec![VecDeque::new()],
            tab_list_pending: None,
            hint_cache: Default::default(),
            wsl_hint: None,
            kill_ring: Default::default(),
            scratchpad: Default::default(),
            system_status: Default::default(),
            applications: Default::default(),
            git: Default::default(),
            search_panel: Default::default(),
            bookmarks_search: String::new(),
            recent_dirs_search: String::new(),
            history_search: String::new(),
            cwd_history_search: String::new(),
            bookmarks_sorted: Vec::new(),
            bookmarks_filter: Vec::new(),
            recent_dirs_filter: Vec::new(),
            history_filter: Vec::new(),
            cwd_history_filter: Vec::new(),
            history_nav: vec![NavState::new()],
            panel_vis: PanelVis::default(),
            pane_order: Pane::DEFAULT_ORDER,
            nav_back: vec![Vec::new()],
            nav_forward: vec![Vec::new()],
            stale_dir: None,
            show_hidden_attr: true,
            show_dotfiles: true,
            files_sort: FileSort::default(),
            files_view: FilesView::default(),
            files_tree: false,
            file_tree: Default::default(),
            files_search: String::new(),
            browser_files_filter: Vec::new(),
            rename: None,
            create: None,
            path_edit: None,
            delete_pending: None,
            paste_conflict: None,
            files_active: false,
            files_copy_pending: None,
            files_reveal: false,
            files_columns: 1,
            files_drag_out: None,
            files_details_split: ui::DEFAULT_DETAILS_SPLIT,
            path_details_split: ui::DEFAULT_DETAILS_SPLIT,
            path_window: PathWindow::default(),
            deep_search: String::new(),
            deep_search_edited: None,
            deep_search_opts: deep_search::Options::default(),
            git_branch_input: String::new(),
            remote_form_open: false,
            remote_host: String::new(),
            remote_port: String::new(),
            remote_user: String::new(),
            remote_password: String::new(),
            remote_edit_idx: None,
            closed_tabs: Vec::new(),
            term_size: (80, 24),
            term_rect: egui::Rect::NOTHING,
            cli_font_rect: egui::Rect::NOTHING,
        }
    }
}

/// The rows selected in the Files panel: one by a click, more with Ctrl and
/// Shift, as in a file manager. Changed only by [State::select_file] and
/// co., which keep [State::selected_file] in step.
#[derive(Default)]
pub struct FileSelection {
    pub paths: HashSet<PathBuf>,
    /// Where a Shift+click or Shift+arrow selects from: the row last clicked
    /// or moved to without Shift.
    pub anchor: Option<PathBuf>,
    /// Totals for the details pane while more than one row is selected.
    pub summary: Option<SelectionSummary>,
}

/// A Files-panel entry being renamed (see [State::start_rename]).
pub struct FileRename {
    pub path: PathBuf,
    /// The name as edited so far.
    pub name: String,
    /// Edited in the details pane, rather than in its row.
    pub in_details: bool,
    /// Set once the edit box has taken focus with the name selected, which
    /// happens the first frame it's drawn.
    pub focused: bool,
}

/// A Files-panel paste or drop held back because some of the items' names
/// are taken where they're going, until the user picks what to do with them
/// (see [State::resolve_paste_conflict]).
pub struct PasteConflict {
    pub srcs: Vec<PathBuf>,
    pub dest: PathBuf,
    /// Moving them, rather than copying.
    pub moving: bool,
    /// Those of `srcs` whose names are taken in `dest`.
    pub clashes: Vec<PathBuf>,
}

/// A new folder or file being named in the Files panel, before it's made
/// (see [State::start_create]).
pub struct FileCreate {
    /// A folder, rather than an empty file.
    pub folder: bool,
    /// The name as typed so far.
    pub name: String,
    /// Set once the edit box has taken focus, the first frame it's drawn.
    pub focused: bool,
}

/// The Files panel's path bar while a path is being typed into it, in place
/// of its breadcrumbs (see `ui::path_bar`).
pub struct PathEdit {
    /// The dir it was opened on. It's dropped should the listing move off
    /// it meanwhile, e.g. for a `cd` in the terminal, or another tab.
    pub dir: PathBuf,
    /// The path as typed so far.
    pub text: String,
    /// Set once the edit box has taken focus with the path selected, which
    /// happens the first frame it's drawn.
    pub focused: bool,
    /// Why the path last entered couldn't be gone to, shown under the box
    /// until it's edited.
    pub error: Option<String>,
    /// The folders a Tab could complete the path to, when they have too
    /// little in common for it to add anything. Shown under the box until
    /// it's edited.
    pub matches: Vec<String>,
}

/// Whether the Files listing shows `f`, with entries that have the Windows
/// Hidden attribute shown if `attr`, and those named `.*` if `dot`.
pub fn listing_shows(f: &BrowserFile, attr: bool, dot: bool) -> bool {
    let is_dot = f.disp_name.starts_with('.');
    (!f.hidden_attr && !is_dot) || (attr && f.hidden_attr) || (dot && is_dot)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum DirType {
    CodeProject,
    NonCodeProject,
    Grouping,
    Documents,
    Data,
    #[default]
    Other,
}

/// Most recent files kept. The state file, which they're in, is rewritten on
/// every command.
const MAX_RECENT_FILES: usize = 500;

/// A Bookmarks or Recent dirs row: an index into the dirs or the files that
/// panel lists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SavedEntry {
    Dir(usize),
    File(usize),
}

/// The bookmarked folders and files.
#[derive(Clone, Copy)]
pub struct Bookmarks<'a> {
    pub dirs: &'a [PathBuf],
    pub files: &'a [PathBuf],
}

impl<'a> Bookmarks<'a> {
    pub fn contains(&self, path: &Path, is_folder: bool) -> bool {
        let list = if is_folder { self.dirs } else { self.files };

        list.iter().any(|p| p == path)
    }

    /// Folders, then files, each oldest first.
    pub fn entries(self) -> impl Iterator<Item = (SavedEntry, &'a Path)> {
        let dirs = self.dirs.iter().enumerate();
        let files = self.files.iter().enumerate();

        dirs.map(|(i, p)| (SavedEntry::Dir(i), p.as_path()))
            .chain(files.map(|(i, p)| (SavedEntry::File(i), p.as_path())))
    }

    pub fn path(self, entry: SavedEntry) -> Option<&'a Path> {
        let path = match entry {
            SavedEntry::Dir(i) => self.dirs.get(i),
            SavedEntry::File(i) => self.files.get(i),
        };

        path.map(PathBuf::as_path)
    }
}

pub struct State {
    pub ui: StateUi,
    /// Cached.
    pub home: Option<PathBuf>,
    pub history: Vec<HistoryItem>,
    /// colors for the base commands in the history panels. Rebuilt from
    /// `history` by [Self::refresh_cmd_colors].
    pub cmd_colors: CmdColors,
    /// This initializes to env::current_dir, but is then managed from within
    /// this program. Per tab.
    pub cwd: Vec<PathBuf>,
    /// User-controlled list of directory bookmarks that can be easily
    /// navigated to.
    pub dir_bookmarks: Vec<PathBuf>,
    /// Bookmark categories saved with the GUI settings. Missing entries are Other.
    pub bookmark_types: HashMap<PathBuf, DirType>,
    /// Paths we've execute commands from. Works in a similar way to bookmarks.
    pub recent_dirs: Vec<RecentPath>,
    /// Files the user bookmarked, which `view` and `edit` find by name.
    pub file_bookmarks: Vec<PathBuf>,
    /// Files opened in the viewer or from the Files panel, most recent last.
    /// `view` and `edit` find these too.
    pub recent_files: Vec<RecentPath>,
    pub remote_terminals: Vec<RemoteTerminal>,
    /// Git clone roots in search order, shared with the CLI.
    pub clone_roots: Vec<String>,
    /// Folders the System status pane scans for cargo target folders. Persisted.
    pub rust_target_roots: Vec<PathBuf>,
    /// SSH connection per tab (parallel to `cwd`): being made, or live.
    /// While live, that tab's typed commands run on the remote. Not
    /// persisted (a connection can't outlive the process).
    pub remote: Vec<Option<Remote>>,
    /// The WSL distro each tab is in, if any (parallel to `cwd`). A tab whose
    /// cwd is in a distro is in it regardless; this keeps it there when it
    /// goes into a Windows drive, as `/mnt/c`. See [Self::here].
    pub wsl: Vec<Option<String>>,
    /// The shell command running in each tab, if any (parallel to `cwd`).
    /// While set, that tab's typed lines go to its stdin. See [RunningCmd].
    pub running: Vec<Option<RunningCmd>>,
    /// In the current dir. Note persistent, unlike some of our other lists.
    pub browser_files: Vec<BrowserFile>,
    /// The dir `browser_files` was last read from, so a refresh can tell a
    /// move to a new dir (which clears the Files filter) from a re-read.
    pub browser_dir: PathBuf,
    /// Flags changes to the listed dir made outside the app (see
    /// [State::pump_dir_watch]).
    pub dir_watch: DirWatch,
    /// The selected Files row last clicked or moved to, which Enter, the
    /// arrow keys and renaming act on, with the details its lower pane shows.
    /// Always one of `selection`'s rows. Re-read whenever `browser_files` is,
    /// and cleared once the path is no longer in the listing (e.g. after a
    /// cd or tab switch).
    pub selected_file: Option<FileDetails>,
    /// `selected_file`'s total size, when it's a folder and the user asked
    /// for it (see [State::calculate_folder_size]).
    pub folder_size: Option<FolderSize>,
    /// Every selected Files row (see [State::select_file] and co.).
    pub selection: FileSelection,
    /// The projects `browser_dir` is in, for the project bar. Re-detected
    /// along with `browser_files`.
    pub project: Project,
    /// The nearest project containing `browser_dir`, for the Files panel's
    /// Project root button. Re-detected along with `browser_files`.
    pub project_root: Option<PathBuf>,
    /// The picture under `selected_file`'s details, when it's an image. Not
    /// persisted.
    pub file_preview: ImagePreview,
    /// The Files panel's Deep search for `ui.deep_search`, running or done.
    /// While set, the panel lists its results instead of `browser_files`.
    pub deep_search: Option<DeepSearch>,
    /// A Files-panel paste in progress (see [State::paste_files]).
    pub paste: Option<Paste>,
    /// Confirmed Files-panel deletion running in the background.
    pub deleting: Option<Delete>,
    /// A Files-panel zip archive being written or extracted (see
    /// [State::compress_selected] and [State::extract_zip]).
    pub zip_job: Option<ZipJob>,
    /// Where bookmarks + recent dirs are persisted.
    pub state_path: PathBuf,
    /// The lists shared with the CLI as last read or written, so saving keeps
    /// what a CLI saved since (see [save_data::save]).
    pub saved: save_data::Shared,
    /// The state file's modified time when last read or written. A change
    /// means a CLI saved; see [Self::sync_saved].
    pub state_seen: Option<SystemTime>,
    /// Checked-out branch per tab, or `None` outside a repository.
    pub branch: Vec<Option<String>>,
    /// The branches of the active tab's repo, for the project bar's Git
    /// group. Read when it's first drawn after `refresh_branch` drops them
    /// (see [Self::load_git_branches]).
    pub git_branches: Option<Branches>,
    /// Font size (in points) for the terminal input/output panes, adjusted via
    /// the "CLI font size" +/- buttons on the tab strip and persisted (see
    /// [prefs]), as are the settings below.
    pub font_size: f32,
    /// Body-text size (in points) for the side panels, adjusted via the "GUI
    /// font size" +/- buttons and persisted alongside `font_size`. The panels'
    /// other text styles scale with it (see `ui::scale_panel_fonts`).
    pub gui_font_size: f32,
    /// Max displayed path length (in characters) in the Bookmarks and Recent
    /// dirs panels, set via the controls at the top of each and persisted
    /// alongside the font sizes. Longer paths are truncated from the front.
    pub bookmark_label_len: usize,
    pub recent_dir_label_len: usize,
    /// Max displayed Files-panel name length (in characters), set in
    /// Settings. Longer names are cut in the middle.
    pub file_name_len: usize,
    /// Whether the Bookmarks and Recent dirs panels show just each dir's
    /// final name ("Names") rather than its path ("Paths"). Persisted with the
    /// path lengths.
    pub bookmark_names: bool,
    pub recent_dir_names: bool,
    /// How the Bookmarks panel orders its rows, picked at its top. Persisted.
    pub bookmark_sort: BookmarkSort,
    /// The order the user dragged the bookmarks into, for
    /// [BookmarkSort::Custom]. Empty until the first drag. Persisted to the
    /// state file. It can name bookmarks since removed, and miss ones added
    /// since (e.g. by the CLI's Ctrl+B); the panel skips the first and puts
    /// the second last.
    pub bookmark_order: Vec<PathBuf>,
    /// Bookmarks the GUI has navigated to or opened, most recent last, for
    /// [BookmarkSort::Recent]. Persisted with the GUI settings (see [prefs]).
    pub bookmark_visits: Vec<PathBuf>,
    /// Whether each Cmd history row shows the "In <dir>" button that re-runs
    /// it where it was first run. Off by default; persisted.
    pub cmd_history_show_dir: bool,
    /// Open Markdown and text viewer windows (double-clicked in the Files
    /// panel).
    /// Not persisted.
    pub file_viewers: FileViewers,
    /// The PATH panel's lists and their unsaved edits. Not persisted.
    pub path_panel: PathPanel,
    /// For background work (an SSH connection) to wake the UI with. Set by
    /// the first frame.
    pub egui_ctx: Option<egui::Context>,
    /// The main window, for handing Files rows dragged out of it to the OS
    /// (see [crate::drag_out]). Set by the first frame, where that's done.
    pub main_window: Option<drag_out::Window>,
    /// A WSL tab waiting on its distro's home (see [Self::open_wsl_tab]).
    pub wsl_opening: Option<Receiver<(String, Option<String>)>>,
}

impl Default for State {
    fn default() -> Self {
        let cwd = env::current_dir().unwrap_or_default();
        let branch = tab_branch(&cwd);
        let mut s = Self {
            ui: StateUi::default(),
            home: get_home(),
            history: Vec::new(),
            cmd_colors: CmdColors::default(),
            cwd: vec![cwd],
            dir_bookmarks: Vec::new(),
            bookmark_types: HashMap::new(),
            recent_dirs: Vec::new(),
            file_bookmarks: Vec::new(),
            recent_files: Vec::new(),
            remote_terminals: Vec::new(),
            clone_roots: Vec::new(),
            rust_target_roots: Vec::new(),
            remote: vec![None],
            wsl: vec![None],
            running: vec![None],
            browser_files: Vec::new(),
            browser_dir: PathBuf::new(),
            dir_watch: DirWatch::default(),
            selected_file: None,
            folder_size: None,
            selection: FileSelection::default(),
            project: Project::default(),
            project_root: None,
            file_preview: ImagePreview::default(),
            deep_search: None,
            paste: None,
            deleting: None,
            zip_job: None,
            state_path: save_data::default_path()
                .unwrap_or_else(|| PathBuf::from(save_data::FILENAME)),
            saved: save_data::Shared::default(),
            state_seen: None,
            branch: vec![branch],
            git_branches: None,
            font_size: ui::DEFAULT_FONT_SIZE,
            gui_font_size: ui::DEFAULT_GUI_FONT_SIZE,
            bookmark_label_len: ui::dirs::DEFAULT_DIR_LABEL_LEN,
            recent_dir_label_len: ui::dirs::DEFAULT_DIR_LABEL_LEN,
            file_name_len: ui::DEFAULT_FILE_NAME_LEN,
            bookmark_names: true,
            recent_dir_names: true,
            bookmark_sort: ui::dirs::DEFAULT_BOOKMARK_SORT,
            bookmark_order: Vec::new(),
            bookmark_visits: Vec::new(),
            cmd_history_show_dir: false,
            file_viewers: FileViewers::default(),
            path_panel: PathPanel::default(),
            egui_ctx: None,
            main_window: None,
            wsl_opening: None,
        };
        s.refresh_all_filters();
        s.refresh_cmd_colors();
        s.refresh_browser_files();
        s
    }
}

impl State {
    /// Just the `{star}{cwd}` portion of the prompt, used by the live
    /// input row which renders the branch + nav indicators as separately
    /// colored labels (see `ui::term_in`).
    pub fn cwd_display(&self) -> String {
        // When the active tab is connected, show the remote location instead of
        // the local cwd so the user knows commands are running remotely.
        match self.remote_here() {
            Some(Remote::Connecting(c)) => return format!("{} (connecting…)", c.label()),
            Some(Remote::Live(l)) => {
                return format!("{}:{}", l.session.label(), l.session.display_cwd());
            }
            None => {}
        }
        format!("{}{}", self.cwd_star(), self.cwd().display())
    }

    /// `*` when the active tab's cwd is bookmarked, else empty. Shown before
    /// the cwd in the prompt.
    pub fn cwd_star(&self) -> &'static str {
        let cwd = self.cwd();
        if self.dir_bookmarks.iter().any(|p| p.as_path() == cwd) {
            "*"
        } else {
            ""
        }
    }

    /// The active tab's local cwd, split into color-coded runs (see
    /// [path_color]) for drawing on the black terminal panes.
    pub fn cwd_color_parts(&self) -> Vec<path_color::Part> {
        if let Some(here) = self.here() {
            return path_color::parts(&here.display(), Some("~"), true);
        }

        let home = self.home.as_ref().map(|h| h.display().to_string());
        path_color::parts(&self.cwd().display().to_string(), home.as_deref(), true)
    }

    /// The active tab's cwd as shown: `~/code`, or `Ubuntu:/mnt/c` in WSL.
    pub fn cwd_shown(&self) -> String {
        match self.here() {
            Some(here) => here.display(),
            None => crate::render_with_tilde(self.cwd(), self.home.as_deref()),
        }
    }

    /// Where the active tab is in WSL, if it is.
    pub fn here(&self) -> Option<Here> {
        let i = self.ui.active_tab;

        Here::of(&self.cwd[i], self.wsl[i].as_deref())
    }

    /// Where `~` is for the active tab: its distro's home in a WSL tab (see
    /// [wsl::home_dir]).
    pub fn tab_home(&self) -> Option<PathBuf> {
        match self.here() {
            Some(here) => wsl::known_home_dir(self.cwd()).or_else(|| Some(wsl::home_dir(&here))),
            None => self.home.clone(),
        }
    }

    /// Leave WSL, for `exit` there: commands run in PowerShell again. A dir
    /// in the distro, which PowerShell can't run in, goes home.
    pub fn leave_wsl(&mut self) {
        let i = self.ui.active_tab;
        self.wsl[i] = None;

        if wsl::split(self.cwd()).is_some()
            && let Some(home) = self.home.clone()
        {
            self.change_dir(home);
        }
        let shown = self.cwd_shown();
        self.push_out(format!("Left WSL, in {shown}"), OutType::StdOut);
    }

    /// Whether the active tab has an SSH connection, live or being made
    /// (used by the input row to suppress the local git-branch label while
    /// remote).
    pub fn is_remote(&self) -> bool {
        self.remote_here().is_some()
    }

    /// Full prompt prefix used when echoing a command into the output
    /// pane. Embeds ANSI escapes around the cwd's directories and the branch
    /// slot so the output pane's ANSI parser colors them the same as the
    /// live input row does. `nav` adds a ` his N` / ` cd N` indicator
    /// after the branch when a recall is active (see [NavState]).
    pub fn prompt(&self, nav: &NavState) -> String {
        let i = self.ui.active_tab;
        // No local git branch while remote — `cwd_display` already shows the
        // remote location.
        let branch_part = if self.is_remote() {
            String::new()
        } else {
            self.branch[i]
                .as_deref()
                .map(|b| format!(" \x1b[95mbr: {}\x1b[0m", truncate_branch(b, 10)))
                .unwrap_or_default()
        };
        // Locally, color-code the cwd like the input row does; the output
        // pane's ANSI parser turns the escapes back into colors.
        let cwd_part = if self.is_remote() {
            self.cwd_display()
        } else {
            let parts = self.cwd_color_parts();
            format!("{}{}", self.cwd_star(), path_color::to_ansi(&parts))
        };
        format!(
            "{}{}{}{}",
            cwd_part,
            branch_part,
            nav.his_indicator(),
            nav.cd_indicator(),
        )
    }

    /// Refresh on navigation and when a command finishes.
    pub fn refresh_branch(&mut self) {
        let i = self.ui.active_tab;
        self.branch[i] = tab_branch(&self.cwd[i]);
        self.git_branches = None;
    }

    /// Make sure `git_branches` holds the active tab's repo's branches,
    /// reading them if they were dropped (see [Self::refresh_branch]) or are
    /// another dir's.
    pub fn load_git_branches(&mut self) {
        let cwd = &self.cwd[self.ui.active_tab];
        if self.git_branches.as_ref().is_none_or(|b| b.dir != *cwd) {
            self.git_branches = Some(Branches::read(cwd));
        }
    }

    /// Re-read the active tab's cwd into `browser_files`. Called after
    /// every command (a passthrough command may have created/removed
    /// files), after `cd`, tab creation, and tab selection — same trigger
    /// points as [refresh_branch] — and for changes made outside the app
    /// (see [Self::pump_dir_watch]). Entries the `show_hidden_attr` /
    /// `show_dotfiles` filters exclude are dropped, which also deselects
    /// now-filtered rows. An entry that is both Hidden and a dotfile (e.g.
    /// `.git`) shows if either filter is on. Moving to a different dir
    /// clears the text filter and Deep search, which only make sense for the
    /// dir they were typed in.
    pub fn refresh_browser_files(&mut self) {
        let cwd = self.cwd().to_path_buf();
        if cwd != self.browser_dir {
            self.ui.files_search.clear();
            self.ui.rename = None;
            self.ui.create = None;
            self.ui.deep_search.clear();
            self.ui.deep_search_edited = None;
            self.deep_search = None;
        }
        self.browser_files = read_browser_files(&cwd);
        self.ui.file_tree.invalidate();
        self.project = Project::detect(&cwd);
        self.project_root = project_root(&cwd);
        self.browser_dir = cwd;
        let (attr, dot) = (self.ui.show_hidden_attr, self.ui.show_dotfiles);
        self.browser_files.retain(|f| listing_shows(f, attr, dot));
        sort_browser_files(&mut self.browser_files, self.ui.files_sort);
        self.refresh_browser_files_filter();
    }

    /// Re-read the Files listing if its dir changed on disk. Only polls while
    /// the listing can be seen; coming back into view re-reads it.
    pub fn pump_dir_watch(&mut self, ctx: &egui::Context) {
        let minimized = ctx.input(|i| i.viewport().minimized == Some(true));
        let seen = self.ui.panel_vis.file_browser && !minimized;
        let dir = seen.then(|| self.cwd[self.ui.active_tab].as_path());
        self.dir_watch.watch(dir, ctx);

        if !self.dir_watch.changed() {
            return;
        }

        // Rows moving now would send a click, drag or open menu to the wrong
        // one.
        if ctx.input(|i| i.pointer.any_down()) || egui::Popup::is_any_open(ctx) {
            ctx.request_repaint_after(std::time::Duration::from_millis(200));
            return;
        }

        self.dir_watch.clear();
        self.refresh_browser_files();
    }

    /// Reorder the Files-panel listing by `sort`, as its sort buttons do.
    pub fn set_files_sort(&mut self, sort: FileSort) {
        self.ui.files_sort = sort;
        sort_browser_files(&mut self.browser_files, sort);
        self.refresh_browser_files_filter();
    }

    /// Case-insensitive substring match of the Files-panel text filter
    /// against each listed entry's name. Empty search matches everything.
    /// Like the hidden/dotfile filters, hiding a selected row deselects it
    /// (and cancels renaming it), unless Deep search results are shown
    /// instead and it's one of those (see [Self::refresh_selection]).
    pub fn refresh_browser_files_filter(&mut self) {
        let needle = self.ui.files_search.to_lowercase();

        self.ui.browser_files_filter = self
            .browser_files
            .iter()
            .enumerate()
            .filter(|(_, f)| needle.is_empty() || f.disp_name.to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect();

        self.refresh_selection();
        // Likewise an in-place rename of a row that's gone (deleted by a
        // command, say) is abandoned.
        if let Some(r) = &self.ui.rename {
            let shown = self
                .ui
                .browser_files_filter
                .iter()
                .any(|&i| self.browser_files[i].path == r.path);
            if !shown {
                self.ui.rename = None;
            }
        }
    }

    /// The rows the Files panel shows, in order: the listing's, or while
    /// Deep search results stand in for it, the files and folders found
    /// that the Search box doesn't hide (as [ui::deep_search_results] shows
    /// them).
    pub fn shown_files(&self) -> Vec<&Path> {
        match &self.deep_search {
            Some(search) => {
                let needle = self.ui.files_search.to_lowercase();
                search
                    .hits
                    .iter()
                    .filter(|hit| {
                        needle.is_empty()
                            || search
                                .rel(&hit.path)
                                .to_string_lossy()
                                .to_lowercase()
                                .contains(&needle)
                    })
                    .map(|hit| hit.path.as_path())
                    .collect()
            }
            None => self
                .ui
                .browser_files_filter
                .iter()
                .map(|&i| self.browser_files[i].path.as_path())
                .collect(),
        }
    }

    /// The selected Files rows, in the order they're shown.
    pub fn selected_paths(&self) -> Vec<PathBuf> {
        self.shown_files()
            .into_iter()
            .filter(|p| self.selection.paths.contains(*p))
            .map(Path::to_path_buf)
            .collect()
    }

    /// Select just the Files-panel row for `path` and read its details, as
    /// a plain click does. Leaves nothing selected if `path` isn't shown
    /// (see [Self::shown_files]).
    pub fn select_file(&mut self, path: &Path) {
        if self.deep_search.is_some() {
            self.select_files(&[path.to_path_buf()]);

            return;
        }

        if !self
            .ui
            .browser_files_filter
            .iter()
            .any(|&i| self.browser_files[i].path == path)
        {
            self.clear_file_selection();

            return;
        }

        self.selection.anchor = Some(path.to_path_buf());
        self.selection.paths.clear();
        self.selection.paths.insert(path.to_path_buf());
        self.set_lead(Some(path));
    }

    /// Select just the Files rows for those of `paths` that are shown, the
    /// first of them leading (see [Self::selected_file]).
    pub fn select_files(&mut self, paths: &[PathBuf]) {
        let paths: Vec<PathBuf> = {
            let shown: HashSet<&Path> = self.shown_files().into_iter().collect();
            paths
                .iter()
                .filter(|p| shown.contains(p.as_path()))
                .cloned()
                .collect()
        };
        self.selection.anchor = paths.first().cloned();
        self.selection.paths = paths.iter().cloned().collect();
        self.set_lead(paths.first().map(PathBuf::as_path));
    }

    /// Add the Files row for `path` to the selection, or take it out if it's
    /// in, as Ctrl+click does. Shift+clicks then select from it.
    pub fn toggle_file(&mut self, path: &Path) {
        self.selection.anchor = Some(path.to_path_buf());
        if self.selection.paths.remove(path) {
            // The lead must be selected, so the first row left takes over.
            let was_lead = self.selected_file.as_ref().is_some_and(|d| d.path == path);
            if was_lead {
                let next = self.selected_paths().into_iter().next();
                self.set_lead(next.as_deref());
            } else {
                self.refresh_summary();
            }
        } else if self.shown_files().contains(&path) {
            self.selection.paths.insert(path.to_path_buf());
            self.set_lead(Some(path));
        }
    }

    /// Select the Files rows from the anchor (see [FileSelection::anchor])
    /// to `path`, leading with `path`, as Shift+click does. With `add`
    /// (Ctrl+Shift+click), they're added to what's selected already;
    /// otherwise they replace it.
    pub fn select_range(&mut self, path: &Path, add: bool) {
        let range: Vec<PathBuf> = {
            let shown = self.shown_files();
            let Some(to) = shown.iter().position(|p| *p == path) else {
                return;
            };
            // With no anchor shown, this row becomes it.
            let from = self
                .selection
                .anchor
                .as_deref()
                .and_then(|a| shown.iter().position(|p| *p == a));
            let from = from.unwrap_or(to);
            shown[from.min(to)..=from.max(to)]
                .iter()
                .map(|p| p.to_path_buf())
                .collect()
        };
        if range.len() == 1 {
            self.selection.anchor = Some(path.to_path_buf());
        }
        if !add {
            self.selection.paths.clear();
        }
        self.selection.paths.extend(range);
        self.set_lead(Some(path));
    }

    /// Select every Files row shown, as Ctrl+A does. The lead stays where
    /// it was.
    pub fn select_all_files(&mut self) {
        let shown: Vec<PathBuf> = self
            .shown_files()
            .into_iter()
            .map(Path::to_path_buf)
            .collect();
        let lead = self
            .selected_file
            .as_ref()
            .map(|d| d.path.clone())
            .or_else(|| shown.first().cloned());
        if self.selection.anchor.is_none() {
            self.selection.anchor = lead.clone();
        }
        self.selection.paths = shown.into_iter().collect();
        self.set_lead(lead.as_deref());
    }

    /// Select no Files rows, as a click on the listing's background does.
    pub fn clear_file_selection(&mut self) {
        self.selection = FileSelection::default();
        self.selected_file = None;
        self.folder_size = None;
    }

    /// Deselect Files rows that are no longer shown, and re-read the details
    /// of the lead (or if it's gone, of the first row left) and the totals.
    fn refresh_selection(&mut self) {
        if self.selection.paths.is_empty() {
            self.set_lead(None);

            return;
        }

        let mut paths = std::mem::take(&mut self.selection.paths);
        let shown = self.shown_files();
        if paths.len() == 1 {
            paths.retain(|p| shown.contains(&p.as_path()));
        } else {
            let visible: HashSet<&Path> = shown.iter().copied().collect();
            paths.retain(|p| visible.contains(p.as_path()));
        }

        let lead = self
            .selected_file
            .as_ref()
            .map(|d| d.path.as_path())
            .filter(|p| paths.contains(*p))
            .or_else(|| shown.into_iter().find(|p| paths.contains(*p)))
            .map(Path::to_path_buf);

        self.selection.paths = paths;
        self.set_lead(lead.as_deref());
    }

    /// Make `path`, one of the selected rows, the lead (see
    /// [Self::selected_file]), reading its details, then total up the
    /// selection. A row that's vanished since it was listed is deselected.
    fn set_lead(&mut self, path: Option<&Path>) {
        self.selected_file = path.and_then(|path| match &self.deep_search {
            Some(_) => FileDetails::read_file(path),
            None => self
                .browser_files
                .iter()
                .find(|f| f.path == path)
                .and_then(FileDetails::read),
        });
        if let Some(path) = path
            && self.selected_file.is_none()
        {
            self.selection.paths.remove(path);
        }

        // A folder's total stands until another row leads or its own entries
        // change. Changes deeper down go unseen; the pane offers a redo.
        let current = match (&self.selected_file, &self.folder_size) {
            (Some(d), Some(s)) => d.path == s.path && d.modified == s.modified,
            _ => false,
        };
        if !current {
            self.folder_size = None;
        }

        self.refresh_summary();
    }

    /// Start summing up the lead folder's size for its details, replacing
    /// any earlier total.
    pub fn calculate_folder_size(&mut self, ctx: &egui::Context) {
        self.folder_size = self
            .selected_file
            .as_ref()
            .filter(|d| d.is_folder)
            .map(|d| FolderSize::start(d.path.clone(), d.modified, ctx.clone()));
    }

    /// Re-read [FileSelection::summary], which the details pane shows while
    /// more than one row is selected.
    fn refresh_summary(&mut self) {
        self.selection.summary = (self.selection.paths.len() > 1)
            .then(|| SelectionSummary::read(&self.selected_paths()));
    }

    /// Start a Deep search of the active tab's cwd for `ui.deep_search`,
    /// replacing (and stopping) any earlier one; an empty search just ends
    /// it, returning the panel to the dir listing. `ctx` is repainted as
    /// results come in. The selection is kept only if it's still shown. A
    /// search moves the dir to the top of Recent dirs.
    pub fn start_deep_search(&mut self, ctx: &egui::Context) {
        if !self.ui.deep_search.is_empty() {
            let cwd = self.cwd().to_path_buf();
            self.touch_recent_dir(&cwd);
        }
        let query = &self.ui.deep_search;
        self.deep_search = (!query.is_empty()).then(|| {
            DeepSearch::start(
                vec![self.cwd().to_path_buf()],
                query,
                self.ui.deep_search_opts,
                ctx.clone(),
            )
        });
        self.ui.deep_search_edited = None;
        self.ui.rename = None;
        self.refresh_selection();
    }

    /// Swap the name of the listed entry at `path` for an edit box holding
    /// it: in its row, or with `in_details`, in the details pane. A rename
    /// in progress is applied first.
    pub fn start_rename(&mut self, path: &Path, in_details: bool) {
        self.commit_rename();
        self.ui.rename = self
            .browser_files
            .iter()
            .find(|f| f.path == path)
            .map(|f| FileRename {
                path: f.path.clone(),
                name: f.disp_name.clone(),
                in_details,
                focused: false,
            });
    }

    /// Finish an in-place rename, applying the edited name. A blank or
    /// unchanged name leaves the entry as it was; a failure is reported in
    /// the output pane. The renamed entry stays selected if it was, and its
    /// dir moves to the top of Recent dirs.
    pub fn commit_rename(&mut self) {
        let Some(r) = self.ui.rename.take() else {
            return;
        };
        if r.name.trim().is_empty() {
            return;
        }
        match crate::files::rename_entry(&r.path, &r.name) {
            Ok(new_path) if new_path != r.path => {
                let selected = self
                    .selected_file
                    .as_ref()
                    .is_some_and(|d| d.path == r.path);
                self.refresh_browser_files();
                if selected {
                    self.select_file(&new_path);
                }
                if let Some(dir) = new_path.parent() {
                    self.touch_recent_dir(dir);
                }
            }
            Ok(_) => {}
            Err(e) => self.push_out(
                format!("rename: can't rename {}: {e}", r.path.display()),
                OutType::StdErr,
            ),
        }
    }

    /// Start naming a new folder (`folder`) or empty file for the Files
    /// panel's dir, in an edit box above the listing (see
    /// `ui::create_box`). A rename in progress is applied first.
    pub fn start_create(&mut self, folder: bool) {
        self.commit_rename();
        self.ui.create = Some(FileCreate {
            folder,
            name: String::new(),
            focused: false,
        });
    }

    /// Finish naming a new folder or file, making it in the Files panel's
    /// dir as `mkdir` or `touch` would (see [crate::files::create_entry]). A
    /// blank name makes nothing; a failure is reported in the output pane.
    /// The new entry is selected, and its dir moves to the top of Recent
    /// dirs.
    pub fn commit_create(&mut self) {
        let Some(c) = self.ui.create.take() else {
            return;
        };
        if c.name.trim().is_empty() {
            return;
        }
        let dir = self.cwd().to_path_buf();
        match crate::files::create_entry(&dir, &c.name, c.folder) {
            Ok(path) => {
                self.refresh_browser_files();
                self.select_file(&path);
                self.touch_recent_dir(&dir);
            }
            Err(e) => {
                let cmd = if c.folder { "mkdir" } else { "touch" };
                self.push_out(
                    format!(
                        "{cmd}: can't create {}: {e}",
                        dir.join(c.name.trim()).display()
                    ),
                    OutType::StdErr,
                );
            }
        }
    }

    /// Put the selected Files rows on the OS clipboard, to be copied (or
    /// with `cut`, moved) wherever they're pasted: here, or in the OS file
    /// manager. Their dir moves to the top of Recent dirs.
    pub fn copy_selected(&mut self, cut: bool) {
        self.copy_paths(self.selected_paths(), cut);
    }

    /// [Self::copy_selected] for `paths`.
    pub fn copy_paths(&mut self, paths: Vec<PathBuf>, cut: bool) {
        let Some(first) = paths.first() else {
            return;
        };
        if let Some(dir) = first.parent() {
            self.touch_recent_dir(dir);
        }
        let content = clipboard::Content::Files {
            paths: paths.clone(),
            cut,
        };
        self.ui.clipboard.sys.set(content.clone());
        self.ui.clipboard.history.record(content);
        if let Err(e) = clipboard::set_files(&paths, cut) {
            let cmd = if cut { "cut" } else { "copy" };
            self.push_out(format!("{cmd}: {e}"), OutType::StdErr);
        }
    }

    /// Copy the files on the OS clipboard into the folder `dest`, or move
    /// them if they were cut. Runs in the background; [Self::pump_paste]
    /// picks up the outcome. Refused while an earlier paste is still going.
    /// Names already taken there are asked about first (see [PasteConflict]).
    /// The cwd moves to the top of Recent dirs.
    pub fn paste_files(&mut self, dest: PathBuf, ctx: &egui::Context) {
        if self.file_op_busy() {
            self.push_out(
                "paste: wait for the file operation in progress to finish",
                OutType::StdErr,
            );
            return;
        }
        match clipboard::get_files() {
            Ok(Some((srcs, cut))) => {
                // Files the watcher already knows keep their entry's time.
                let content = clipboard::Content::Files {
                    paths: srcs.clone(),
                    cut,
                };
                if !self.ui.clipboard.sys.holds(&content) {
                    self.ui.clipboard.sys.set(content.clone());
                    self.ui.clipboard.history.record(content);
                }
                let cwd = self.cwd().to_path_buf();
                self.touch_recent_dir(&cwd);
                self.start_paste(srcs, dest, cut, ctx);
            }
            Ok(None) => self.push_out(
                "paste: there are no files on the clipboard",
                OutType::StdErr,
            ),
            Err(e) => self.push_out(format!("paste: {e}"), OutType::StdErr),
        }
    }

    /// Move (or with `copy`, copy) `srcs` into the folder `dest`, as dropping
    /// Files rows on a folder does. Runs in the background like a paste
    /// ([Self::pump_paste] picks up the outcome too), so it's refused while
    /// one is going, and asks about names already taken there in the same
    /// way. Dropping a folder on itself does nothing. The cwd moves to the
    /// top of Recent dirs.
    pub fn drop_files(&mut self, srcs: &[PathBuf], dest: &Path, copy: bool, ctx: &egui::Context) {
        if self.file_op_busy() {
            let what = if copy { "copy" } else { "move" };
            self.push_out(
                format!("{what}: wait for the file operation in progress to finish"),
                OutType::StdErr,
            );
            return;
        }
        let srcs: Vec<PathBuf> = srcs.iter().filter(|p| *p != dest).cloned().collect();
        if srcs.is_empty() {
            return;
        }
        let cwd = self.cwd().to_path_buf();
        self.touch_recent_dir(&cwd);
        self.start_paste(srcs, dest.to_path_buf(), !copy, ctx);
    }

    /// Whether a paste, drop, delete or compress is under way, or waiting on
    /// the user, so another can't start.
    pub fn file_op_busy(&self) -> bool {
        self.paste.is_some()
            || self.deleting.is_some()
            || self.zip_job.is_some()
            || self.ui.paste_conflict.is_some()
    }

    /// Copy (or with `moving`, move) `srcs` into `dest` in the background,
    /// unless some of their names are taken there: then hold it in
    /// `ui.paste_conflict` for the user to say what to do about them first
    /// (see [Self::resolve_paste_conflict]).
    pub fn start_paste(
        &mut self,
        srcs: Vec<PathBuf>,
        dest: PathBuf,
        moving: bool,
        ctx: &egui::Context,
    ) {
        let clashes = clipboard::paste_conflicts(&srcs, &dest);
        if clashes.is_empty() {
            self.paste = Some(Paste::start(srcs, dest, moving, false, ctx.clone()));
        } else {
            self.ui.paste_conflict = Some(PasteConflict {
                srcs,
                dest,
                moving,
                clashes,
            });
        }
    }

    /// Carry on with the paste held in `ui.paste_conflict` as `choice` says,
    /// or with `None`, drop it.
    pub fn resolve_paste_conflict(&mut self, choice: Option<OnConflict>, ctx: &egui::Context) {
        let Some(PasteConflict {
            mut srcs,
            dest,
            moving,
            clashes,
        }) = self.ui.paste_conflict.take()
        else {
            return;
        };
        let Some(choice) = choice else {
            return;
        };

        if choice == OnConflict::Skip {
            srcs.retain(|s| !clashes.contains(s));
        }
        if !srcs.is_empty() {
            let replace = choice == OnConflict::Replace;
            self.paste = Some(Paste::start(srcs, dest, moving, replace, ctx.clone()));
        }
    }

    /// Once a paste (or drop) has finished: report what failed, re-read the
    /// listing, and select what was pasted, if it's here. Pasted cut files
    /// are taken off the clipboard, since they've moved. Called every frame.
    pub fn pump_paste(&mut self) {
        let Some(results) = self.paste.as_mut().and_then(Paste::try_finish) else {
            return;
        };
        let paste = self.paste.take().unwrap();
        let mut pasted = Vec::new();
        let mut moved = Vec::new();
        for (src, r) in paste.srcs.iter().zip(results) {
            match r {
                Ok(path) => {
                    if paste.moving && *src != path {
                        moved.push(src.clone());
                    }
                    pasted.push(path);
                }
                Err(e) => self.push_out(format!("paste: {e}"), OutType::StdErr),
            }
        }
        self.ui.clipboard.history.forget_paths(&moved);
        // Even a partial move makes the old OS file list unsafe to reuse.
        if !moved.is_empty() {
            clipboard::clear_if_holds(&paste.srcs);
        }
        self.refresh_browser_files();
        // What's dropped in a subfolder isn't here to select, so the
        // selection is left as it is.
        let here: Vec<PathBuf> = {
            let shown: HashSet<&Path> = self.shown_files().into_iter().collect();
            pasted
                .into_iter()
                .filter(|p| shown.contains(p.as_path()))
                .collect()
        };
        if !here.is_empty() {
            self.select_files(&here);
        }
    }

    /// Capture the selection before showing the confirmation dialog.
    pub fn request_delete_selected(&mut self) {
        if self.paste.is_some() || self.deleting.is_some() || self.ui.delete_pending.is_some() {
            return;
        }
        self.commit_rename();
        let paths = self.selected_paths();
        if !paths.is_empty() {
            self.ui.delete_pending = Some(paths);
        }
    }

    /// Move only the paths captured by the confirmation to the system trash.
    pub fn confirm_delete(&mut self, ctx: &egui::Context) {
        if self.paste.is_some() || self.deleting.is_some() {
            return;
        }
        if let Some(paths) = self.ui.delete_pending.take() {
            self.deleting = Some(Delete::start(paths, ctx.clone()));
        }
    }

    /// Refresh the listing and clipboard after trashing, keeping failed rows
    /// selected so they can be retried. Called every frame, even if hidden.
    pub fn pump_delete(&mut self, ctx: &egui::Context) {
        let Some(operation) = &mut self.deleting else {
            return;
        };
        let Some(results) = operation.try_finish() else {
            ctx.request_repaint_after(std::time::Duration::from_millis(50));
            return;
        };
        let operation = self.deleting.take().unwrap();
        let mut deleted = Vec::new();
        for (path, result) in operation.paths.into_iter().zip(results) {
            match result {
                Ok(()) => deleted.push(path),
                Err(e) => {
                    self.push_out(format!("delete: {}: {e}", path.display()), OutType::StdErr)
                }
            }
        }
        self.ui.clipboard.history.forget_paths(&deleted);
        if let Ok(Some((held, _))) = clipboard::get_files()
            && held
                .iter()
                .any(|p| deleted.iter().any(|d| p.starts_with(d)))
        {
            clipboard::clear_if_holds(&held);
        }
        // Search results can still contain a deleted path; explicitly remove
        // those selections before refreshing or restarting the search.
        self.selection
            .paths
            .retain(|p| !deleted.iter().any(|d| p.starts_with(d)));
        if self.deep_search.is_some() {
            self.start_deep_search(ctx);
        }
        self.refresh_browser_files();
    }

    /// Compress the selected Files rows into a zip archive in the Files
    /// panel's dir, named after the lead row (see [ZipJob::compress]). Runs
    /// in the background; [Self::pump_zip_job] picks up the outcome. The
    /// dir moves to the top of Recent dirs.
    pub fn compress_selected(&mut self, ctx: &egui::Context) {
        if self.file_op_busy() {
            self.push_out(
                "zip: wait for the file operation in progress to finish",
                OutType::StdErr,
            );
            return;
        }

        self.commit_rename();
        let paths = self.selected_paths();
        let lead = self.selected_file.as_ref().map(|d| d.path.clone());
        let Some(lead) = lead.or_else(|| paths.first().cloned()) else {
            return;
        };

        let dir = self.cwd().to_path_buf();
        self.touch_recent_dir(&dir);
        self.zip_job = Some(ZipJob::compress(paths, dir, &lead, ctx.clone()));
    }

    /// Extract the zip archive at `path` into a new folder beside it (see
    /// [ZipJob::extract]). Runs in the background, as
    /// [Self::compress_selected] does. The cwd moves to the top of Recent
    /// dirs.
    pub fn extract_zip(&mut self, path: PathBuf, ctx: &egui::Context) {
        if self.file_op_busy() {
            self.push_out(
                "unzip: wait for the file operation in progress to finish",
                OutType::StdErr,
            );
            return;
        }

        let cwd = self.cwd().to_path_buf();
        self.touch_recent_dir(&cwd);
        self.zip_job = Some(ZipJob::extract(path, ctx.clone()));
    }

    /// Once a compress or extract has finished: report a failure (unless
    /// aborted), or re-read the listing and select what it made. As in
    /// Explorer, a new archive is then renamed in place, if the Files panel
    /// still has the keyboard. Called every frame.
    pub fn pump_zip_job(&mut self) {
        let Some(result) = self.zip_job.as_mut().and_then(ZipJob::try_finish) else {
            return;
        };
        let job = self.zip_job.take().unwrap();
        let extracting = job.extracting;

        let path = match result {
            Ok(path) => path,
            Err(_) if job.aborted() => {
                // The partial archive or folder may have been listed.
                self.refresh_browser_files();
                return;
            }
            Err(e) => {
                let cmd = if extracting { "unzip" } else { "zip" };
                self.push_out(format!("{cmd}: {e}"), OutType::StdErr);
                return;
            }
        };

        self.refresh_browser_files();
        // Not while Deep search results stand in for the listing.
        if self.shown_files().contains(&path.as_path()) {
            self.select_file(&path);
            if !extracting && self.ui.files_active {
                self.start_rename(&path, false);
            }
        }
    }

    /// Snapshot of the active tab's recall cursors. Returned by value so
    /// callers can build a prompt string without holding a borrow on
    /// `self.ui.history_nav`.
    pub fn active_nav_cursors(&self) -> (Option<usize>, Option<usize>) {
        let n = &self.ui.history_nav[self.ui.active_tab];
        (n.his_cursor, n.cd_cursor)
    }

    /// Write the state file shared with the CLI, taking in what a CLI saved
    /// there since. The GUI's settings and layout aren't in it; see [prefs].
    pub fn save(&mut self) -> io::Result<()> {
        // Persist the current tab layout (each tab's cwd, in order, plus the
        // active index) so reopening the GUI restores the same tabs.
        // A WSL tab in a drive's dir as its distro has it, `/mnt/c`, so it
        // comes back in WSL.
        let paths = (0..self.cwd.len())
            .map(|i| match Here::of(&self.cwd[i], self.wsl[i].as_deref()) {
                Some(here) => wsl::unc(&here.distro, &here.linux),
                None => self.cwd[i].clone(),
            })
            .collect();
        let open_tabs = OpenTabs {
            paths,
            active: self.ui.active_tab,
        };
        let gui = save_data::GuiOnly {
            open_tabs: &open_tabs,
            bookmark_order: &self.bookmark_order,
            clipboard: &self.ui.clipboard.history.entries,
            scratchpad: &self.ui.scratchpad.text,
            rust_target_roots: &self.rust_target_roots,
        };
        let ours = save_data::Ours {
            bookmarks: &mut self.dir_bookmarks,
            recent_dirs: &mut self.recent_dirs,
            file_bookmarks: &mut self.file_bookmarks,
            recent_files: &mut self.recent_files,
            history: &mut self.history,
            remote_terminals: &mut self.remote_terminals,
            clone_roots: &mut self.clone_roots,
        };
        let changed = save_data::save(&mut self.saved, ours, Some(gui), &self.state_path)?;
        self.state_seen = modified(&self.state_path);

        if changed {
            self.refresh_shared();
        }

        Ok(())
    }

    /// Takes in what a CLI saved to the state file since we last read or
    /// wrote it. Cheap when it hasn't changed.
    pub fn sync_saved(&mut self) {
        let modified = modified(&self.state_path);
        if modified == self.state_seen {
            return;
        }

        self.state_seen = modified;
        let ours = save_data::Ours {
            bookmarks: &mut self.dir_bookmarks,
            recent_dirs: &mut self.recent_dirs,
            file_bookmarks: &mut self.file_bookmarks,
            recent_files: &mut self.recent_files,
            history: &mut self.history,
            remote_terminals: &mut self.remote_terminals,
            clone_roots: &mut self.clone_roots,
        };

        if let Ok(true) = save_data::sync(&mut self.saved, ours, &self.state_path) {
            self.refresh_shared();
        }
    }

    /// Rebuild what's derived from the lists shared with the CLI.
    fn refresh_shared(&mut self) {
        self.clear_input_hint();
        self.refresh_all_filters();
        self.refresh_cmd_colors();
    }

    /// Adjust the terminal-pane font size by `delta` points, clamped to a
    /// sane range. Wired to the "CLI font size" drag control on the tab
    /// strip.
    pub fn adjust_font_size(&mut self, delta: f32) {
        self.font_size = (self.font_size + delta).clamp(ui::MIN_FONT_SIZE, ui::MAX_FONT_SIZE);
    }

    /// As [Self::adjust_font_size], for the side panels' "GUI font size".
    pub fn adjust_gui_font_size(&mut self, delta: f32) {
        self.gui_font_size =
            (self.gui_font_size + delta).clamp(ui::MIN_FONT_SIZE, ui::MAX_FONT_SIZE);
    }

    /// Step how many directory levels the path colors take to go from
    /// purple to yellow (see [path_color::depth_levels]) by `delta`. Wired
    /// to the "Dir color depth" control in the Settings window.
    pub fn adjust_dir_color_depth(&mut self, delta: i32) {
        let cur = path_color::depth_levels();
        let next = (cur as i32 + delta).clamp(
            path_color::MIN_DEPTH_LEVELS as i32,
            path_color::MAX_DEPTH_LEVELS as i32,
        ) as u8;
        path_color::set_depth_levels(next);
    }

    pub fn load(path: PathBuf) -> io::Result<Self> {
        let state_seen = modified(&path);
        let loaded = save_data::load_state(&path)?;
        let saved = loaded.shared();

        // Restore the saved tabs. Drop any whose directory no longer exists
        // (it may have been deleted or renamed since the last run); if none
        // remain — or the file predates the feature — fall back to a single
        // tab at the current directory.
        // A WSL tab in a drive's dir is saved as the distro has it (see
        // [Self::save]).
        let (mut cwd, mut wsl): (Vec<PathBuf>, Vec<Option<String>>) = loaded
            .open_tabs
            .paths
            .into_iter()
            .map(|p| (wsl::fs_path(&p), wsl::split(&p).map(|(d, _)| d)))
            .filter(|(p, _)| p.is_dir())
            .unzip();
        if cwd.is_empty() {
            cwd.push(env::current_dir().unwrap_or_default());
            wsl.push(None);
        }

        // Clamp the saved active index to the (possibly shrunken) tab list and
        // point the process at that tab's cwd so the first command and the
        // initial file listing match the selected tab.
        let active_tab = loaded.open_tabs.active.min(cwd.len() - 1);
        let _ = env::set_current_dir(&cwd[active_tab]);

        let n = cwd.len();
        let branch = cwd.iter().map(|c| tab_branch(c)).collect();

        let mut ui = StateUi::default();
        ui.active_tab = active_tab;
        ui.cli_input = vec![String::new(); n];
        ui.queued_lines = vec![VecDeque::new(); n];
        ui.out = (0..n).map(|_| Output::default()).collect();
        ui.history_nav = (0..n).map(|_| NavState::new()).collect();
        ui.nav_back = (0..n).map(|_| Vec::new()).collect();
        ui.nav_forward = (0..n).map(|_| Vec::new()).collect();
        ui.clipboard.history = clipboard::History::from_saved(loaded.clipboard);
        ui.scratchpad.text = loaded.scratchpad;
        // The OS clipboard most likely still holds the newest entry. Saying
        // so means the watcher's first look doesn't record it again with a
        // new time; if it holds something else, the watcher corrects this.
        if let Some(newest) = ui.clipboard.history.entries.first() {
            ui.clipboard.sys.set(newest.content.clone());
        }

        let mut s = Self {
            ui,
            home: get_home(),
            history: loaded.history,
            cmd_colors: CmdColors::default(),
            cwd,
            dir_bookmarks: loaded.bookmarks,
            bookmark_types: HashMap::new(),
            recent_dirs: loaded.recent_dirs,
            file_bookmarks: loaded.file_bookmarks,
            recent_files: loaded.recent_files,
            remote_terminals: loaded.remote_terminals,
            clone_roots: loaded.clone_roots,
            rust_target_roots: loaded.rust_target_roots,
            remote: (0..n).map(|_| None).collect(),
            wsl,
            running: (0..n).map(|_| None).collect(),
            browser_files: Vec::new(),
            browser_dir: PathBuf::new(),
            dir_watch: DirWatch::default(),
            selected_file: None,
            folder_size: None,
            selection: FileSelection::default(),
            project: Project::default(),
            project_root: None,
            file_preview: ImagePreview::default(),
            deep_search: None,
            paste: None,
            deleting: None,
            zip_job: None,
            state_path: path,
            saved,
            state_seen,
            branch,
            git_branches: None,
            // The settings are applied later, from eframe's storage (see
            // [prefs::load]).
            font_size: ui::DEFAULT_FONT_SIZE,
            gui_font_size: ui::DEFAULT_GUI_FONT_SIZE,
            bookmark_label_len: ui::dirs::DEFAULT_DIR_LABEL_LEN,
            recent_dir_label_len: ui::dirs::DEFAULT_DIR_LABEL_LEN,
            file_name_len: ui::DEFAULT_FILE_NAME_LEN,
            bookmark_names: true,
            recent_dir_names: true,
            bookmark_sort: ui::dirs::DEFAULT_BOOKMARK_SORT,
            bookmark_order: loaded.bookmark_order,
            bookmark_visits: Vec::new(),
            cmd_history_show_dir: false,
            file_viewers: FileViewers::default(),
            path_panel: PathPanel::default(),
            egui_ctx: None,
            main_window: None,
            wsl_opening: None,
        };
        s.refresh_all_filters();
        s.refresh_cmd_colors();
        s.refresh_browser_files();
        Ok(s)
    }

    /// Active tab's cwd. Always valid: we maintain at least one tab.
    pub fn cwd(&self) -> &Path {
        &self.cwd[self.ui.active_tab]
    }

    pub fn push_out(&mut self, text: impl Into<String>, type_: OutType) {
        self.push_out_to(self.ui.active_tab, text, type_);
    }

    /// Empty the active tab's output pane, as `clear` does in a terminal.
    pub fn clear_out(&mut self) {
        let i = self.ui.active_tab;
        // A running command notices on its own (see `term::Term`).
        self.ui.out[i].clear();
        if let Some(live) = self.remote[i].as_mut().and_then(Remote::live_mut) {
            live.out_cleared();
        }
    }

    /// [Self::push_out] to tab `i`, which needn't be the active one.
    pub fn push_out_to(&mut self, i: usize, text: impl Into<String>, type_: OutType) {
        self.ui.out[i].push(&text.into(), type_);
    }

    /// Open a new tab inheriting the active tab's cwd. Switches focus to it.
    pub fn add_tab(&mut self) {
        let i = self.ui.active_tab;
        let tab = DetachedTab::new(
            self.cwd.len(),
            self.cwd().to_path_buf(),
            self.wsl[i].clone(),
        );
        // New tab inherits the active tab's branch (same cwd → same repo).
        let inherited_branch = self.branch[self.ui.active_tab].clone();
        self.insert_tab(tab, inherited_branch);

        self.refresh_cwd_history_filter();
        self.refresh_browser_files();
    }

    /// [Self::add_tab], but never in WSL, for `+`. A dir in a distro, which
    /// PowerShell can't run in, goes home.
    pub fn add_native_tab(&mut self) {
        let i = self.ui.active_tab;
        let in_distro = wsl::split(self.cwd()).is_some();

        let (cwd, branch) = match &self.home {
            Some(home) if in_distro => {
                let _ = env::set_current_dir(home);
                (home.clone(), tab_branch(home))
            }
            _ => (self.cwd().to_path_buf(), self.branch[i].clone()),
        };
        let tab = DetachedTab::new(self.cwd.len(), cwd, None);
        self.insert_tab(tab, branch);

        self.refresh_cwd_history_filter();
        self.refresh_browser_files();
    }

    /// Put `tab` into the strip at its index (clamped to the end) and make it
    /// the active tab. The caller refreshes whatever follows the cwd.
    fn insert_tab(&mut self, tab: DetachedTab, branch: Option<String>) {
        let i = tab.index.min(self.cwd.len());

        self.cwd.insert(i, tab.cwd);
        self.ui.cli_input.insert(i, tab.cli_input);
        self.ui.queued_lines.insert(i, VecDeque::new());
        self.ui.out.insert(i, tab.out);
        self.ui.history_nav.insert(i, NavState::new());
        self.ui.nav_back.insert(i, tab.nav_back);
        self.ui.nav_forward.insert(i, tab.nav_forward);
        self.branch.insert(i, branch);
        self.wsl.insert(i, tab.wsl);
        // Tabs go in local and idle; a connection isn't inherited.
        self.remote.insert(i, None);
        self.running.insert(i, None);

        self.ui.active_tab = i;
        self.ui.focus_input = true;
    }

    /// Bring back the most recently closed tab, where it was, with its
    /// output, input, and Back/Forward history. Skips any whose dir has gone
    /// since. No-op when there's none.
    pub fn reopen_closed_tab(&mut self) {
        while let Some(tab) = self.ui.closed_tabs.pop() {
            if !tab.cwd.is_dir() {
                continue;
            }
            let _ = env::set_current_dir(&tab.cwd);
            let branch = tab_branch(&tab.cwd);
            self.insert_tab(tab, branch);

            self.refresh_cwd_history_filter();
            self.refresh_browser_files();
            return;
        }
    }

    /// Open a tab in `distro`'s home. That's looked up on a thread first,
    /// since it starts the distro if it isn't running, which can take
    /// seconds; [Self::pump_wsl_opening] then opens the tab.
    pub fn open_wsl_tab(&mut self, distro: String, ctx: &egui::Context) {
        let (tx, rx) = mpsc::channel();
        let ctx = ctx.clone();
        thread::spawn(move || {
            let home = wsl::look_up_home(&distro);
            let _ = tx.send((distro, home));
            ctx.request_repaint();
        });

        self.wsl_opening = Some(rx);
    }

    /// Open the tab [Self::open_wsl_tab] asked for, once its home is known.
    pub fn pump_wsl_opening(&mut self) {
        let Some(rx) = &self.wsl_opening else {
            return;
        };
        let (distro, home) = match rx.try_recv() {
            Ok(found) => found,
            Err(TryRecvError::Empty) => return,
            Err(TryRecvError::Disconnected) => {
                self.wsl_opening = None;
                return;
            }
        };
        self.wsl_opening = None;

        let root = wsl::unc_root(&distro);
        let dir = home.map_or_else(|| root.clone(), |h| root.join(h.trim_start_matches('/')));
        self.open_dir_in_new_tab(dir);
    }

    /// Move the tab at `from` to `to`, shifting the tabs between over by one.
    /// The active tab stays active wherever it lands.
    pub fn move_tab(&mut self, from: usize, to: usize) {
        let n = self.cwd.len();
        if from >= n || to >= n || from == to {
            return;
        }

        fn shift<T>(v: &mut Vec<T>, from: usize, to: usize) {
            let item = v.remove(from);
            v.insert(to, item);
        }
        shift(&mut self.cwd, from, to);
        shift(&mut self.ui.cli_input, from, to);
        shift(&mut self.ui.queued_lines, from, to);
        shift(&mut self.ui.out, from, to);
        shift(&mut self.ui.history_nav, from, to);
        shift(&mut self.ui.nav_back, from, to);
        shift(&mut self.ui.nav_forward, from, to);
        shift(&mut self.branch, from, to);
        shift(&mut self.wsl, from, to);
        shift(&mut self.remote, from, to);
        shift(&mut self.running, from, to);

        self.ui.active_tab = moved_tab_index(self.ui.active_tab, from, to);
    }

    /// Close a tab, keeping it for [Self::reopen_closed_tab]. No-op if it's
    /// the last remaining one (we keep at least one tab open so the
    /// invariant holds).
    pub fn close_tab(&mut self, idx: usize) {
        if self.cwd.len() <= 1 || idx >= self.cwd.len() {
            return;
        }
        let closed = DetachedTab {
            index: idx,
            cwd: self.cwd.remove(idx),
            cli_input: self.ui.cli_input.remove(idx),
            out: self.ui.out.remove(idx),
            nav_back: self.ui.nav_back.remove(idx),
            nav_forward: self.ui.nav_forward.remove(idx),
            wsl: self.wsl.remove(idx),
        };
        self.ui.history_nav.remove(idx);
        self.ui.queued_lines.remove(idx);
        self.branch.remove(idx);
        // Tear down any SSH session attached to the closed tab.
        if let Some(Remote::Live(live)) = self.remote.remove(idx) {
            live.session.disconnect();
        }
        // Dropping a command still running there stops it.
        self.running.remove(idx);

        let closed_tabs = &mut self.ui.closed_tabs;
        closed_tabs.push(closed);
        if closed_tabs.len() > CLOSED_TABS_MAX {
            closed_tabs.remove(0);
        }
        // Preserve reopen/navigation history, but release older snapshots'
        // scrollback once their combined allocation exceeds the byte budget.
        trim_closed_output(closed_tabs);

        if self.ui.active_tab >= self.cwd.len() {
            self.ui.active_tab = self.cwd.len() - 1;
        } else if idx < self.ui.active_tab {
            self.ui.active_tab -= 1;
        }

        let cwd = self.cwd().to_path_buf();
        let _ = env::set_current_dir(&cwd);

        self.refresh_cwd_history_filter();
        // Branch may have moved on if the closed tab ran a checkout while
        // hidden, or if the newly active tab is in a different repo.
        self.refresh_branch();
        self.refresh_browser_files();
    }

    pub fn select_tab(&mut self, idx: usize) {
        if idx >= self.cwd.len() || idx == self.ui.active_tab {
            return;
        }

        self.ui.active_tab = idx;
        let cwd = self.cwd().to_path_buf();
        let _ = env::set_current_dir(&cwd);

        self.refresh_cwd_history_filter();
        self.refresh_branch();
        self.refresh_browser_files();

        self.ui.focus_input = true;
    }

    /// Rebuild every cached filter. Used right after construction (so the
    /// first frame already has populated filter lists) and as a convenience
    /// when we don't know which list just changed.
    pub fn refresh_all_filters(&mut self) {
        self.refresh_bookmarks_filter();
        self.refresh_recent_dirs_filter();
        self.refresh_history_filter();
        self.refresh_cwd_history_filter();
    }

    /// History indices restricted to the active tab's cwd, then narrowed by
    /// the cwd-history search box.
    pub fn refresh_cwd_history_filter(&mut self) {
        let cwd = self.cwd().to_path_buf();
        let needle = self.ui.cwd_history_search.to_lowercase();

        self.ui.cwd_history_filter = self
            .history
            .iter()
            .enumerate()
            .filter(|(_, h)| h.dir == cwd)
            .filter(|(_, h)| needle.is_empty() || h.text.to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect();
    }

    /// Put the bookmarks in the Bookmarks panel's order (see
    /// [ui::dirs::sort_bookmarks]), then narrow them by case-insensitive
    /// substring match against each one's full rendered path. Empty search
    /// matches everything.
    pub fn refresh_bookmarks_filter(&mut self) {
        // A removed bookmark leaves the custom order too, so adding it again
        // puts it last, as for any new one.
        let bookmarks = Bookmarks {
            dirs: &self.dir_bookmarks,
            files: &self.file_bookmarks,
        };
        let listed = |p: &Path| bookmarks.contains(p, true) || bookmarks.contains(p, false);
        self.bookmark_order.retain(|p| listed(p));
        self.bookmark_visits.retain(|p| listed(p));
        self.bookmark_types
            .retain(|p, _| bookmarks.contains(p, true));

        self.ui.bookmarks_sorted = ui::dirs::sort_bookmarks(
            bookmarks,
            self.bookmark_sort,
            &self.bookmark_order,
            &self.bookmark_visits,
        );

        let needle = self.ui.bookmarks_search.to_lowercase();

        self.ui.bookmarks_filter = self
            .ui
            .bookmarks_sorted
            .iter()
            .enumerate()
            .filter(|(_, r)| {
                bookmarks
                    .path(r.item.entry)
                    .is_some_and(|p| path_contains(p, &needle))
            })
            .map(|(pos, _)| pos)
            .collect();
    }

    pub fn bookmark_type(&self, path: &Path) -> DirType {
        self.bookmark_types.get(path).copied().unwrap_or_default()
    }

    /// The bookmark the Bookmarks panel shows as number `n`.
    pub fn bookmark_at(&self, n: usize) -> Option<SavedEntry> {
        self.ui.bookmarks_sorted.get(n).map(|r| r.item.entry)
    }

    /// Mark `path` as the most recently visited bookmark, if it's one.
    fn record_bookmark_visit(&mut self, path: &Path) {
        if !self.bookmarks().entries().any(|(_, p)| p == path) {
            return;
        }

        self.bookmark_visits.retain(|p| p != path);
        self.bookmark_visits.push(path.to_path_buf());
        self.refresh_bookmarks_filter();
    }

    /// Remove a bookmark, returning its path. Not saved.
    pub fn remove_bookmark(&mut self, entry: SavedEntry) -> Option<PathBuf> {
        let (list, i) = match entry {
            SavedEntry::Dir(i) => (&mut self.dir_bookmarks, i),
            SavedEntry::File(i) => (&mut self.file_bookmarks, i),
        };
        if i >= list.len() {
            return None;
        }

        let path = list.remove(i);
        self.clear_input_hint();
        self.refresh_bookmarks_filter();

        Some(path)
    }

    /// Order the Bookmarks panel by `sort`.
    pub fn set_bookmark_sort(&mut self, sort: BookmarkSort) {
        self.bookmark_sort = sort;
        self.refresh_bookmarks_filter();
    }

    /// Move the bookmark the Bookmarks panel shows as number `from` to `to`,
    /// as dragging it there in Custom order does, and persist the new order.
    pub fn move_bookmark(&mut self, from: usize, to: usize) {
        let mut order: Vec<PathBuf> = self
            .ui
            .bookmarks_sorted
            .iter()
            .filter_map(|r| self.bookmarks().path(r.item.entry))
            .map(Path::to_path_buf)
            .collect();
        if from >= order.len() || to >= order.len() || from == to {
            return;
        }

        let path = order.remove(from);
        order.insert(to, path);
        self.bookmark_order = order;

        self.refresh_bookmarks_filter();
        let _ = self.save();
    }

    /// List the recent dirs and files that match the search, newest first.
    pub fn refresh_recent_dirs_filter(&mut self) {
        let needle = self.ui.recent_dirs_search.to_lowercase();

        let dirs = self.recent_dirs.iter().enumerate();
        let files = self.recent_files.iter().enumerate();
        let mut rows: Vec<_> = dirs
            .map(|(i, r)| (SavedEntry::Dir(i), r))
            .chain(files.map(|(i, r)| (SavedEntry::File(i), r)))
            .filter(|(_, r)| path_contains(&r.path, &needle))
            .collect();

        // On a tie, a file goes above the dir it was opened in.
        rows.sort_by_key(|(_, r)| r.dt);
        self.ui.recent_dirs_filter = rows.into_iter().rev().map(|(entry, _)| entry).collect();
    }

    /// Move `dir` to the top of Recent dirs, adding it if it isn't there yet.
    /// Done for the dir a command runs in (see `run_command`), and by
    /// [Self::touch_recent_dir]. Not saved.
    pub fn record_recent_dir(&mut self, dir: &Path) {
        self.recent_dirs.retain(|r| r.path != dir);
        self.recent_dirs.push(RecentPath {
            path: dir.to_path_buf(),
            dt: Timestamp::now(),
        });
        self.refresh_recent_dirs_filter();
    }

    /// [Self::record_recent_dir] and save, for a dir something was done in
    /// from the Files panel: a file opened, copied, renamed or pasted there,
    /// a Deep search of it, or it bookmarked or shown in the OS file manager.
    /// Just passing through a dir doesn't count, so Recent dirs isn't
    /// cluttered with every dir browsed on the way.
    pub fn touch_recent_dir(&mut self, dir: &Path) {
        self.record_recent_dir(dir);
        let _ = self.save();
    }

    /// Move `file` to the top of the recent files, as it's opened. Not saved.
    fn record_recent_file(&mut self, file: PathBuf) {
        self.recent_files.retain(|r| r.path != file);
        self.record_bookmark_visit(&file);
        self.recent_files.push(RecentPath {
            path: file,
            dt: Timestamp::now(),
        });

        let extra = self.recent_files.len().saturating_sub(MAX_RECENT_FILES);
        self.recent_files.drain(..extra);

        self.clear_input_hint();
        self.refresh_recent_dirs_filter();
    }

    /// [Self::record_recent_file] and save, for a file opened from the Files
    /// panel in another program. Not for a program itself: it's run, not
    /// opened.
    pub fn touch_recent_file(&mut self, file: &Path) {
        if files::is_executable_path(file) && !can_view(file) {
            return;
        }

        self.record_recent_file(file.to_path_buf());
        let _ = self.save();
    }

    /// Show the file viewer window, and take in what was done there: files
    /// opened, and bookmarks toggled.
    pub fn show_file_viewers(&mut self, ctx: &egui::Context) {
        self.file_viewers.show(ctx);

        let (opened, toggled) = self.file_viewers.take_changes();
        if !opened.is_empty() {
            for file in opened {
                self.record_recent_file(file);
            }
            let _ = self.save();
        }
        for file in toggled {
            let msg = self.toggle_file_bookmark(file.clone());
            self.push_out(msg, OutType::StdOut);
            // Bookmarking the file you're viewing counts as a visit.
            self.record_bookmark_visit(&file);
        }

        self.file_viewers.set_saved_files(ctx, self.saved_files());
    }

    /// Re-assign the history panels' command colors after `history`
    /// changes. See [CmdColors].
    pub fn refresh_cmd_colors(&mut self) {
        self.cmd_colors = CmdColors::new(self.history.iter().rev().map(|h| h.text.as_str()));
    }

    /// Searches just the command text (not the dir) — that's what the user
    /// typically remembers when re-running.
    pub fn refresh_history_filter(&mut self) {
        let needle = self.ui.history_search.to_lowercase();

        self.ui.history_filter = self
            .history
            .iter()
            .enumerate()
            .filter(|(_, h)| needle.is_empty() || h.text.to_lowercase().contains(&needle))
            .map(|(i, _)| i)
            .collect();
    }

    /// Toggle the current dir in the bookmark list. Returns the message we
    /// surfaced to the user, so callers can echo it into the output pane.
    pub fn toggle_bookmark_cwd(&mut self) -> String {
        self.toggle_bookmark(self.cwd().to_path_buf())
    }

    /// Toggle `dir` in the bookmark list, as the Files and Recent dirs ★
    /// buttons do. Returns the message, as [Self::toggle_bookmark_cwd] does.
    pub fn toggle_bookmark(&mut self, dir: PathBuf) -> String {
        let msg = if let Some(pos) = self.dir_bookmarks.iter().position(|p| p == &dir) {
            self.dir_bookmarks.remove(pos);
            format!("Removed bookmark: {}", dir.display())
        } else {
            self.dir_bookmarks.push(dir.clone());
            // Bookmarking the dir you're in counts as a visit.
            if dir == self.cwd() {
                self.record_bookmark_visit(&dir);
            }

            format!("Added a bookmark: {}", dir.display())
        };

        let _ = self.save();
        self.refresh_bookmarks_filter();

        msg
    }

    /// [Self::toggle_bookmark], for a file.
    pub fn toggle_file_bookmark(&mut self, file: PathBuf) -> String {
        let msg = if let Some(pos) = self.file_bookmarks.iter().position(|p| p == &file) {
            self.file_bookmarks.remove(pos);
            format!("Removed bookmark: {}", file.display())
        } else {
            let msg = format!("Added a bookmark: {}", file.display());
            self.file_bookmarks.push(file);
            msg
        };

        self.clear_input_hint();
        let _ = self.save();
        self.refresh_bookmarks_filter();

        msg
    }

    pub fn bookmarks(&self) -> Bookmarks<'_> {
        Bookmarks {
            dirs: &self.dir_bookmarks,
            files: &self.file_bookmarks,
        }
    }

    /// What `view` and `edit` find by name.
    pub fn saved_files(&self) -> SavedFiles<'_> {
        SavedFiles {
            bookmarks: &self.file_bookmarks,
            recent: &self.recent_files,
        }
    }

    /// Walk the global history (all directories) for the active tab's input
    /// row. `up = true` moves to an older entry; `up = false` to a newer one.
    /// Delegates to [NavState::step_his] for the shared logic.
    pub fn history_nav(&mut self, up: bool) {
        let i = self.ui.active_tab;
        let live = self.ui.cli_input[i].clone();
        if let Some(text) = self.ui.history_nav[i].step_his(&self.history, up, &live) {
            self.ui.cli_input[i] = text;
        }
    }

    /// Walk recent-dirs for the active tab's input row. `left = true` moves
    /// to an older entry; `left = false` to a newer one. Loads a
    /// `cd <tilde-path>` command into the buffer so Enter goes there.
    pub fn recent_dir_nav(&mut self, left: bool) {
        let i = self.ui.active_tab;
        let live = self.ui.cli_input[i].clone();
        let home = self.home.clone();

        let result = self.ui.history_nav[i].step_cd(&self.recent_dirs, left, &live, |path| {
            format!("cd {}", crate::render_with_tilde(path, home.as_deref()))
        });

        if let Some(text) = result {
            self.ui.cli_input[i] = text;
        }
    }

    /// The Bookmarks and Recent dirs in `here`'s distro: in WSL, a Windows
    /// dir isn't one to suggest, or for `cd` to guess.
    pub fn saved_dirs_in(&self, here: &Here) -> (Vec<PathBuf>, Vec<RecentPath>) {
        let ours =
            |p: &Path| wsl::split(p).is_some_and(|(d, _)| d.eq_ignore_ascii_case(&here.distro));
        let bookmarks = self
            .dir_bookmarks
            .iter()
            .filter(|p| ours(p))
            .cloned()
            .collect();
        let recent = self
            .recent_dirs
            .iter()
            .filter(|r| ours(&r.path))
            .map(|r| RecentPath {
                path: r.path.clone(),
                dt: r.dt,
            })
            .collect();

        (bookmarks, recent)
    }

    /// What [Self::completion_sources] borrows for the active tab.
    fn completion_lists(&self) -> CompletionLists {
        let here = self.here();
        let saved = here.as_ref().map(|h| self.saved_dirs_in(h));

        CompletionLists {
            home: self.tab_home(),
            here,
            saved,
        }
    }

    /// What Tab completion and the greyed suggestion draw on, filled as the
    /// CLI fills it, from `lists`.
    fn completion_sources<'a>(&'a self, lists: &'a CompletionLists) -> CompletionSources<'a> {
        let (bookmarks, recent_dirs) = match &lists.saved {
            Some((b, r)) => (b.as_slice(), r.as_slice()),
            None => (self.dir_bookmarks.as_slice(), self.recent_dirs.as_slice()),
        };

        CompletionSources {
            cwd: self.cwd(),
            home: lists.home.as_deref(),
            bookmarks,
            recent_dirs,
            files: Some(self.saved_files()),
            clone_roots: &self.clone_roots,
            history: &self.history,
            remote: self.is_remote(),
        }
    }

    /// Complete the active input row at byte `pos`, as the CLI's Tab does
    /// (see [complete_input]): extend the word there to the candidates'
    /// shared prefix. With several candidates, the next Tab lists them, as
    /// rustyline's does. Returns where the caret goes, when the row changed.
    pub fn autocomplete_input(&mut self, pos: usize) -> Option<usize> {
        let i = self.ui.active_tab;
        let live = self.ui.cli_input[i].clone();
        let lists = self.completion_lists();
        // A Linux path, completed as Windows spells it (see [wsl::CdLine]).
        let cd = (pos == live.len())
            .then(|| wsl::CdLine::new(lists.here.as_ref(), self.cwd(), &live))
            .flatten();
        let (line, pos) = match &cd {
            Some(cd) => (cd.line.clone(), cd.line.len()),
            None => (live.clone(), pos),
        };
        let back = |text: String| match &cd {
            Some(cd) => cd.back(&text),
            None => Some(text),
        };

        let mut result = complete_input(&line, pos, &self.completion_sources(&lists))?;
        // In WSL, only what's in the distro.
        if let Some(here) = &lists.here {
            result.candidates.retain(|c| {
                let text = format!("{}{}", &line[..result.start], c.replacement);
                back(text).is_some_and(|t| wsl_cd_line(here, &live, t).is_some())
            });
        }
        let several = result.candidates.len() > 1;
        // As in rustyline, only take the shared prefix when it adds to the
        // input: case-insensitive and fuzzy candidates can share less than
        // was typed.
        let applied = apply_completion(&line, pos, &result)
            .and_then(back)
            .and_then(|text| match &lists.here {
                Some(here) => wsl_cd_line(here, &live, text),
                None => Some(text),
            })
            .filter(|text| !several || text.len() > live.len());
        let caret = match applied {
            Some(text) => {
                // Only `start..pos` was replaced.
                let caret = pos + text.len() - live.len();
                self.ui.cli_input[i] = text;
                Some(caret)
            }
            None if several && self.ui.tab_list_pending.as_deref() == Some(live.as_str()) => {
                let prompt = self.prompt(&self.ui.history_nav[i]);
                self.push_out(format!("{prompt}> {live}"), OutType::Prompt);
                self.push_out(completion::candidate_list(&result), OutType::StdOut);
                self.ui.tab_list_pending = None;
                return None;
            }
            None => None,
        };
        self.ui.tab_list_pending = several.then(|| self.ui.cli_input[i].clone());
        caret
    }

    pub fn clear_input_hint(&mut self) {
        self.ui.hint_cache = Default::default();
        self.ui.wsl_hint = None;
    }

    /// The greyed suggestion for the active input row (see
    /// [shell::input_hint]), as the CLI shows it; →, End and Ctrl+E accept
    /// it.
    pub fn input_hint(&mut self) -> Option<InputHint> {
        let live = &self.ui.cli_input[self.ui.active_tab];
        if let Some((line, cwd, hint)) = &self.ui.wsl_hint
            && line == live
            && cwd == self.cwd()
        {
            return hint.clone();
        }

        // Taken out while the sources borrow the rest of `self`.
        let mut cache = std::mem::take(&mut self.ui.hint_cache);
        let lists = self.completion_lists();
        let sources = self.completion_sources(&lists);

        let Some(here) = &lists.here else {
            let hint = cache.get(live, live.len(), &sources);
            self.ui.hint_cache = cache;
            return hint;
        };

        // In WSL, a `cd` only to a dir in the distro. That's checked on disk,
        // so the answer is kept for repaints.
        let hint = match wsl::CdLine::new(Some(here), self.cwd(), live) {
            Some(cd) => cache
                .get(&cd.line, cd.line.len(), &sources)
                .and_then(|h| cd.back(&h.line)),
            None => cache.get(live, live.len(), &sources).map(|h| h.line),
        }
        .and_then(|line| wsl_cd_line(here, live, line))
        .filter(|line| self.wsl_cd_goes(here, line))
        .and_then(|line| {
            let display = match line.strip_prefix(live.as_str()) {
                Some(rest) => rest.to_owned(),
                None => {
                    let arg = ["cd ", "view ", "edit "]
                        .iter()
                        .find_map(|cmd| line.strip_prefix(cmd))?;
                    format!(" → {}", arg.trim_start())
                }
            };
            (!display.is_empty()).then_some(InputHint { display, line })
        });
        self.ui.hint_cache = cache;
        self.ui.wsl_hint = Some((live.clone(), self.cwd().to_path_buf(), hint.clone()));

        hint
    }

    /// Whether `line`, if a `cd`, goes to a dir in WSL `here`, as
    /// `util::handle_cmd` would take it.
    fn wsl_cd_goes(&self, here: &Here, line: &str) -> bool {
        let Some(arg) = line.strip_prefix("cd ").map(str::trim) else {
            return true;
        };
        if arg.is_empty() || arg.parse::<usize>().is_ok() {
            return true;
        }

        match wsl::resolve(Some(here), arg) {
            Some(target) => wsl::fs_path(&target).is_dir(),
            None => self.cwd().join(arg).is_dir(),
        }
    }

    /// `line` as Enter runs it: a `cd` goes where its suggestion does (see
    /// [HintCache::line_for_enter]). In WSL, only to a dir in the distro.
    pub fn line_for_enter(&mut self, line: String) -> String {
        let mut cache = std::mem::take(&mut self.ui.hint_cache);
        let lists = self.completion_lists();
        let sources = self.completion_sources(&lists);
        let accepted = match wsl::CdLine::new(lists.here.as_ref(), self.cwd(), &line) {
            // A Linux path, gone to as typed when it's there (see `util::handle_cmd`).
            Some(cd) => cache
                .line_for_enter(&cd.line, &sources)
                .and_then(|l| cd.back(&l)),
            None => cache.line_for_enter(&line, &sources),
        };
        let accepted = match &lists.here {
            Some(here) => accepted
                .and_then(|l| wsl_cd_line(here, &line, l))
                .filter(|l| self.wsl_cd_goes(here, l)),
            None => accepted,
        };
        self.ui.hint_cache = cache;

        accepted.unwrap_or(line)
    }

    /// Reset the active tab's recall state back to the live input. Called
    /// after a command is submitted.
    pub fn reset_history_nav(&mut self) {
        let i = self.ui.active_tab;
        self.ui.history_nav[i].reset();
    }

    /// Raw cwd change for the active tab, without touching the back/forward
    /// stacks. Returns `true` if the cwd actually changed. Pushes a
    /// diagnostic on failure.
    fn navigate_to(&mut self, target: PathBuf) -> bool {
        match self.try_navigate_to(target) {
            Ok(changed) => changed,
            Err(e) => {
                self.push_out(format!("cd: {e}"), OutType::StdErr);
                false
            }
        }
    }

    /// [Self::navigate_to], returning why `target` couldn't be entered
    /// rather than reporting it.
    fn try_navigate_to(&mut self, target: PathBuf) -> io::Result<bool> {
        let before = self.cwd().to_path_buf();
        // A distro's `/mnt/c` is read as `C:\`, staying in the distro.
        let distro = wsl::split(&target).map(|(d, _)| d);
        let target = wsl::fs_path(&target);
        env::set_current_dir(&target)?;
        let new_cwd = env::current_dir().unwrap_or(target);
        let i = self.ui.active_tab;
        self.record_bookmark_visit(&new_cwd);
        if distro.is_some() {
            self.wsl[i] = distro;
        }
        if Here::of(&new_cwd, self.wsl[i].as_deref()).is_none() {
            self.wsl[i] = None;
        }
        self.cwd[i] = new_cwd;
        self.refresh_cwd_history_filter();
        self.refresh_branch();
        self.refresh_browser_files();
        Ok(self.cwd() != before)
    }

    /// `cd` to `target` and update the active tab's cwd. This is the "normal"
    /// navigation path (typed `cd`, clicking a bookmark/recent dir/folder,
    /// the Up button): on success it records the previous dir on the Back
    /// stack and clears the Forward stack, just like a web/file browser.
    pub fn change_dir(&mut self, target: PathBuf) {
        if let Err(e) = self.try_change_dir(target) {
            self.push_out(format!("cd: {e}"), OutType::StdErr);
        }
    }

    /// Go to the dir holding `path` and select it in the Files listing,
    /// showing that pane, and ending its Deep search.
    pub fn show_in_files(&mut self, path: &Path) {
        let Some(dir) = path.parent() else {
            return;
        };

        self.change_dir(dir.to_path_buf());
        self.ui.deep_search.clear();
        self.ui.deep_search_edited = None;
        self.deep_search = None;
        self.ui.panel_vis.file_browser = true;
        self.select_file(path);
        self.ui.files_reveal = true;
    }

    /// [Self::change_dir], returning why `target` couldn't be entered
    /// rather than reporting it in the output pane, as the Files panel's
    /// path bar shows it by the path typed instead.
    pub fn try_change_dir(&mut self, target: PathBuf) -> io::Result<()> {
        let before = self.cwd().to_path_buf();
        if self.try_navigate_to(target)? {
            let i = self.ui.active_tab;
            self.ui.nav_back[i].push(before);
            self.ui.nav_forward[i].clear();
        }
        Ok(())
    }

    /// [Self::change_dir] to a dir picked from `from`: a Recent dirs or
    /// Bookmarks row, or a typed `cd <n>` / `bm <n>`. If the cd fails because
    /// the dir no longer exists, sets `stale_dir` so a popup offers to remove
    /// it from its list.
    pub fn change_saved_dir(&mut self, target: PathBuf, from: DirList) {
        self.change_dir(target.clone());
        if let Some(list) = stale_dir_list(&target, from, &self.dir_bookmarks, &self.recent_dirs) {
            self.ui.stale_dir = Some((target, list));
        }
    }

    /// Open a new tab in `target` and switch to it, as middle-clicking a
    /// folder does. Unlike [Self::change_dir], the new tab starts with no
    /// Back history. If `target` can't be entered, reports why and opens
    /// nothing.
    pub fn open_dir_in_new_tab(&mut self, target: PathBuf) {
        if let Err(e) = env::set_current_dir(wsl::fs_path(&target)) {
            self.push_out(format!("cd: {e}"), OutType::StdErr);
            return;
        }
        self.add_tab();
        self.navigate_to(target);
    }

    /// [Self::open_dir_in_new_tab] for a dir picked from `from` (a Recent dirs
    /// or Bookmarks row). If it no longer exists, offers to remove it from its
    /// list, as [Self::change_saved_dir] does.
    pub fn open_saved_dir_in_new_tab(&mut self, target: PathBuf, from: DirList) {
        self.open_dir_in_new_tab(target.clone());
        if let Some(list) = stale_dir_list(&target, from, &self.dir_bookmarks, &self.recent_dirs) {
            self.ui.stale_dir = Some((target, list));
        }
    }

    /// Whether `file`, picked from `from` (a Recent dirs or Bookmarks row), no
    /// longer exists. If so, offers to remove it from its list, as
    /// [Self::change_saved_dir] does.
    pub fn saved_file_missing(&mut self, file: &Path, from: DirList) -> bool {
        let list = stale_dir_list(file, from, &self.file_bookmarks, &self.recent_files);
        if let Some(list) = list {
            self.ui.stale_dir = Some((file.to_path_buf(), list));
        }

        list.is_some()
    }

    /// The stale-dir popup's Remove button: drop `stale_dir` from its list.
    pub fn remove_stale_dir(&mut self) {
        if let Some((path, list)) = self.ui.stale_dir.take() {
            self.remove_from_dir_list(&path, list);
        }
    }

    /// Remove `path`, a dir or file, from `list` (nothing on disk is touched),
    /// report it in the output pane, and save.
    pub fn remove_from_dir_list(&mut self, path: &Path, list: DirList) {
        let dir = remove_saved_dir(list, path, &mut self.dir_bookmarks, &mut self.recent_dirs);
        let file = remove_saved_dir(list, path, &mut self.file_bookmarks, &mut self.recent_files);
        if !dir && !file {
            return;
        }

        self.clear_input_hint();
        self.refresh_bookmarks_filter();
        self.refresh_recent_dirs_filter();
        let shown = crate::render_with_tilde(path, self.home.as_deref());
        self.push_out(
            format!("Removed {shown} from {}", list.name()),
            OutType::StdOut,
        );
        self.save_or_warn();
    }

    /// The Bookmarks / Recent dirs "Cleanup" button: drop every dir and file
    /// in `list` that's gone from disk (see [dir_missing]), listing them in
    /// the output pane.
    pub fn cleanup_missing(&mut self, list: DirList) {
        let removed: Vec<PathBuf> = match list {
            DirList::RecentDirs => {
                let mut removed = remove_missing_recent_dirs(&mut self.recent_dirs);
                removed.extend(remove_missing_recent_dirs(&mut self.recent_files));
                removed
            }
            DirList::Bookmarks => [&mut self.dir_bookmarks, &mut self.file_bookmarks]
                .into_iter()
                .flat_map(|paths| paths.extract_if(.., |p| dir_missing(p)))
                .collect(),
        };
        if removed.is_empty() {
            self.push_out(
                format!("Nothing missing in {}", list.name()),
                OutType::StdOut,
            );
            return;
        }

        self.clear_input_hint();
        self.refresh_bookmarks_filter();
        self.refresh_recent_dirs_filter();

        let mut msg = format!("Removed {} missing from {}:", removed.len(), list.name());
        for path in &removed {
            msg.push_str("\n  ");
            msg.push_str(&crate::render_with_tilde(path, self.home.as_deref()));
        }
        self.push_out(msg, OutType::StdOut);
        self.save_or_warn();
    }

    /// [Self::save], reporting a failure in the output pane.
    fn save_or_warn(&mut self) {
        if let Err(e) = self.save() {
            self.push_out(
                format!("warning: failed to save state: {e}"),
                OutType::StdErr,
            );
        }
    }

    /// Navigate to the parent of the active tab's cwd. No-op at a filesystem
    /// root. Records history like any other navigation.
    pub fn nav_up(&mut self) {
        if let Some(parent) = self.cwd().parent() {
            let parent = parent.to_path_buf();
            self.change_dir(parent);
        }
    }

    /// Back button: return to the most recent dir on the Back stack, pushing
    /// the current dir onto the Forward stack so it can be re-visited.
    pub fn nav_back(&mut self) {
        let i = self.ui.active_tab;
        let Some(target) = self.ui.nav_back[i].pop() else {
            return;
        };
        let before = self.cwd().to_path_buf();
        if self.navigate_to(target) {
            self.ui.nav_forward[i].push(before);
        }
    }

    /// Forward button: re-visit the dir we last went Back from.
    pub fn nav_forward(&mut self) {
        let i = self.ui.active_tab;
        let Some(target) = self.ui.nav_forward[i].pop() else {
            return;
        };
        let before = self.cwd().to_path_buf();
        if self.navigate_to(target) {
            self.ui.nav_back[i].push(before);
        }
    }

    // --- SSH ------------------------------------------------------------

    /// The active tab's live SSH session, if any.
    /// The command running in the active tab, if any.
    pub fn running_here(&self) -> Option<&RunningCmd> {
        self.running[self.ui.active_tab].as_ref()
    }

    /// Run `line` in the system shell in `dir`, in the background, with its
    /// output streaming into the active tab's pane. `clone_root` is saved to
    /// `clone_roots` if it succeeds.
    pub fn start_running(
        &mut self,
        line: &str,
        dir: &Path,
        clone_root: Option<String>,
        ctx: &egui::Context,
    ) {
        let here = Here::of(dir, self.wsl[self.ui.active_tab].as_deref());
        self.start_running_in(line, dir, here, clone_root, ctx);
    }

    /// [Self::start_running], in `here` if given, else the system shell.
    fn start_running_in(
        &mut self,
        line: &str,
        dir: &Path,
        here: Option<Here>,
        clone_root: Option<String>,
        ctx: &egui::Context,
    ) {
        let i = self.ui.active_tab;
        if self.running[i].is_some() {
            self.push_out(
                "a command is already running in this tab: stop it (Ctrl+C), or use another tab",
                OutType::StdErr,
            );
            return;
        }

        match RunningCmd::start(
            line,
            dir,
            here.as_ref(),
            self.ui.term_size,
            &self.ui.out[i],
            ctx,
        ) {
            Ok(mut cmd) => {
                cmd.clone_root = clone_root;
                self.running[i] = Some(cmd);
            }
            Err(e) => self.push_out(format!("shell: {e}"), OutType::StdErr),
        }
    }

    /// Run `line` in `dir`, not the tab's, in the active tab, as it would run
    /// typed there (with `python` its venv's). Not kept in history.
    pub fn run_in_dir(&mut self, dir: &Path, line: &str) {
        let Some(ctx) = self.egui_ctx.clone() else {
            return;
        };

        // A Windows venv's python is no use in WSL.
        let local = self.here().is_none().then_some(dir);
        let line = shell::commands::expand_input(line, &self.clone_roots, local).line;
        let shown = crate::render_with_tilde(dir, self.tab_home().as_deref());
        self.push_out(format!("{shown}> {line}"), OutType::Prompt);
        self.start_running(&line, dir, None, &ctx);
    }

    /// Run `line` in `here`, a dir in a WSL distro, in the active tab, as it
    /// would run typed in a WSL tab there. X11 is set up in the distro first,
    /// once a session (see [wsl::x11_setup_args]), for GUI programs.
    pub fn run_in_wsl(&mut self, here: Here, line: &str) {
        let i = self.ui.active_tab;
        if self.running[i].is_some() {
            self.push_out(
                "a command is already running in this tab: stop it (Ctrl+C), or use another tab",
                OutType::StdErr,
            );
            return;
        }

        self.push_out(format!("{}> {line}", here.display()), OutType::Prompt);
        self.start_wsl_in(i, here, line);
    }

    /// [Self::run_in_wsl]'s line, run in tab `i`, which is idle.
    fn start_wsl_in(&mut self, i: usize, here: Here, line: &str) {
        let Some(ctx) = self.egui_ctx.clone() else {
            return;
        };

        let setup = !wsl::x11_ready(&here.distro);
        let args = if setup {
            wsl::x11_setup_args(&here.distro)
        } else {
            wsl::command_args(&here, line)
        };
        let started = RunningCmd::start_wsl(
            line,
            &args,
            &self.cwd[i],
            self.ui.term_size,
            &self.ui.out[i],
            &ctx,
        );
        match started {
            Ok(mut cmd) => {
                if setup {
                    cmd.then = Some((here, line.to_owned()));
                }
                self.running[i] = Some(cmd);
            }
            Err(e) => self.push_out_to(i, format!("wsl: {e}"), OutType::StdErr),
        }
    }

    /// Run the Linux program at `path` in `distro`, from its own dir (see
    /// [Self::run_in_wsl]). Its dir moves to the top of Recent dirs, as for
    /// a double-click.
    pub fn run_linux_program(&mut self, path: &Path, distro: &str) {
        if let Some(dir) = path.parent() {
            self.touch_recent_dir(dir);
        }

        match wsl::program_line(path, distro) {
            Some((here, line)) => self.run_in_wsl(here, &line),
            None => {
                let msg = format!("run: {distro} can't reach {}", path.display());
                self.push_out(msg, OutType::StdErr);
            }
        }
    }

    /// Run the script at `path` from its own dir (see [files::script_line]),
    /// in the active tab: in `distro` if given, else the system shell, even
    /// in a WSL tab. Its dir moves to the top of Recent dirs.
    pub fn run_script(&mut self, path: &Path, distro: Option<&str>) {
        let Some(dir) = path.parent() else {
            return;
        };
        self.touch_recent_dir(dir);

        let Some(line) = files::script_line(path) else {
            let msg = format!("run: can't run {}", path.display());
            self.push_out(msg, OutType::StdErr);
            return;
        };

        match distro {
            Some(distro) => match Here::of(dir, Some(distro)) {
                Some(here) => self.run_in_wsl(here, &line),
                None => {
                    let msg = format!("run: {distro} can't reach {}", path.display());
                    self.push_out(msg, OutType::StdErr);
                }
            },
            None => {
                let Some(ctx) = self.egui_ctx.clone() else {
                    return;
                };
                let shown = crate::render_with_tilde(dir, self.home.as_deref());
                self.push_out(format!("{shown}> {line}"), OutType::Prompt);
                self.start_running_in(&line, dir, None, None, &ctx);
            }
        }
    }

    /// The command running in the active tab, if any.
    pub fn running_here_mut(&mut self) -> Option<&mut RunningCmd> {
        self.running[self.ui.active_tab].as_mut()
    }

    /// Stop the command running in the active tab, and everything it started.
    pub fn stop_running(&mut self) {
        if let Some(cmd) = self.running_here_mut() {
            cmd.stop();
        }
    }

    /// Ctrl+C for the command running in the active tab.
    pub fn interrupt_running(&mut self) {
        if let Some(cmd) = self.running_here_mut() {
            cmd.interrupt();
        }
    }

    /// End the input of the command running in the active tab, as Ctrl+D on
    /// an empty line does in a terminal.
    pub fn end_running_input(&mut self) {
        if let Some(cmd) = self.running_here_mut() {
            cmd.end_input();
        }
    }

    /// Type a line into the command running in the active tab. Its terminal
    /// echoes it into the pane, unless the program has turned echo off.
    pub fn send_running_line(&mut self, line: &str) {
        if let Some(cmd) = self.running_here_mut() {
            cmd.send_line(line);
        }
    }

    /// Whether a full-screen program has the active tab's terminal, locally
    /// or on its remote, so the pane shows its screen and keys go to it.
    pub fn grid_here(&self) -> bool {
        self.running_here().is_some_and(RunningCmd::full_screen)
            || self.live_here().is_some_and(LiveRemote::grid_mode)
    }

    /// Whether the command running in the active tab reads keys as they're
    /// typed, so the input box sends them straight to it.
    pub fn keys_here(&self) -> bool {
        self.running_here().is_some_and(RunningCmd::reads_keys)
    }

    /// Bring each tab's running command's new output into its pane, and wrap
    /// up any that have finished. Called once per frame.
    pub fn pump_running(&mut self) {
        let (cols, rows) = self.ui.term_size;
        for i in 0..self.running.len() {
            let Some(success) = self.running[i].as_mut().and_then(|cmd| {
                cmd.resize(cols, rows);
                cmd.poll(&mut self.ui.out[i])
            }) else {
                continue;
            };
            let Some(mut cmd) = self.running[i].take() else {
                continue;
            };

            // X11's set up, or failed to be: run the program anyway, as one
            // that needs no display still can.
            if let Some((here, line)) = cmd.then.take()
                && !cmd.stopped()
            {
                if success {
                    wsl::set_x11_ready(&here.distro);
                } else {
                    let msg = format!("Couldn't set up X11 in {}", here.distro);
                    self.push_out_to(i, msg, OutType::StdErr);
                }
                self.start_wsl_in(i, here, &line);
                continue;
            }

            if success
                && let Some(root) = cmd.clone_root.take()
                && shell::record_clone_root(&mut self.clone_roots, root)
            {
                self.clear_input_hint();

                if let Err(e) = self.save() {
                    self.push_out_to(
                        i,
                        format!("warning: failed to save state: {e}"),
                        OutType::StdErr,
                    );
                }
            }

            // The command may have switched branches or changed files. A
            // background tab gets both refreshed when it's selected.
            if i == self.ui.active_tab {
                self.refresh_branch();
                self.refresh_browser_files();
            }
        }
    }

    /// The active tab's next queued line (see [StateUi::queued_lines]), once
    /// the tab is idle: nothing about to run, running, or connecting. A
    /// background tab's queue waits until it's selected again, since commands
    /// run in the active tab.
    pub fn next_queued(&mut self) -> Option<String> {
        let busy = self.ui.pending_cmd.is_some()
            || self.running_here().is_some()
            || match self.remote_here() {
                Some(Remote::Connecting(_)) => true,
                Some(remote) => remote.live().is_some_and(LiveRemote::busy),
                None => false,
            };
        if busy {
            return None;
        }
        self.ui.queued_lines[self.ui.active_tab].pop_front()
    }

    /// The active tab's SSH connection, if any.
    pub fn remote_here(&self) -> Option<&Remote> {
        self.remote[self.ui.active_tab].as_ref()
    }

    /// The active tab's SSH session, once connected.
    pub fn live_here(&self) -> Option<&LiveRemote> {
        self.remote_here().and_then(Remote::live)
    }

    pub fn live_here_mut(&mut self) -> Option<&mut LiveRemote> {
        self.remote[self.ui.active_tab]
            .as_mut()
            .and_then(Remote::live_mut)
    }

    /// Connect the active tab to the saved remote at `idx`.
    pub fn connect_remote(&mut self, idx: usize) {
        let Some(rt) = self.remote_terminals.get(idx) else {
            self.push_out(
                format!("ssh: no saved remote at index {idx}"),
                OutType::StdErr,
            );
            return;
        };
        let (host, port, user) = (rt.host.clone(), rt.port, rt.username.clone());
        self.connect_with(host, port, user, None);
    }

    /// `ssh <index>` (a saved remote) or `ssh [-i key] [user@]host[:port]
    /// [port]` (a freeform target). Mirrors the CLI's `ssh` built-in so the
    /// typed command behaves the same in both frontends.
    pub fn cmd_ssh(&mut self, args: &str) {
        let args = args.trim();
        if args.is_empty() {
            self.push_out(format!("ssh: {}", ssh::SSH_USAGE), OutType::StdErr);
            return;
        }

        // A bare number selects a saved remote by its index.
        if let Ok(idx) = args.parse::<usize>() {
            self.connect_remote(idx);
            return;
        }

        match ssh::parse_ssh_args(args, self.home.as_deref(), self.cwd()) {
            Ok(t) => self.connect_with(t.host, t.port, t.user, t.identity),
            Err(e) => self.push_out(format!("ssh: {e}"), OutType::StdErr),
        }
    }

    /// Start connecting the active tab, in the background: the window stays
    /// live, and [Self::pump_remotes] takes over once the connection is up
    /// (or has failed). The `identity` key file and SSH keys are tried, and
    /// the keyring's saved password when there is one. Replaces any
    /// connection the tab already has.
    pub fn connect_with(
        &mut self,
        host: String,
        port: u16,
        user: String,
        identity: Option<PathBuf>,
    ) {
        let i = self.ui.active_tab;
        if self.running[i].is_some() {
            self.push_out(
                "ssh: a command is running in this tab: stop it (Ctrl+C), or use another tab",
                OutType::StdErr,
            );
            return;
        }
        let password = secrets::get_password(&host, port, &user);
        let ctx = self.egui_ctx.clone();
        let waker: ssh::Waker = Arc::new(move || {
            if let Some(ctx) = &ctx {
                ctx.request_repaint();
            }
        });
        let (cols, rows) = self.ui.term_size;
        self.push_out(
            format!("Connecting to {user}@{host}:{port} …"),
            OutType::Prompt,
        );
        let connecting = ssh::connect(
            ConnectRequest {
                host,
                port,
                user,
                password,
                identity,
                cols,
                rows,
            },
            waker,
        );
        if let Some(Remote::Live(old)) = self.remote[i].replace(Remote::Connecting(connecting)) {
            old.session.disconnect();
        }
    }

    /// Disconnect the active tab, or stop it connecting.
    pub fn disconnect_remote(&mut self) {
        let i = self.ui.active_tab;
        match self.remote[i].take() {
            Some(Remote::Live(live)) => {
                live.session.disconnect();
                self.push_out("ssh: disconnected", OutType::StdOut);
            }
            Some(Remote::Connecting(_)) => self.push_out("ssh: cancelled", OutType::StdOut),
            None => {}
        }
    }

    /// Run a command line in the active tab's remote shell.
    pub fn run_remote(&mut self, line: &str) {
        if let Some(live) = self.live_here_mut() {
            live.run(line);
        }
    }

    /// Type a line into the program running on the active tab's remote.
    pub fn send_remote_line(&mut self, line: &str) {
        if let Some(live) = self.live_here_mut() {
            live.send_line(line);
        }
    }

    /// Ctrl+C for the program running on the active tab's remote.
    pub fn interrupt_remote(&mut self) {
        if let Some(live) = self.live_here() {
            live.session.interrupt();
        }
    }

    /// Bring in each tab's SSH news: a finished connection attempt, remote
    /// output, or the connection closing. Called once per frame. Returns
    /// whether more output is waiting, for another frame soon.
    pub fn pump_remotes(&mut self) -> bool {
        let mut more = false;
        let (cols, rows) = self.ui.term_size;
        for i in 0..self.remote.len() {
            match self.remote[i].as_mut() {
                None => {}
                Some(Remote::Connecting(c)) => {
                    let (host, port, user) = (c.host().to_string(), c.port(), c.user().to_string());
                    match c.poll() {
                        None => {}
                        Some(Ok(session)) => {
                            let label = session.label();
                            self.remote[i] = Some(Remote::Live(Box::new(LiveRemote::new(session))));
                            self.push_out_to(
                                i,
                                format!(
                                    "Connected to {label}. Commands run there now; `exit` logs out."
                                ),
                                OutType::StdOut,
                            );
                            self.record_remote(&host, port, &user);
                        }
                        Some(Err(e)) => {
                            self.remote[i] = None;
                            self.push_out_to(i, format!("ssh: {e}"), OutType::StdErr);
                            if let ConnectError::Auth { password_tried } = e {
                                self.ask_for_password(i, host, port, user, password_tried);
                            }
                        }
                    }
                }
                Some(Remote::Live(live)) => {
                    live.resize(cols, rows);
                    let pumped = live.pump(&mut self.ui.out[i]);
                    more |= pumped.more;
                    if pumped.closed {
                        let label = live.session.label();
                        self.remote[i] = None;
                        self.push_out_to(
                            i,
                            format!("ssh: connection to {label} closed"),
                            OutType::StdOut,
                        );
                    }
                }
            }
        }
        more
    }

    /// After a login was turned down, open the Remote panel's form on that
    /// remote, for its password.
    fn ask_for_password(
        &mut self,
        tab: usize,
        host: String,
        port: u16,
        user: String,
        password_tried: bool,
    ) {
        let saved = self
            .remote_terminals
            .iter()
            .position(|r| r.host == host && r.port == port && r.username == user);
        self.ui.remote_host = host;
        self.ui.remote_port = port.to_string();
        self.ui.remote_user = user;
        self.ui.remote_password.clear();
        self.ui.remote_edit_idx = saved;
        self.ui.remote_form_open = true;
        self.ui.panel_vis.remote_terminals = true;
        let msg = if password_tried {
            "ssh: correct the password in the Remote panel, then Save & connect"
        } else {
            "ssh: enter the password in the Remote panel, then Save & connect"
        };
        self.push_out_to(tab, msg, OutType::StdOut);
    }

    /// Add a remote we've logged in to the saved list, as the CLI does.
    fn record_remote(&mut self, host: &str, port: u16, user: &str) {
        if self
            .remote_terminals
            .iter()
            .any(|r| r.host == host && r.port == port && r.username == user)
        {
            return;
        }
        self.remote_terminals.push(RemoteTerminal {
            host: host.to_string(),
            port,
            username: user.to_string(),
        });
        let _ = self.save();
    }

    /// `remote list | add <[user@]host[:port]> | del <index>`, mirroring the
    /// CLI built-in. `add` can't prompt for a password mid-frame, so it
    /// pre-fills and opens the Remote panel's form for the user to finish.
    pub fn cmd_remote(&mut self, args: &str) {
        let (sub, rest) = match args.find(char::is_whitespace) {
            Some(i) => (&args[..i], args[i..].trim()),
            None => (args, ""),
        };
        match sub {
            "" | "list" | "ls" => {
                let listing = ssh::render_remotes(&self.remote_terminals, 0);
                self.push_out(listing, OutType::StdOut);
            }
            "add" => {
                if rest.is_empty() {
                    self.push_out(
                        "remote: usage: remote add [user@]host[:port] [port]",
                        OutType::StdErr,
                    );
                    return;
                }
                let (host, port, user) = parse_remote_spec(rest);
                self.ui.remote_host = host;
                self.ui.remote_port = port.to_string();
                self.ui.remote_user = user;
                self.ui.remote_password.clear();
                self.ui.remote_edit_idx = None;
                self.ui.remote_form_open = true;
                self.ui.panel_vis.remote_terminals = true;
                self.push_out(
                    "remote: enter the password in the Remote panel's form, then save",
                    OutType::StdOut,
                );
            }
            "del" | "rm" | "remove" => match rest.parse::<usize>() {
                Ok(idx) if idx < self.remote_terminals.len() => self.remove_remote(idx),
                Ok(idx) => self.push_out(
                    format!("remote: no saved remote at index {idx}"),
                    OutType::StdErr,
                ),
                Err(_) => self.push_out("remote: usage: remote del <number>", OutType::StdErr),
            },
            other => self.push_out(
                format!("remote: unknown subcommand `{other}` (expected list, add, or del)"),
                OutType::StdErr,
            ),
        }
    }

    /// Delete a saved remote and its keyring password.
    pub fn remove_remote(&mut self, idx: usize) {
        if idx >= self.remote_terminals.len() {
            return;
        }
        let r = self.remote_terminals.remove(idx);
        let _ = secrets::delete_password(&r.host, r.port, &r.username);
        let _ = self.save();
        self.push_out(
            format!("Removed remote {}@{}:{}", r.username, r.host, r.port),
            OutType::StdOut,
        );
    }

    /// Save (or update) a remote from the Remote-panel form fields, storing its
    /// password in the keyring when one was entered. `edit_idx` updates an
    /// existing entry in place; `None` adds a new one (deduped on
    /// host/port/user). Returns an error string for the caller to surface.
    pub fn save_remote_from_form(&mut self) -> Result<(String, u16, String), String> {
        let host = self.ui.remote_host.trim().to_string();
        if host.is_empty() {
            return Err("host is required".to_string());
        }
        let user = {
            let u = self.ui.remote_user.trim();
            if u.is_empty() {
                "root".to_string()
            } else {
                u.to_string()
            }
        };
        let port: u16 = match self.ui.remote_port.trim() {
            "" => 22,
            p => p.parse().map_err(|_| format!("invalid port `{p}`"))?,
        };

        if !self.ui.remote_password.is_empty() {
            secrets::set_password(&host, port, &user, &self.ui.remote_password)
                .map_err(|e| format!("couldn't save password: {e}"))?;
        }

        let entry = RemoteTerminal {
            host: host.clone(),
            port,
            username: user.clone(),
        };
        match self.ui.remote_edit_idx {
            Some(i) if i < self.remote_terminals.len() => self.remote_terminals[i] = entry,
            _ => {
                self.remote_terminals
                    .retain(|r| !(r.host == host && r.port == port && r.username == user));
                self.remote_terminals.push(entry);
            }
        }

        let _ = self.save();

        // Reset the form.
        self.ui.remote_form_open = false;
        self.ui.remote_edit_idx = None;
        self.ui.remote_host.clear();
        self.ui.remote_port.clear();
        self.ui.remote_user.clear();
        self.ui.remote_password.clear();
        Ok((host, port, user))
    }
}

/// The OS account name, used as the default SSH username when `ssh host` omits
/// `user@`. Mirrors the CLI's helper in `shell::commands`.
fn default_user() -> String {
    env::var("USERNAME")
        .or_else(|_| env::var("USER"))
        .unwrap_or_else(|_| "root".to_string())
}

/// Parse a `[user@]host[:port] [port]` spec into `(host, port, user)`. The
/// optional trailing port argument wins over a `:port` suffix; defaults are the
/// OS user and port 22. Mirrors the CLI's `parse_remote_spec`.
fn parse_remote_spec(spec: &str) -> (String, u16, String) {
    let mut parts = spec.split_whitespace();
    let target = parts.next().unwrap_or("");
    let port_arg = parts.next().and_then(|p| p.parse().ok());

    let (user, hostport) = match target.split_once('@') {
        Some((u, hp)) => (u.to_string(), hp),
        None => (default_user(), target),
    };
    let (host, port) = match hostport.split_once(':') {
        Some((h, p)) => (h.to_string(), p.parse().unwrap_or(22)),
        None => (hostport.to_string(), 22),
    };
    (host, port_arg.unwrap_or(port), user)
}

/// What [State::completion_sources] borrows: the tab's home, and in WSL,
/// where it is, and its distro's saved dirs (see [State::saved_dirs_in]).
struct CompletionLists {
    home: Option<PathBuf>,
    here: Option<Here>,
    saved: Option<(Vec<PathBuf>, Vec<RecentPath>)>,
}

/// `line`, a completion of `typed` in WSL `here`, if it stays in the
/// distro: a `cd` to a Windows path only when one was typed. A path in the
/// distro is spelled as Linux has it.
fn wsl_cd_line(here: &Here, typed: &str, line: String) -> Option<String> {
    let Some(arg) = line.strip_prefix("cd ").map(str::trim_start) else {
        return Some(line);
    };

    if let Some(linux) = wsl::linux_arg(here, arg) {
        return Some(format!("cd {linux}"));
    }
    let typed_windows = typed
        .strip_prefix("cd ")
        .is_some_and(|a| wsl::windows_absolute(a.trim_start()));
    if wsl::windows_absolute(arg) && !typed_windows {
        return None;
    }

    Some(line)
}

/// Let Git handle explicit overrides and nonstandard refs outside WSL.
fn tab_branch(dir: &Path) -> Option<String> {
    let local = wsl::split(dir).is_none();
    if local && env::var_os("GIT_DIR").is_some() {
        return current_branch(dir);
    }

    let branch = crate::project::head_branch(dir)?;
    if local && branch == ".invalid" {
        // Reftable repositories have a placeholder HEAD.
        return current_branch(dir);
    }

    Some(branch)
}

/// Whether `path` contains `needle`, which is lowercase, ignoring case. An
/// empty one is in every path.
fn path_contains(path: &Path, needle: &str) -> bool {
    needle.is_empty() || path.display().to_string().to_lowercase().contains(needle)
}

fn modified(path: &Path) -> Option<SystemTime> {
    path.metadata().and_then(|m| m.modified()).ok()
}

/// The egui theme for a dark or light window.
pub fn theme(dark: bool) -> egui::Theme {
    if dark {
        egui::Theme::Dark
    } else {
        egui::Theme::Light
    }
}

impl eframe::App for State {
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if self.main_window.is_none() {
            self.main_window = drag_out::Window::of(frame);
        }
        ui::draw(self, ui);
    }

    fn raw_input_hook(&mut self, ctx: &egui::Context, raw_input: &mut egui::RawInput) {
        // A minimized window may get no UI pass to stop the watcher.
        if raw_input.viewport_id == egui::ViewportId::ROOT
            && raw_input.viewport().minimized == Some(true)
        {
            self.dir_watch.watch(None, ctx);
        }

        drag_out::raw_input_hook(self.main_window, ctx, raw_input);
    }

    /// The GUI's settings and layout, on exit and every 30s. eframe saves
    /// the window's position and size and egui's memory alongside.
    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        prefs::save(self, storage);
    }

    /// Persist the state file on close, so what's waiting on a delay (the
    /// scratchpad's text) still sticks. Disambiguated to the inherent `save`
    /// — `eframe::App` also has a `save`.
    fn on_exit(&mut self) {
        let _ = State::save(self);
        // Commands still running would otherwise carry on with nothing to
        // show their output or stop them.
        for cmd in &mut self.running {
            cmd.take();
        }
    }
}
