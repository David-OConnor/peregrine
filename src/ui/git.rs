//! Ordered roots for `git clone <name>`.

use egui::{Button, Key, ScrollArea, TextEdit, Ui};

use crate::{state::State, ui::panel_header};

pub(super) const COL_WIDTH: f32 = 260.;
pub(super) const MIN_COL_WIDTH: f32 = 190.;

#[derive(Default)]
pub struct Panel {
    draft: String,
    // Track the original URL across reorders and updates from the CLI.
    editing: Option<String>,
    error: Option<String>,
}

pub fn draw(state: &mut State, ui: &mut Ui) {
    panel_header(ui, "Git", &mut state.ui.panel_vis.git);
    ui.strong("Clone roots");
    ui.label("git clone <name> tries these roots from top to bottom until one succeeds.");

    if state.ui.git.show(ui, &mut state.clone_roots) {
        state.clear_input_hint();
        state.ui.git.error = state
            .save()
            .err()
            .map(|e| format!("Couldn’t save roots. {e}"));
    }
}

impl Panel {
    fn submit(&mut self, roots: &mut Vec<String>) -> Result<(), &'static str> {
        let Some(root) = shell::normalize_clone_root(&self.draft) else {
            return Err("Enter a repository root without spaces, passwords or shell operators.");
        };

        if self.editing.as_deref() != Some(root) && roots.iter().any(|r| r == root) {
            return Err("That root is already in the list.");
        }

        if let Some(original) = &self.editing {
            let Some(entry) = roots.iter_mut().find(|r| *r == original) else {
                return Err("This root was removed. Cancel to start over.");
            };

            *entry = root.to_owned();
        } else {
            roots.push(root.to_owned());
        }

        self.editing = None;
        self.draft.clear();

        Ok(())
    }

    fn show(&mut self, ui: &mut Ui, roots: &mut Vec<String>) -> bool {
        let edit = ui.add(
            TextEdit::singleline(&mut self.draft)
                .hint_text("https://github.com/david-oconnor")
                .desired_width(f32::INFINITY),
        );
        let enter = edit.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        let mut changed = false;

        if edit.changed() {
            self.error = None;
        }

        ui.horizontal_wrapped(|ui| {
            let label = if self.editing.is_some() {
                "Save"
            } else {
                "Add root"
            };
            let add = ui.add_enabled(!self.draft.trim().is_empty(), Button::new(label));

            if add.clicked() || (enter && add.enabled()) {
                match self.submit(roots) {
                    Ok(()) => changed = true,
                    Err(e) => self.error = Some(e.to_owned()),
                }
            }

            if self.editing.is_some() && ui.button("Cancel").clicked() {
                *self = Self::default();
            }
        });

        if let Some(error) = &self.error {
            ui.colored_label(ui.visuals().error_fg_color, error);
        }

        ui.separator();

        let mut swap = None;
        let mut remove = None;

        ScrollArea::vertical()
            .id_salt("clone_roots")
            .show(ui, |ui| {
                if roots.is_empty() {
                    ui.weak("Add a root above or clone a repository by its full URL.");
                }

                for (i, root) in roots.iter().enumerate() {
                    ui.label(format!("{}. {root}", i + 1));
                    ui.horizontal_wrapped(|ui| {
                        if ui
                            .add_enabled(i > 0, Button::new("↑"))
                            .on_hover_text("Move up")
                            .clicked()
                        {
                            swap = Some((i, i - 1));
                        }

                        if ui
                            .add_enabled(i + 1 < roots.len(), Button::new("↓"))
                            .on_hover_text("Move down")
                            .clicked()
                        {
                            swap = Some((i, i + 1));
                        }

                        if ui.button("Edit").clicked() {
                            self.editing = Some(root.clone());
                            self.draft.clone_from(root);
                            self.error = None;
                            edit.request_focus();
                        }

                        if ui.button("Remove").clicked() {
                            remove = Some(i);
                        }
                    });
                    ui.separator();
                }
            });

        if let Some((from, to)) = swap {
            roots.swap(from, to);
            changed = true;
        }

        if let Some(i) = remove {
            let removed = roots.remove(i);

            if self.editing.as_ref() == Some(&removed) {
                *self = Self::default();
            }

            changed = true;
        }

        changed
    }
}
