use super::*;

impl MeetingCaptureWorkbenchApp {
    pub(super) fn render_feedback(
        &self,
        ctx: &egui::Context,
        pal: &Palette,
        lang: Language,
        actions: &mut PendingActions,
    ) {
        {
            let prompt_snap = self.state.borrow().export_done_prompt.clone();
            if let Some(prompt) = prompt_snap {
                let mut close_prompt = false;
                let modal = egui::Modal::new(egui::Id::new("mc_export_done_modal"))
                    .frame(
                        Frame::new()
                            .fill(pal.surface)
                            .corner_radius(CornerRadius::same(10))
                            .inner_margin(Margin::symmetric(22, 18))
                            .stroke(Stroke::new(1.0_f32, pal.divider)),
                    )
                    .show(ctx, |ui| {
                        ui.set_width(440.0);

                        ui.horizontal(|ui| {
                            let (r, _) = ui.allocate_exact_size(Vec2::splat(14.0), Sense::hover());
                            ui.painter().circle_filled(r.center(), 7.0, pal.live_soft);
                            ui.painter().circle_filled(r.center(), 4.0, pal.live);
                            let count = prompt.page_count;
                            let heading = match (lang, prompt.is_directory) {
                                (Language::ZhCn, false) => format!("已导出 {count} 页 PDF"),
                                (Language::ZhCn, true) => format!("已导出 {count} 张图片"),
                                (Language::EnUs, false) => format!(
                                    "PDF exported ({count} {})",
                                    if count == 1 { "page" } else { "pages" }
                                ),
                                (Language::EnUs, true) => format!(
                                    "{count} {} exported",
                                    if count == 1 { "image" } else { "images" }
                                ),
                            };
                            ui.label(bold(heading, 16.0, pal.ink));
                        });
                        ui.add_space(8.0);
                        Frame::new()
                            .fill(pal.surface_alt)
                            .corner_radius(CornerRadius::same(6))
                            .inner_margin(Margin::symmetric(10, 8))
                            .stroke(Stroke::new(1.0_f32, pal.divider))
                            .show(ui, |ui| {
                                ui.set_width(ui.available_width());
                                ui.add(
                                    egui::Label::new(regular(
                                        prompt.output_path.display().to_string(),
                                        12.0,
                                        pal.ink,
                                    ))
                                    .wrap(),
                                );
                            });

                        ui.add_space(16.0);
                        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                            if prompt.is_directory {
                                let open_dir_lbl = if lang == Language::ZhCn {
                                    "打开导出目录"
                                } else {
                                    "Open Folder"
                                };
                                if primary_shutter_button(ui, open_dir_lbl, pal.accent_btn)
                                    .clicked()
                                {
                                    actions.open_orig = Some(prompt.output_path.clone());
                                    close_prompt = true;
                                }
                            } else {
                                let open_file_lbl = if lang == Language::ZhCn {
                                    "打开文件"
                                } else {
                                    "Open File"
                                };
                                if primary_shutter_button(ui, open_file_lbl, pal.accent_btn)
                                    .clicked()
                                {
                                    actions.open_orig = Some(prompt.output_path.clone());
                                    close_prompt = true;
                                }
                                let open_dir_lbl = if lang == Language::ZhCn {
                                    "打开所在目录"
                                } else {
                                    "Open Folder"
                                };
                                if ghost_button(ui, pal, open_dir_lbl).clicked() {
                                    actions.reveal_path = Some(prompt.output_path.clone());
                                    close_prompt = true;
                                }
                            }

                            let close_lbl = if lang == Language::ZhCn {
                                "关闭"
                            } else {
                                "Close"
                            };
                            if ghost_button(ui, pal, close_lbl).clicked() {
                                close_prompt = true;
                            }
                        });
                    });

                if close_prompt || modal.should_close() {
                    self.state.borrow_mut().export_done_prompt = None;
                }
            }
        }

        {
            let toast_snap = self.state.borrow().toast.clone();
            if let Some(toast) = toast_snap {
                let accent = if toast.is_error { pal.danger } else { pal.live };
                egui::Area::new(egui::Id::new("mc_toast"))
                    .anchor(egui::Align2::RIGHT_BOTTOM, Vec2::new(-24.0, -40.0))
                    .interactable(false)
                    .show(ctx, |ui| {
                        Frame::new()
                            .fill(pal.surface)
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(14, 9))
                            .stroke(Stroke::new(1.0_f32, accent))
                            .show(ui, |ui| {
                                ui.set_max_width(420.0);
                                ui.horizontal(|ui| {
                                    let (r, _) =
                                        ui.allocate_exact_size(Vec2::splat(7.0), Sense::hover());
                                    ui.painter().circle_filled(r.center(), 3.5, accent);
                                    ui.add(
                                        egui::Label::new(regular(&toast.text, 12.5, pal.ink))
                                            .wrap(),
                                    );
                                });
                            });
                    });
            }
        }
    }

    fn native_owner(&self) -> (Language, windows::Win32::Foundation::HWND) {
        let st = self.state.borrow();
        let owner = find_current_process_main_window_hwnd()
            .or_else(|| st.bridge.as_ref().map(Win32PlatformBridge::raw_hwnd))
            .unwrap_or_default();
        (st.lang(), owner)
    }

    fn choose_destination(
        &self,
        choose: impl FnOnce(Language, windows::Win32::Foundation::HWND) -> Option<PathBuf>,
    ) -> Option<PathBuf> {
        // Win32 can re-enter the event loop here. Release all RefCell borrows
        // before showing a dialog and ignore a late answer during shutdown.
        if self.state.borrow().modal_dialog_open {
            return None;
        }
        self.state.borrow_mut().modal_dialog_open = true;
        let (lang, owner) = self.native_owner();
        let result = choose(lang, owner);
        let mut st = self.state.borrow_mut();
        st.modal_dialog_open = false;
        if st.quit_requested { None } else { result }
    }

    pub(super) fn run_actions(&self, mut actions: PendingActions) {
        // The native dialog can re-enter the Win32 message loop.
        let tray_export_requested = {
            let mut st = self.state.borrow_mut();
            if st.pending_tray_export_pdf && !st.modal_dialog_open {
                st.pending_tray_export_pdf = false;
                true
            } else {
                false
            }
        };
        if tray_export_requested && actions.export_pdf.is_none() {
            let mut st = self.state.borrow_mut();
            let lang = st.lang();
            let a4_fit = st.a4_fit;
            let sessions = &st.sessions;
            if let Some(session) = sessions.iter().find(|sess| sess.slide_count > 0) {
                actions.export_pdf = Some(DeferredPdfExport {
                    session_ids: vec![session.session_id.clone()],
                    slide_ids: None,
                    layout: if a4_fit {
                        PdfLayoutMode::A4Fit
                    } else {
                        PdfLayoutMode::OriginalAspect
                    },
                });
            } else {
                st.push_toast(tr(lang).tray_no_session_to_export, false);
            }
        }

        if let Some(req) = actions.export_pdf {
            let name = if req.session_ids.len() > 1 {
                "merged_meeting_slides.pdf"
            } else {
                "meeting_slides.pdf"
            };
            if let Some(output_path) =
                self.choose_destination(|lang, owner| save_pdf_dialog_localized(owner, name, lang))
            {
                self.state.borrow_mut().send_cmd(UiCommand::ExportPdf {
                    session_ids: req.session_ids,
                    slide_ids: req.slide_ids,
                    output_path,
                    layout: req.layout,
                });
            }
        }
        if let Some((session_id, slide_ids)) = actions.export_images
            && let Some(output_dir) = self.choose_destination(|lang, owner| {
                pick_folder_dialog(
                    owner,
                    match lang {
                        Language::ZhCn => "选择图片保存目录",
                        Language::EnUs => "Choose a folder for images",
                    },
                )
            })
        {
            self.state.borrow_mut().send_cmd(UiCommand::ExportImages {
                session_id,
                slide_ids,
                output_dir,
            });
        }

        if let Some(path) = actions.open_orig
            && let Err(err) = open_path_in_shell(&path)
        {
            self.state.borrow_mut().push_toast(err.to_string(), true);
        }

        if let Some(path) = actions.reveal_path
            && let Err(err) = reveal_path_in_explorer(&path)
        {
            self.state.borrow_mut().push_toast(err.to_string(), true);
        }

        if let Some(path) = actions.copy_path {
            let (lang, owner_hwnd) = self.native_owner();
            match decode_png_to_rgba(&path) {
                Ok(frame) => {
                    if let Err(err) = copy_frame_to_clipboard_cf_dib(owner_hwnd, &frame) {
                        self.state.borrow_mut().push_toast(err.to_string(), true);
                    } else {
                        self.state
                            .borrow_mut()
                            .push_toast(tr(lang).gallery_copied_toast, false);
                    }
                }
                Err(err) => {
                    self.state.borrow_mut().push_toast(err.to_string(), true);
                }
            }
        }
    }
}
