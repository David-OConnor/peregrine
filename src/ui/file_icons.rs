//! Icons for the Files listing's rows: a small picture to the left of a
//! file's name, where a folder has its 📁, and the color the name is drawn
//! in. The icon grid draws the same, larger, with a folder and a blank page
//! of its own. Only common text, code, config, image, archive and chemistry
//! files are recognized, by extension or, for a few, by whole name; any other
//! file gets an empty space the icon's size, so the names still line up.
//!
//! The icons are painted rather than emoji, so each can carry a letter and a
//! color of its own:
//! - Text (`.txt`, `.md`, `.pdf`): a page with lines on it.
//! - Code (`.rs`, `.py`): a page in the language's color with its initial
//!   (or a symbol, as `$` for shell scripts) on it.
//! - Config (`.toml`, `.json`): a page with sliders on it.
//! - Images (`.png`, `.jpg`): a framed picture of hills under a sun.
//! - Archives (`.zip`, `.7z`, `.tar.gz`): a page with a zipper down it.
//! - Chemistry (`.mol2`, `.xtc`, ORCA's `.gbw`): a hexagon, as a benzene
//!   ring, with the format's initial. Teal for structures, slate blue for
//!   quantum chemistry, coral for trajectories. Atoms on its corners in the
//!   grid.
//!
//! Each language or format has its own color, from its logo or GitHub's
//! language colors, lightened or darkened only as far as it takes to stand
//! out from the panel. Every text, code and config file's name is one light
//! blue, every image's the magenta `ls` gives images, every archive's `ls`'s
//! red for those, and every chemistry file's amber.

use std::{ffi::OsStr, path::Path};

use egui::{
    Color32, FontId, Painter, Pos2, Rect, Rgba, Shape, Stroke, StrokeKind, TextStyle, Ui, Vec2,
    pos2, vec2,
};

use crate::ui;

#[derive(Clone, Copy)]
enum Icon {
    /// A page with lines of text.
    Text,
    /// A page filled with the type's color, with this character on it.
    Code(char),
    /// A page with sliders.
    Config,
    /// A framed picture.
    Image,
    /// A page filled with the type's color, with a zipper down it.
    Archive,
    /// A hexagon filled with the type's color, with this character on it.
    Chem(char),
    /// A plain page, for a file of no known type (grid only).
    Blank,
}

/// File types by extension (lowercase): each one's icon, and its color as
/// `0xRRGGBB`.
const BY_EXTENSION: &[(&[&str], Icon, u32)] = &[
    // Plain text is paper-colored; the others are GitHub's language colors.
    (&["txt", "text"], Icon::Text, 0xB4BCC8),
    (&["md", "markdown"], Icon::Text, 0x083FA1),
    (&["csv", "tsv"], Icon::Text, 0x237346),
    (&["log"], Icon::Text, 0x8A929C),
    // Adobe's red.
    (&["pdf"], Icon::Text, 0xFA0F00),
    // A blue from LibreOffice's palette, lighter than Markdown's.
    (&["odt"], Icon::Text, 0x1C99E0),
    (&["rs"], Icon::Code('R'), 0xDEA584),
    // Python's logo yellow.
    (&["py", "pyw", "pyi"], Icon::Code('P'), 0xFFD43B),
    // Shell scripts get a prompt, not a letter.
    (&["sh", "bash", "zsh", "fish"], Icon::Code('$'), 0x89E051),
    // PowerShell's logo blue.
    (&["ps1", "psm1", "psd1"], Icon::Code('>'), 0x5391FE),
    (&["bat", "cmd"], Icon::Code('>'), 0xC1F12E),
    // C's logo color.
    (&["c", "h"], Icon::Code('C'), 0xA8B9CC),
    (
        &["cpp", "cc", "cxx", "hpp", "hh", "hxx"],
        Icon::Code('C'),
        0xF34B7D,
    ),
    // NVIDIA green.
    (&["cu", "cuh", "cuda"], Icon::Code('C'), 0x76B900),
    // Go's brand blue.
    (&["go"], Icon::Code('G'), 0x00ADD8),
    (&["js", "mjs", "cjs", "jsx"], Icon::Code('J'), 0xF7A41D),
    // TypeScript's logo blue.
    (&["ts", "mts", "cts", "tsx"], Icon::Code('T'), 0x3178C6),
    (&["java"], Icon::Code('J'), 0xB07219),
    // C#'s logo purple.
    (&["cs"], Icon::Code('#'), 0x9B4F96),
    (&["kt", "kts"], Icon::Code('K'), 0x7F52FF),
    (&["swift"], Icon::Code('S'), 0xF05138),
    (&["rb"], Icon::Code('R'), 0xCC342D),
    (&["php"], Icon::Code('P'), 0x777BB4),
    (&["html", "htm"], Icon::Code('H'), 0xE34F26),
    // CSS's logo purple.
    (&["css", "scss"], Icon::Code('C'), 0x663399),
    (&["toml"], Icon::Config, 0x9C4221),
    // JSON's own logo is black and white; editors show it yellow.
    (&["json", "jsonc", "json5"], Icon::Config, 0xCBCB41),
    (&["yaml", "yml"], Icon::Config, 0xCB171E),
    (&["xml"], Icon::Config, 0x0060AC),
    (&["ini", "cfg", "conf", "lock"], Icon::Config, 0xD1DBE0),
    // Images are all drawn in their names' color (see [FileType::name_color]).
    (
        &[
            "png", "jpg", "jpeg", "jfif", "gif", "bmp", "webp", "svg", "ico", "tif", "tiff", "avif",
        ],
        Icon::Image,
        0,
    ),
    // Cardboard. Compressed tars are known by their last extension.
    (
        &[
            "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "tbz", "tbz2", "xz", "txz", "zst",
            "tzst", "lz4", "lzma", "cab",
        ],
        Icon::Archive,
        0xC9A26B,
    ),
    (&["mol2", "mol"], Icon::Chem('M'), STRUCTURE),
    (&["sdf"], Icon::Chem('S'), STRUCTURE),
    (&["cif", "mmcif"], Icon::Chem('C'), STRUCTURE),
    (&["xyz"], Icon::Chem('X'), STRUCTURE),
    (&["pdb"], Icon::Chem('P'), STRUCTURE),
    (&["gro"], Icon::Chem('G'), STRUCTURE),
    (&["inp"], Icon::Chem('I'), QUANTUM),
    (&["out"], Icon::Chem('O'), QUANTUM),
    (&["gbw"], Icon::Chem('G'), QUANTUM),
    (&["hess", "carthess"], Icon::Chem('H'), QUANTUM),
    (&["engrad"], Icon::Chem('E'), QUANTUM),
    (&["lastmm"], Icon::Chem('L'), QUANTUM),
    (&["dcd"], Icon::Chem('D'), TRAJECTORY),
    (&["xtc"], Icon::Chem('X'), TRAJECTORY),
    (&["trr"], Icon::Chem('T'), TRAJECTORY),
];

/// Chemistry icon colors, by kind: molecular structures, quantum chemistry
/// (ORCA) inputs and outputs, and MD trajectories.
const STRUCTURE: u32 = 0x20B2AA;
const QUANTUM: u32 = 0x6A5ACD;
const TRAJECTORY: u32 = 0xF07860;

/// The same, for files known by their whole name (lowercase), which mostly
/// have no extension, or only a leading dot.
const BY_NAME: &[(&[&str], Icon, u32)] = &[
    (&["readme", "license", "licence"], Icon::Text, 0xB4BCC8),
    (&["makefile"], Icon::Code('M'), 0x427819),
    // Docker's logo blue.
    (&["dockerfile"], Icon::Code('D'), 0x2496ED),
    // Git's logo orange.
    (
        &[".gitignore", ".gitattributes", ".gitmodules"],
        Icon::Config,
        0xF05032,
    ),
    (&[".editorconfig"], Icon::Config, 0xD1DBE0),
    (&[".env"], Icon::Config, 0xECD53F),
];

/// Name colors: a light blue for text, code and config files, for images
/// and archives the magenta and red `ls` gives them, and amber for chemistry
/// files, each per panel theme.
const TEXT_NAME_DARK: Color32 = Color32::from_rgb(0x8C, 0xC8, 0xFF);
const TEXT_NAME_LIGHT: Color32 = Color32::from_rgb(0x1A, 0x62, 0xB4);
const IMAGE_NAME_DARK: Color32 = Color32::from_rgb(0xE0, 0x7C, 0xE0);
const IMAGE_NAME_LIGHT: Color32 = Color32::from_rgb(0xA0, 0x27, 0x9A);
const ARCHIVE_NAME_DARK: Color32 = Color32::from_rgb(0xF0, 0x86, 0x7C);
const ARCHIVE_NAME_LIGHT: Color32 = Color32::from_rgb(0xB3, 0x2D, 0x24);
const CHEM_NAME_DARK: Color32 = Color32::from_rgb(0xF2, 0xB3, 0x5E);
const CHEM_NAME_LIGHT: Color32 = Color32::from_rgb(0xA4, 0x5A, 0x00);

/// A blank page's outline, before [legible].
const BLANK: Color32 = Color32::from_gray(0x90);

/// A grid folder's back, front, and the paper between, as Explorer's.
const FOLDER_BACK: Color32 = Color32::from_rgb(0xE8, 0xA3, 0x3D);
const FOLDER_FRONT: Color32 = Color32::from_rgb(0xFF, 0xCB, 0x52);
const FOLDER_PAPER: Color32 = Color32::from_gray(0xF6);

/// A cut item's icon opacity, ghosted as file managers show one.
pub(super) const CUT_OPACITY: f32 = 0.4;

/// How far an icon's lines must stand out from the panel, as a WCAG
/// contrast ratio: the 3:1 asked of icons and other non-text graphics.
const MIN_CONTRAST: f32 = 3.0;

/// A file type the Files listing has an icon for (see [file_type]).
#[derive(Clone, Copy)]
pub(super) struct FileType {
    icon: Icon,
    /// Its own color, before [legible] fits it to the panel.
    color: Color32,
}

impl FileType {
    /// For a file whose type has no icon: a blank page.
    pub(super) const UNKNOWN: Self = Self {
        icon: Icon::Blank,
        color: BLANK,
    };

    /// The color a name of this type is drawn in, on a `dark` panel or not.
    pub(super) fn name_color(self, dark: bool) -> Color32 {
        match (self.icon, dark) {
            (Icon::Image, true) => IMAGE_NAME_DARK,
            (Icon::Image, false) => IMAGE_NAME_LIGHT,
            (Icon::Archive, true) => ARCHIVE_NAME_DARK,
            (Icon::Archive, false) => ARCHIVE_NAME_LIGHT,
            (Icon::Chem(_), true) => CHEM_NAME_DARK,
            (Icon::Chem(_), false) => CHEM_NAME_LIGHT,
            (_, true) => TEXT_NAME_DARK,
            (_, false) => TEXT_NAME_LIGHT,
        }
    }
}

/// The type of the file at `path`, if it's one with an icon.
pub(super) fn file_type(path: &Path) -> Option<FileType> {
    let lower = |s: &OsStr| s.to_string_lossy().to_lowercase();
    let find = |table: &[(&[&str], Icon, u32)], key: String| {
        let &(_, icon, hex) = table
            .iter()
            .find(|(keys, ..)| keys.contains(&key.as_str()))?;
        let [_, r, g, b] = hex.to_be_bytes();
        Some(FileType {
            icon,
            color: Color32::from_rgb(r, g, b),
        })
    };
    path.file_name()
        .and_then(|n| find(BY_NAME, lower(n)))
        .or_else(|| path.extension().and_then(|e| find(BY_EXTENSION, lower(e))))
}

/// The space a row's icon takes: the size of a folder's 📁, so file and
/// folder names line up.
pub(super) fn slot_size(ui: &Ui) -> Vec2 {
    let font = TextStyle::Monospace.resolve(ui.style());
    let folder = ui
        .painter()
        .layout_no_wrap("📁".to_owned(), font, Color32::PLACEHOLDER);
    folder.size()
}

/// `ui`'s painter, ghosted with `cut` (see [CUT_OPACITY]).
fn icon_painter(ui: &Ui, cut: bool) -> Painter {
    let mut painter = ui.painter().clone();
    if cut {
        painter.multiply_opacity(CUT_OPACITY);
    }

    painter
}

/// Paint `t`'s icon centered in `slot`, a space of [slot_size]; ghosted if
/// `cut`.
pub(super) fn paint(ui: &Ui, slot: Rect, t: FileType, cut: bool) {
    // Sized by the font, as the 📁 is.
    let size = TextStyle::Monospace.resolve(ui.style()).size;

    paint_icon(ui, slot, t, size, false, cut);
}

/// Paint the grid icon for a file of type `t`, or a blank page for `None`,
/// `size` tall and centered in `rect`; ghosted if `cut`. Pages are filled,
/// as Explorer's are.
pub(super) fn paint_large(ui: &Ui, rect: Rect, t: Option<FileType>, size: f32, cut: bool) {
    paint_icon(ui, rect, t.unwrap_or(FileType::UNKNOWN), size, true, cut);
}

/// Paint a grid folder `size` tall, centered in `rect`; ghosted if `cut`.
pub(super) fn paint_folder(ui: &Ui, rect: Rect, size: f32, cut: bool, color: Option<Color32>) {
    let painter = icon_painter(ui, cut);
    let front = color.unwrap_or(FOLDER_FRONT);
    let back = color.map_or(FOLDER_BACK, shade);
    let r = Rect::from_center_size(rect.center(), vec2(size, 0.8 * size));
    let radius = 0.06 * size;
    let at = |x: f32, y: f32| pos2(r.left() + x * r.width(), r.top() + y * r.height());

    // The back, with its tab at the top left.
    painter.rect_filled(Rect::from_min_max(r.min, at(0.42, 0.3)), radius, back);
    painter.rect_filled(Rect::from_min_max(at(0.0, 0.12), r.max), radius, back);
    painter.rect_filled(
        Rect::from_min_max(at(0.07, 0.2), at(0.93, 1.0)),
        radius,
        FOLDER_PAPER,
    );
    painter.rect_filled(Rect::from_min_max(at(0.0, 0.32), r.max), radius, front);
}

/// Paint `t`'s icon `size` tall, centered in `slot`; with `filled`, its
/// pages and frame filled in.
fn paint_icon(ui: &Ui, slot: Rect, t: FileType, size: f32, filled: bool, cut: bool) {
    let painter = &icon_painter(ui, cut);
    let visuals = ui.visuals();
    let bg = visuals.panel_fill;
    let color = match t.icon {
        Icon::Image => t.name_color(visuals.dark_mode),
        _ => legible(t.color, bg),
    };
    // 1 at the font's size, thicker in the grid.
    let width = (size / 24.0).round().max(1.0);
    let stroke = Stroke::new(width, color);
    let fill = if filled {
        visuals.extreme_bg_color
    } else {
        Color32::TRANSPARENT
    };
    let line_y = |p: Rect, y: f32| snap_line(painter, p.top() + y * p.height(), width);

    let mut shapes = Vec::new();
    match t.icon {
        Icon::Text => {
            let p = page(painter, slot, size, width);
            outlined_page(&mut shapes, p, stroke, fill);
            // Three lines, the last one short, as a paragraph ends.
            for (y, len) in [(0.42, 1.0), (0.6, 1.0), (0.78, 0.6)] {
                let y = line_y(p, y);
                let left = p.left() + 0.24 * p.width();
                let right = left + len * 0.52 * p.width();
                shapes.push(Shape::line_segment([pos2(left, y), pos2(right, y)], stroke));
            }
        }
        Icon::Code(ch) => {
            let p = page(painter, slot, size, width);
            colored_page(&mut shapes, p, stroke, t.color);

            // A little below center, clear of the fold.
            let center = p.center() + vec2(0.0, 0.2 * fold(p));
            shapes.push(glyph(painter, ch, 0.72 * size, center, t.color));
        }
        Icon::Chem(ch) => {
            // Pointy-topped, as benzene is drawn, and as wide as fits.
            let atom = if filled { 0.075 * size } else { 0.0 };
            let radius = (0.48 * size - atom).min(slot.width() / 3f32.sqrt());
            let hex = snap(
                painter,
                Rect::from_center_size(slot.center(), vec2(3f32.sqrt() * radius, 2.0 * radius)),
                width,
            );
            let at =
                |x: f32, y: f32| pos2(hex.left() + x * hex.width(), hex.top() + y * hex.height());
            let corners = [
                at(0.5, 0.0),
                at(1.0, 0.25),
                at(1.0, 0.75),
                at(0.5, 1.0),
                at(0.0, 0.75),
                at(0.0, 0.25),
            ];
            shapes.push(Shape::convex_polygon(corners.to_vec(), t.color, stroke));

            if filled {
                for c in corners {
                    shapes.push(Shape::circle_filled(c, atom, shade(t.color)));
                    shapes.push(Shape::circle_stroke(c, atom, stroke));
                }
            }

            shapes.push(glyph(painter, ch, 1.3 * radius, hex.center(), t.color));
        }
        Icon::Config => {
            let p = page(painter, slot, size, width);
            outlined_page(&mut shapes, p, stroke, fill);
            // Two sliders, set to different places.
            for (y, knob) in [(0.5, 0.64), (0.76, 0.36)] {
                let y = line_y(p, y);
                let (left, right) = (p.left() + 0.2 * p.width(), p.right() - 0.2 * p.width());
                shapes.push(Shape::line_segment([pos2(left, y), pos2(right, y)], stroke));
                let knob = pos2(p.left() + knob * p.width(), y);
                shapes.push(Shape::circle_filled(knob, 0.14 * p.width(), color));
            }
        }
        Icon::Image => {
            let size = vec2((1.05 * size).min(slot.width()), 0.8 * size);
            let r = snap(painter, Rect::from_center_size(slot.center(), size), width);
            shapes.push(Shape::rect_filled(r, 1.5 * width, fill));
            shapes.push(Shape::rect_stroke(
                r,
                1.5 * width,
                stroke,
                StrokeKind::Middle,
            ));
            let at = |x: f32, y: f32| pos2(r.left() + x * r.width(), r.top() + y * r.height());
            // A tall hill with a lower one in front of it to the right, and
            // the sun above.
            let hills = [
                [at(0.0, 1.0), at(0.36, 0.38), at(0.74, 1.0)],
                [at(0.48, 1.0), at(0.72, 0.6), at(1.0, 1.0)],
            ];
            for hill in hills {
                shapes.push(Shape::convex_polygon(hill.to_vec(), color, Stroke::NONE));
            }
            shapes.push(Shape::circle_filled(
                at(0.74, 0.3),
                0.11 * r.height(),
                color,
            ));
        }
        Icon::Archive => {
            let p = page(painter, slot, size, width);
            colored_page(&mut shapes, p, stroke, t.color);

            // Whole pixels, so the teeth stay sharp in a list row.
            let ppp = painter.pixels_per_point();
            let px = |v: f32| (v * ppp).round().max(1.0) / ppp;
            let tooth = vec2(px(0.14 * size), px(size / 12.0));
            let top = pos2(px(p.center().x), px(p.top() + 0.5 * width));
            let ink = ink_on(t.color);

            // Teeth on alternate sides, then the pull.
            const TEETH: usize = 6;
            for i in 0..TEETH {
                let x = if i % 2 == 0 { -tooth.x } else { 0.0 };
                let min = top + vec2(x, i as f32 * tooth.y);
                shapes.push(Shape::rect_filled(
                    Rect::from_min_size(min, tooth),
                    0.0,
                    ink,
                ));
            }

            let pull = Rect::from_min_size(
                top + vec2(-tooth.x, TEETH as f32 * tooth.y),
                vec2(2.0 * tooth.x, 3.0 * tooth.y),
            );
            shapes.push(Shape::rect_filled(pull, width, ink));

            if filled {
                let hole = pull.shrink2(vec2(0.55 * tooth.x, 0.8 * tooth.y));
                shapes.push(Shape::rect_filled(hole, 0.5 * width, t.color));
            }
        }
        Icon::Blank => {
            let p = page(painter, slot, size, width);
            outlined_page(&mut shapes, p, stroke, fill);
        }
    }
    painter.extend(shapes);
}

/// A page's rect, for a font of `size`, centered in `slot`, for lines
/// `width` thick.
fn page(painter: &Painter, slot: Rect, size: f32, width: f32) -> Rect {
    let height = 0.95 * size;
    snap(
        painter,
        Rect::from_center_size(slot.center(), vec2(0.76 * height, height)),
        width,
    )
}

/// How far down and in a page's top right corner is folded.
fn fold(page: Rect) -> f32 {
    0.34 * page.width()
}

/// The outline of `page`, clockwise from its top left, with the top right
/// corner cut off where it's folded.
fn page_outline(page: Rect) -> Vec<Pos2> {
    let fold = fold(page);
    vec![
        page.left_top(),
        pos2(page.right() - fold, page.top()),
        pos2(page.right(), page.top() + fold),
        page.right_bottom(),
        page.left_bottom(),
    ]
}

/// `page` drawn in outline on `fill`, with the crease of its folded corner.
fn outlined_page(shapes: &mut Vec<Shape>, page: Rect, stroke: Stroke, fill: Color32) {
    let fold = fold(page);
    shapes.push(Shape::convex_polygon(page_outline(page), fill, stroke));
    let crease = vec![
        pos2(page.right() - fold, page.top()),
        pos2(page.right() - fold, page.top() + fold),
        pos2(page.right(), page.top() + fold),
    ];
    shapes.push(Shape::line(crease, stroke));
}

/// `page` filled with `color`, its folded corner a shade darker.
fn colored_page(shapes: &mut Vec<Shape>, page: Rect, stroke: Stroke, color: Color32) {
    let fold = fold(page);
    shapes.push(Shape::convex_polygon(page_outline(page), color, stroke));
    let corner = vec![
        pos2(page.right() - fold, page.top()),
        pos2(page.right() - fold, page.top() + fold),
        pos2(page.right(), page.top() + fold),
    ];
    shapes.push(Shape::convex_polygon(corner, shade(color), stroke));
}

/// A darker shade for icon details.
fn shade(color: Color32) -> Color32 {
    color.lerp_to_gamma(Color32::BLACK, 0.3)
}

/// Black or white, whichever reads better on `fill`.
fn ink_on(fill: Color32) -> Color32 {
    if contrast(fill, Color32::BLACK) > contrast(fill, Color32::WHITE) {
        Color32::from_gray(16)
    } else {
        Color32::WHITE
    }
}

/// `ch` in bold at font `size`, centered on `center`, in [ink_on] `fill`.
fn glyph(painter: &Painter, ch: char, size: f32, center: Pos2, fill: Color32) -> Shape {
    let ink = ink_on(fill);
    let font = FontId::new(size, ui::bold_family());
    let galley = painter.layout_no_wrap(ch.to_string(), font, ink);

    // Centers the glyph itself, not its line's box, which has room for
    // accents and descenders.
    let pos = center - galley.mesh_bounds.center().to_vec2();

    Shape::galley(pos, galley, ink)
}

/// `rect` with its edges placed so lines `width` thick along them stay
/// sharp (see [snap_line]).
fn snap(painter: &Painter, rect: Rect, width: f32) -> Rect {
    let p = |v: f32| snap_line(painter, v, width);
    Rect::from_min_max(
        pos2(p(rect.left()), p(rect.top())),
        pos2(p(rect.right()), p(rect.bottom())),
    )
}

/// `v` rounded so a line `width` thick along it stays sharp: to a pixel's
/// center for an odd number of pixels, else to an edge.
fn snap_line(painter: &Painter, v: f32, width: f32) -> f32 {
    let ppp = painter.pixels_per_point();
    if (width * ppp).round() as i32 % 2 == 1 {
        painter.round_to_pixel_center(v)
    } else {
        (v * ppp).round() / ppp
    }
}

/// `color`, blended toward white on a dark `bg` or black on a light one only
/// as far as it takes to stand out from it by [MIN_CONTRAST].
fn legible(color: Color32, bg: Color32) -> Color32 {
    let toward = if luminance(bg) < 0.18 {
        Color32::WHITE
    } else {
        Color32::BLACK
    };
    (0..=10)
        .map(|i| color.lerp_to_gamma(toward, i as f32 / 10.0))
        .find(|&c| contrast(c, bg) >= MIN_CONTRAST)
        .unwrap_or(toward)
}

/// WCAG contrast ratio between two colors, from 1 (the same) to 21.
fn contrast(a: Color32, b: Color32) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// WCAG relative luminance, 0 for black to 1 for white.
fn luminance(c: Color32) -> f32 {
    let c = Rgba::from(c);
    0.2126 * c.r() + 0.7152 * c.g() + 0.0722 * c.b()
}
