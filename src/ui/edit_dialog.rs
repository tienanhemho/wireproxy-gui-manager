use egui::{Context, ScrollArea, TextEdit, Window};

pub struct EditProfileDialog {
    pub original_name: String,
    pub name: String,
    pub content: String,
}

pub enum EditDialogAction {
    None,
    Cancel,
    Save {
        old_name: String,
        new_name: String,
        new_content: String,
    },
}

impl EditProfileDialog {
    pub fn new(current_name: String, conf_content: String) -> Self {
        Self {
            original_name: current_name.clone(),
            name: current_name,
            content: conf_content,
        }
    }

    pub fn show(&mut self, ctx: &Context) -> EditDialogAction {
        let mut action = EditDialogAction::None;
        let mut open = true;

        Window::new("Edit WireGuard Profile")
            .open(&mut open)
            .collapsible(false)
            .resizable(true)
            .default_size([680.0, 480.0])
            .anchor(egui::Align2::CENTER_CENTER, [0.0, 0.0])
            .show(ctx, |ui| {
                ui.horizontal(|ui| {
                    ui.label("Profile Name:");
                    ui.add(
                        TextEdit::singleline(&mut self.name)
                            .hint_text("Profile name (without .conf)")
                            .desired_width(f32::INFINITY),
                    );
                });

                ui.add_space(6.0);

                let avail_height = (ui.available_height() - 40.0).max(200.0);
                ScrollArea::both()
                    .max_height(avail_height)
                    .show(ui, |ui| {
                        ui.add(
                            TextEdit::multiline(&mut self.content)
                                .code_editor()
                                .desired_width(f32::INFINITY)
                                .desired_rows(20),
                        );
                    });

                ui.add_space(8.0);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if ui.button("Cancel").clicked() {
                        action = EditDialogAction::Cancel;
                    }
                    if ui.button("Save").clicked() {
                        action = EditDialogAction::Save {
                            old_name: self.original_name.clone(),
                            new_name: self.name.trim().to_string(),
                            new_content: self.content.clone(),
                        };
                    }
                });
            });

        if !open && matches!(action, EditDialogAction::None) {
            action = EditDialogAction::Cancel;
        }

        action
    }
}
