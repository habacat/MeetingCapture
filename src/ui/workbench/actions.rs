use super::*;
use crate::ui::win32_util::ClipboardResult;

impl SharedState {
    /// Resolve after earlier analysis and writer commands. Pin the result
    /// before the Save dialog can re-enter the message loop.
    pub(super) fn poll_tray_export(&mut self) -> Option<DeferredPdfExport> {
        if self.modal_dialog_open || self.quit_requested {
            return None;
        }
        if matches!(self.tray_export, TrayExport::Requested) {
            self.tray_export = self
                .orchestrator
                .latest_exportable()
                .map_or(TrayExport::Idle, TrayExport::Waiting);
        }
        let TrayExport::Waiting(reply) = &self.tray_export else {
            return None;
        };
        let result = match reply.try_recv() {
            Ok(result) => result,
            Err(crossbeam_channel::TryRecvError::Empty) => {
                self.egui_ctx
                    .request_repaint_after(Duration::from_millis(50));
                return None;
            }
            Err(crossbeam_channel::TryRecvError::Disconnected) => Err(
                MeetingCaptureError::Session("Meeting lookup stopped".into()),
            ),
        };
        self.tray_export = TrayExport::Idle;
        match result {
            Ok(Some(id)) => Some(DeferredPdfExport {
                session_ids: vec![id],
                slide_ids: None,
                layout: if self.a4_fit {
                    PdfLayoutMode::A4Fit
                } else {
                    PdfLayoutMode::OriginalAspect
                },
            }),
            Ok(None) => {
                self.push_toast(tr(self.lang()).tray_no_session_to_export, false);
                None
            }
            Err(err) => {
                self.push_toast(err.to_string(), true);
                None
            }
        }
    }
}

impl MeetingCaptureWorkbenchApp {
    pub(super) fn render_feedback(
        &self,
        ctx: &egui::Context,
        pal: &Palette,
        lang: Language,
        actions: &mut PendingActions,
    ) {
        {
            let feedback = self.state.borrow().export_feedback.front().cloned();
            if let Some(feedback) = feedback {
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
                        let prompt = match feedback {
                            Ok(prompt) => prompt,
                            Err(message) => {
                                let (title, close) = match lang {
                                    Language::ZhCn => ("导出失败", "关闭"),
                                    Language::EnUs => ("Export failed", "Close"),
                                };
                                ui.label(bold(title, 16., pal.danger));
                                ui.add_space(8.);
                                ui.add(egui::Label::new(regular(message, 13., pal.ink)).wrap());
                                ui.add_space(16.);
                                close_prompt = ghost_button(ui, pal, close).clicked();
                                return;
                            }
                        };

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
                    self.state.borrow_mut().export_feedback.pop_front();
                    ctx.request_repaint();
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

    fn native_owner(state: &RefCell<SharedState>) -> (Language, windows::Win32::Foundation::HWND) {
        let st = state.borrow();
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
        let (lang, owner) = Self::native_owner(&self.state);
        let result = choose(lang, owner);
        let mut st = self.state.borrow_mut();
        st.modal_dialog_open = false;
        if st.quit_requested { None } else { result }
    }

    pub(super) fn run_actions(&mut self, mut actions: PendingActions) {
        if actions.export_pdf.is_none() && actions.export_images.is_none() {
            actions.export_pdf = self.state.borrow_mut().poll_tray_export();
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
            self.clipboard.start(path);
        }
        let result = self.clipboard.poll(|dib, seq| {
            let (_, owner) = Self::native_owner(&self.state);
            dib.try_publish(owner, seq)
        });
        match result {
            Ok(None) => {}
            Ok(Some(ClipboardResult::Busy)) => self
                .state
                .borrow()
                .egui_ctx
                .request_repaint_after(Duration::from_millis(15)),
            Ok(Some(outcome)) => {
                let mut st = self.state.borrow_mut();
                let message = match (outcome, st.lang()) {
                    (ClipboardResult::Changed, Language::ZhCn) => {
                        "剪贴板已有新的内容，已取消这次复制。"
                    }
                    (ClipboardResult::Changed, Language::EnUs) => {
                        "Copy canceled because the clipboard changed."
                    }
                    (_, lang) => tr(lang).gallery_copied_toast,
                };
                st.push_toast(message, false);
            }
            Err(err) => self.state.borrow_mut().push_toast(err.to_string(), true),
        }
    }
}
