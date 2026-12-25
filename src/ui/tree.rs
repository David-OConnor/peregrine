//! Lists drawn as trees: the Bookmarks panel's nested rows, and the Files
//! panel's tree.

use egui::{Rangef, Shape, Ui, pos2};

/// The dots of a dotted connector (see [paint_lines]).
const DOT_SPACING: f32 = 3.;
const DOT_RADIUS: f32 = 1.;

/// A row of a tree list, in the order it's drawn.
#[derive(Clone, Debug)]
pub struct TreeRow<T> {
    pub item: T,
    /// One per level this row is nested, outermost first: whether the row at
    /// that level of its branch (an ancestor, or for the last, this one) has
    /// a sibling below. Draws the tree's `│` at that level, and `├` rather
    /// than `└` at the last. Empty at the top level.
    pub lines: Vec<bool>,
}

/// `top`, each followed by its `children`, and theirs, depth first.
pub fn flatten<T: Copy>(top: &[T], children: impl Fn(T) -> Vec<T>) -> Vec<TreeRow<T>> {
    let mut rows = Vec::new();
    push_rows(top, &children, false, &mut Vec::new(), &mut rows);

    rows
}

/// Add `siblings` and, under each, its `children`, to `rows`. `nested` unless
/// they're top-level; `lines` is [TreeRow::lines] for their parent.
fn push_rows<T: Copy>(
    siblings: &[T],
    children: &impl Fn(T) -> Vec<T>,
    nested: bool,
    lines: &mut Vec<bool>,
    rows: &mut Vec<TreeRow<T>>,
) {
    for (n, &item) in siblings.iter().enumerate() {
        if nested {
            lines.push(n + 1 < siblings.len());
        }

        rows.push(TreeRow {
            item,
            lines: lines.clone(),
        });
        push_rows(&children(item), children, true, lines, rows);

        if nested {
            lines.pop();
        }
    }
}

/// Draw a nested row's tree lines (see [TreeRow::lines]) in the indent left
/// of its content. The row starts at `left`, spans `row` vertically, and its
/// `├` / `└` reaches across to `end`. Level `n`'s `│` is centered in the
/// `n`th indent. `gap` is the space between rows, which the lines bridge.
/// `dotted` draws the reach across as dots, for a row whose direct parent isn't
/// listed.
pub fn paint_lines(
    ui: &Ui,
    lines: &[bool],
    left: f32,
    end: f32,
    row: Rangef,
    gap: f32,
    dotted: bool,
) {
    let Some((&more, outer)) = lines.split_last() else {
        return;
    };

    let indent = ui.spacing().indent;
    let stroke = ui.visuals().widgets.noninteractive.bg_stroke;
    let painter = ui.painter();
    let top = row.min - gap / 2.;
    let bottom = row.max + gap / 2.;
    let mid = row.center();

    let x = |level: usize| left + (level as f32 + 0.5) * indent;

    // `│` for each ancestor with a sibling below.
    for (level, _) in outer.iter().enumerate().filter(|(_, l)| **l) {
        painter.vline(x(level), Rangef::new(top, bottom), stroke);
    }

    // `├` or `└`, then across to the content.
    let level = outer.len();
    let bottom = if more { bottom } else { mid };
    painter.vline(x(level), Rangef::new(top, bottom), stroke);

    if dotted {
        let start = pos2(x(level) + DOT_SPACING, mid);
        let dots = Shape::dotted_line(
            &[start, pos2(end, mid)],
            ui.visuals().weak_text_color(),
            DOT_SPACING,
            DOT_RADIUS,
        );
        painter.extend(dots);
    } else {
        painter.hline(Rangef::new(x(level), end), mid, stroke);
    }
}
