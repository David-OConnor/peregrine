//! The editor on screen: egui's text box, with the gutter, find, and the
//! language server's keys and popups. Loading and saving are
//! `crate::viewer::editor`'s.

use std::sync::Arc;

use egui::{
    Context, Event, Id, Key, Modifiers, Rect, ScrollArea, Shape, TextBuffer, TextEdit, Ui,
    UiBuilder,
    text::{CCursor, CCursorRange},
};
use egui_commonmark::CommonMarkCache;

use super::{goto, gutter, lsp, search, selection};
use crate::{
    ui::{
        line_edit,
        scratchpad::{self, ScratchpadTab},
    },
    viewer::{
        Kind, comment,
        editor::{Editor, delete_lines, indent, unindent},
        lsp::DocLsp,
        syntax,
    },
};

/// The text box of viewer tab `doc`.
pub(crate) fn id(doc: Id) -> Id {
    Id::new(("viewer_editor", doc))
}

/// Clear the text box's caret, selection and undo history.
pub(crate) fn reset(ctx: &Context, doc: Id) {
    TextEdit::store_state(ctx, id(doc), Default::default());
}

impl Editor {
    /// Escape, while the language server's popup or completion list is
    /// up: close it, rather than find. Returns whether it did.
    pub(super) fn take_lsp_escape(&mut self, ui: &Ui) -> bool {
        self.lsp.as_mut().is_some_and(|lsp| lsp.take_escape(ui))
    }

    /// Fill the window with egui's native selection, clipboard, navigation,
    /// undo/redo and Tab indentation, with the viewer's gutter and find bar.
    /// Tab inserts a tab, or 4 spaces if `tab` is [ScratchpadTab::Spaces];
    /// over a selection, it indents the selected lines by that. Shift+Tab
    /// takes a level of indentation off the caret's line, or the selected ones.
    /// Ctrl+Y deletes the line, in place of egui's redo. Ctrl+/ comments out
    /// the line, or uncomments it, in source and Markdown. With a language
    /// server, its keys too (see `lsp`); `cache` renders its docs.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn show(
        &mut self,
        ui: &mut Ui,
        kind: Kind,
        tab: ScratchpadTab,
        search: &mut search::Search,
        goto: &mut goto::GoTo,
        doc: Id,
        cache: &mut Option<CommonMarkCache>,
    ) {
        let ctx = ui.ctx().clone();
        let language = match kind {
            Kind::Code(language) => Some(language),
            Kind::Markdown => Some("md"),
            _ => None,
        };
        // Edits made before the box is drawn, so it shows them. Its undo
        // takes them back as it does typing. The language server's first,
        // while the text is still the one it was told of.
        let mut select = None;
        let mut refocus = false;
        if let Some(lsp) = &mut self.lsp {
            let focused = ctx.memory(|m| m.has_focus(id(doc)));
            let caret = TextEdit::load_state(&ctx, id(doc))
                .and_then(|s| s.cursor.char_range())
                .map_or(0, |r| r.primary.index.0);
            let spaces = (tab == ScratchpadTab::Spaces).then_some(scratchpad::INDENT.len());
            if let Some(edit) = lsp.before(ui, &mut self.text, caret, focused, spaces) {
                let end = CCursor::new(edit.caret + edit.select);
                select = Some(CCursorRange::two(CCursor::new(edit.caret), end));
                if edit.reveal {
                    goto.reveal(edit.caret);
                }
                refocus = edit.focus;
            }
        }
        if let Some(at) = search.take_replace(&mut self.text) {
            select = Some(CCursorRange::one(CCursor::new(at)));
        }
        if ctx.memory(|m| m.has_focus(id(doc))) {
            let mut range = TextEdit::load_state(&ctx, id(doc))
                .and_then(|s| s.cursor.char_range())
                .unwrap_or_default();
            let (deletes, comments, indents, unindents) = ui.input_mut(|i| {
                for event in &mut i.events {
                    if let Event::Paste(text) = event {
                        *text = text.replace("\r\n", "\n");
                    }
                }
                // Before Tab becomes spaces. Unlike `consume_key`, these tell
                // Tab, Shift+Tab and Ctrl+Shift+Tab apart. egui's own
                // Shift+Tab would delete the selection.
                let (mut indents, mut unindents) = (0, 0);
                let selected = range.primary.index != range.secondary.index;
                i.events.retain(|event| {
                    let Event::Key {
                        key: Key::Tab,
                        pressed: true,
                        modifiers,
                        ..
                    } = event
                    else {
                        return true;
                    };
                    let (indent, unindent) = (
                        selected && modifiers.is_none(),
                        *modifiers == Modifiers::SHIFT,
                    );
                    indents += usize::from(indent);
                    unindents += usize::from(unindent);
                    !(indent || unindent)
                });
                if tab == ScratchpadTab::Spaces {
                    scratchpad::tab_to_spaces(&mut i.events);
                }
                (
                    i.count_and_consume_key(Modifiers::COMMAND, Key::Y),
                    i.count_and_consume_key(Modifiers::COMMAND, Key::Slash),
                    indents,
                    unindents,
                )
            });
            if deletes + comments + indents + unindents > 0 {
                for _ in 0..deletes {
                    range = CCursorRange::one(CCursor::new(delete_lines(&mut self.text, range)));
                    select = Some(range);
                }
                // Plain text has no comments.
                let comment = language.filter(|_| comments > 0).and_then(syntax::comment);
                if let Some(comment) = comment {
                    for _ in 0..comments {
                        range = comment::toggle(&mut self.text, range, comment);
                        select = Some(range);
                    }
                }
                let unit = match tab {
                    ScratchpadTab::Spaces => scratchpad::INDENT,
                    _ => "\t",
                };
                for _ in 0..indents {
                    range = indent(&mut self.text, range, unit);
                    select = Some(range);
                }
                for _ in 0..unindents {
                    range = unindent(&mut self.text, range, scratchpad::INDENT.len());
                    select = Some(range);
                }
            }
        }
        if let Some(select) = select {
            line_edit::set_selection(&ctx, id(doc), select);
            self.changed(&ctx);
            search.text_changed();
        }
        if refocus {
            ctx.memory_mut(|m| m.request_focus(id(doc)));
        }
        let code = matches!(kind, Kind::Code(_));
        let space = ui.available_rect_before_wrap();
        let (gutter, body) =
            space.split_left_right_at_x(space.left() + gutter::width(ui, self.lines));
        let Self {
            text,
            snapshot,
            layout,
            lsp,
            ..
        } = self;
        let output = ui
            .scope_builder(UiBuilder::new().max_rect(body), |ui| {
                let scroll = if code {
                    ScrollArea::both()
                } else {
                    ScrollArea::vertical()
                };
                scroll
                    .id_salt(("viewer_editor_scroll", doc))
                    .animated(false)
                    .auto_shrink([false, false])
                    .show(ui, |ui| {
                        // With no frame, this reserved shape stays behind the text.
                        let behind = ui.painter().add(Shape::Noop);
                        let output = {
                            // An edit re-highlights only the lines it changes;
                            // the rest keep their colors meanwhile.
                            let mut layouter = |ui: &Ui, buffer: &dyn TextBuffer, width| {
                                if snapshot.as_ref() != buffer.as_str() {
                                    *snapshot = Arc::from(buffer.as_str());
                                }
                                layout.galley(
                                    ui,
                                    snapshot,
                                    language,
                                    if code { f32::INFINITY } else { width },
                                )
                            };
                            TextEdit::multiline(text)
                                .id(id(doc))
                                .code_editor()
                                .cursor_at_end(false)
                                .desired_width(f32::INFINITY)
                                .min_size(ui.available_size())
                                .margin(0)
                                .frame(egui::Frame::NONE)
                                .layouter(&mut layouter)
                                .show(ui)
                        };
                        selection::text(ui, &output.response, code);
                        if std::mem::take(&mut self.focus) {
                            output.response.request_focus();
                        }
                        if output.response.changed() {
                            search.text_changed();
                        }
                        search.find_in_text(ui.ctx(), snapshot);
                        search.paint_text(ui, &output.galley, output.galley_pos, behind);
                        goto.scroll(ui, &output.galley, output.galley_pos);
                        if let Some(lsp) = lsp {
                            lsp.after(ui, &output, snapshot);
                        }
                        output
                    })
            })
            .inner;
        let edit = output.inner;
        let gutter = Rect::from_x_y_ranges(gutter.x_range(), output.inner_rect.y_range());
        let visuals = ui.visuals().clone();
        let marks = self.lsp.as_mut().map_or(&[][..], DocLsp::line_marks);
        gutter::paint(ui, gutter, &edit.galley, edit.galley_pos, |line| {
            let mark = *marks.get(line)?;
            (mark > 0).then(|| lsp::severity_color(&visuals, mark))
        });
        if let Some(lsp) = &mut self.lsp {
            lsp.popups(&ctx, doc, cache);
        }
        if edit.response.changed() {
            self.changed(&ctx);
        }
    }
}
