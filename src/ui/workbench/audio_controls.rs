use super::*;
use crate::audio::player::Player;

impl SharedState {
    pub(super) fn stop_playback(&mut self) {
        if let Some(player) = &mut self.player {
            player.stop();
        }
    }

    pub(super) fn set_recording(&mut self, mode: AudioMode) {
        self.recording_mode = mode;
        if let Some(bridge) = &self.bridge {
            bridge.set_recording(mode);
        }
    }
}

pub(super) fn recording_label(lang: Language, mode: AudioMode) -> &'static str {
    match (lang, mode) {
        (Language::ZhCn, AudioMode::SystemAndMic) => "录音中 · 系统与麦克风",
        (Language::ZhCn, AudioMode::System) => "录音中 · 系统声音",
        (Language::EnUs, AudioMode::SystemAndMic) => "Recording system + mic",
        (Language::EnUs, AudioMode::System) => "Recording system audio",
        (_, AudioMode::Off) => "",
    }
}

fn source_label(lang: Language, mode: AudioMode) -> &'static str {
    match (lang, mode) {
        (Language::ZhCn, AudioMode::Off) => "不录音",
        (Language::ZhCn, AudioMode::System) => "录系统声音",
        (Language::ZhCn, AudioMode::SystemAndMic) => "系统声音和麦克风",
        (Language::EnUs, AudioMode::Off) => "Audio off",
        (Language::EnUs, AudioMode::System) => "System audio",
        (Language::EnUs, AudioMode::SystemAndMic) => "System + mic",
    }
}

fn source_hint(lang: Language) -> &'static str {
    match lang {
        Language::ZhCn => "系统声音包括默认播放设备上其他应用的声音。请先征得参会人同意。",
        Language::EnUs => {
            "This includes other apps on the default output. Get participants’ consent first."
        }
    }
}

pub(super) fn source_picker(ui: &mut egui::Ui, st: &mut SharedState, pal: &Palette) {
    let lang = st.lang();
    let mut mode = st.config.audio_mode;
    egui::ComboBox::from_id_salt("recording_source")
        .width(156.0)
        .height(180.)
        .selected_text(regular(source_label(lang, mode), 13., pal.ink))
        .show_ui(ui, |ui| {
            ui.set_width(242.);
            for opt in [AudioMode::Off, AudioMode::System, AudioMode::SystemAndMic] {
                ui.selectable_value(&mut mode, opt, source_label(lang, opt));
            }
            ui.separator();
            ui.add(egui::Label::new(regular(source_hint(lang), 12., pal.secondary)).wrap());
        })
        .response
        .on_hover_text(source_hint(lang));
    if mode != st.config.audio_mode {
        let mut cfg = st.config.clone();
        cfg.audio_mode = mode;
        if st.commit_config(cfg) {
            st.draft_config.audio_mode = mode;
        }
    }
}

pub(super) fn settings(ui: &mut egui::Ui, st: &mut SharedState, pal: &Palette) {
    let lang = st.lang();
    let zh = lang == Language::ZhCn;
    let mut record = st.draft_config.audio_mode != AudioMode::Off;
    let mut mic = st.draft_config.audio_mode == AudioMode::SystemAndMic;
    let mut changed = false;
    settings::pref_section(
        ui,
        pal,
        if zh { "会议录音" } else { "Meeting audio" },
        |ui| {
            settings::pref_toggle_row(
                ui,
                pal,
                if zh {
                    "开始采集时自动录制系统声音"
                } else {
                    "Record system audio when capture starts"
                },
                &mut record,
                &mut changed,
            );
            if record {
                hairline(ui, pal.divider);
                settings::pref_toggle_row(
                    ui,
                    pal,
                    if zh {
                        "同时录制默认麦克风"
                    } else {
                        "Include the default microphone"
                    },
                    &mut mic,
                    &mut changed,
                );
                ui.add(egui::Label::new(regular(source_hint(lang), 12., pal.secondary)).wrap());
                ui.add_space(5.);
            }
            if !matches!(st.status, CaptureStatus::Idle | CaptureStatus::Error(_)) {
                ui.label(regular(
                    if zh {
                        "录音设置从下次采集生效。"
                    } else {
                        "Audio changes apply to the next session."
                    },
                    12.,
                    pal.muted,
                ));
            }
        },
    );
    if changed {
        st.draft_config.audio_mode = if !record {
            AudioMode::Off
        } else if mic {
            AudioMode::SystemAndMic
        } else {
            AudioMode::System
        };
        st.settings_dirty = true;
    }
}

pub(super) fn format_time(ms: u64) -> String {
    let sec = ms / 1000;
    if sec >= 3600 {
        format!("{}:{:02}:{:02}", sec / 3600, sec / 60 % 60, sec % 60)
    } else {
        format!("{:02}:{:02}", sec / 60, sec % 60)
    }
}

pub(super) fn recording_only(ui: &mut egui::Ui, st: &mut SharedState, pal: &Palette) {
    let lang = st.lang();
    ui.add_space(((ui.available_height() - 178.) * 0.42).max(0.));
    ui.vertical_centered(|ui| {
        let (r, _) = ui.allocate_exact_size(Vec2::splat(60.), Sense::hover());
        let p = ui.painter();
        p.circle_filled(r.center(), 29., pal.accent_soft);
        for (i, h) in [10., 22., 34., 18., 26., 12.].into_iter().enumerate() {
            let center = r.center() + Vec2::new((i as f32 - 2.5) * 5.5, 0.);
            p.rect_filled(
                Rect::from_center_size(center, Vec2::new(3., h)),
                2,
                pal.accent,
            );
        }
        let title = match lang {
            Language::ZhCn => "会议录音",
            Language::EnUs => "Meeting recording",
        };
        ui.label(bold(title, 17., pal.ink));
    });
    transport(ui, st, pal);
    ui.vertical_centered(|ui| {
        if let Some(id) = st.selected_session_id.clone()
            && quiet_link_button(ui, tr(lang).btn_open_folder, pal.secondary, pal.accent).clicked()
        {
            st.send_cmd(UiCommand::OpenSessionFolder(Some(id)));
        }
    });
}

pub(super) fn transport(ui: &mut egui::Ui, st: &mut SharedState, pal: &Palette) {
    let lang = st.lang();
    let marker = st.preview_slide().and_then(|s| s.audio_offset_ms);
    let Some(player) = &mut st.player else { return };
    if st.recording_mode != AudioMode::Off {
        ui.label(regular(
            if lang == Language::ZhCn {
                "录音期间暂停回放"
            } else {
                "Playback disabled during recording"
            },
            12.5,
            pal.secondary,
        ));
        return;
    }
    let changed = st.cued_slide != st.preview_slide_id;
    st.cued_slide = st.preview_slide_id;
    let mut picked = None;
    let result = ui
        .horizontal(|ui| -> std::io::Result<()> {
            ui.set_height(32.);
            ui.spacing_mut().item_spacing.x = 7.;
            ui.spacing_mut().button_padding = Vec2::new(9., 5.);
            if changed && let Some(ms) = marker {
                player.seek(ms)?;
            }
            if player.playing() {
                player.poll()?;
                ui.ctx().request_repaint_after(Duration::from_millis(100));
            }
            let label = match (lang, player.playing()) {
                (Language::ZhCn, true) => "暂停",
                (Language::ZhCn, false) => "播放",
                (Language::EnUs, true) => "Pause",
                (Language::EnUs, false) => "Play",
            };
            if primary_shutter_button(ui, label, pal.accent_btn).clicked() {
                player.toggle()?;
                ui.ctx().request_repaint();
            }
            let time = format!(
                "{} / {}",
                format_time(player.position()),
                format_time(player.duration())
            );
            ui.with_layout(
                Layout::right_to_left(Align::Center),
                |ui| -> std::io::Result<()> {
                    if let Some(ms) = marker {
                        let cue = if lang == Language::ZhCn {
                            "从本页播放"
                        } else {
                            "Play from slide"
                        };
                        if quiet_link_button(ui, cue, pal.accent, pal.ink)
                            .on_hover_text(format_time(ms))
                            .clicked()
                        {
                            player.play_from(ms)?;
                            ui.ctx().request_repaint();
                        }
                    }
                    ui.label(regular(time, 11.5, pal.secondary));
                    picked = scrubber(ui, pal, player, &st.library.markers, marker, lang)?;
                    Ok(())
                },
            )
            .inner
        })
        .inner;
    if let Some(id) = picked {
        st.preview_slide_id = Some(id);
        st.cued_slide = Some(id);
        st.scroll_to_cue = true;
    }
    if let Err(err) = result {
        player.stop();
        tracing::warn!(error=%err,"Playback failed");
        st.push_toast(
            if lang == Language::ZhCn {
                "无法播放录音，请检查文件和播放设备。"
            } else {
                "Check the recording file and audio device."
            },
            true,
        );
    }
}

#[derive(Clone, Copy, Debug)]
struct Marker {
    ms: u64,
    slide_id: u64,
    index: u32,
    order: usize,
}

#[derive(Default)]
pub(super) struct Markers(Vec<Marker>);

impl Markers {
    pub(super) fn new(slides: &[SlideRecord]) -> Self {
        let mut markers: Vec<_> = slides
            .iter()
            .enumerate()
            .filter_map(|(order, s)| {
                Some(Marker {
                    ms: s.audio_offset_ms?,
                    slide_id: s.slide_id,
                    index: s.index,
                    order,
                })
            })
            .collect();
        markers.sort_by_key(|m| m.ms);
        // Stable ordering keeps the first displayed page for simultaneous cues.
        markers.dedup_by_key(|m| m.ms);
        Self(markers)
    }

    fn nearest(&self, x: f32, at: impl Fn(u64) -> f32) -> Option<Marker> {
        let split = self.0.partition_point(|m| at(m.ms) < x);
        self.0[split.saturating_sub(1)..(split + 1).min(self.0.len())]
            .iter()
            .copied()
            .map(|m| ((at(m.ms) - x).abs(), m))
            .filter(|(dx, _)| *dx <= 5.)
            .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.order.cmp(&b.1.order)))
            .map(|(_, m)| m)
    }

    fn ticks(&self, at: impl Fn(u64) -> f32, ppp: f32, mut draw: impl FnMut(f32)) {
        // Paint at most one line per physical pixel. All cues remain seekable.
        let mut rest = &self.0[..];
        while let Some((marker, tail)) = rest.split_first() {
            let x = at(marker.ms);
            draw(x);
            let pixel = (x * ppp).round();
            rest = if tail
                .first()
                .is_some_and(|m| (at(m.ms) * ppp).round() == pixel)
            {
                &tail[tail.partition_point(|m| (at(m.ms) * ppp).round() == pixel)..]
            } else {
                tail
            };
        }
    }
}

fn scrubber(
    ui: &mut egui::Ui,
    pal: &Palette,
    player: &mut Player,
    markers: &Markers,
    selected: Option<u64>,
    lang: Language,
) -> std::io::Result<Option<u64>> {
    let (r, resp) = ui.allocate_exact_size(
        Vec2::new(ui.available_width().max(30.), 28.),
        Sense::click_and_drag(),
    );
    let bar = r.shrink2(Vec2::new(5., 12.));
    let duration = player.duration().max(1);
    let at = |ms: u64| bar.left() + bar.width() * (ms.min(duration) as f32 / duration as f32);
    let to_ms =
        |x: f32| (((x - bar.left()) / bar.width()).clamp(0., 1.) * duration as f32).round() as u64;
    let pointer = resp.interact_pointer_pos().or_else(|| resp.hover_pos());
    let near = pointer
        .filter(|_| !resp.dragged() && !resp.drag_stopped())
        .and_then(|point| markers.nearest(point.x, at));
    let seek_ms = near
        .map(|m| m.ms)
        .or_else(|| pointer.map(|point| to_ms(point.x)));
    let p = ui.painter();
    p.rect_filled(bar, 2, pal.divider);
    let pos = at(if resp.dragged() {
        seek_ms.unwrap_or(player.position())
    } else {
        player.position()
    });
    p.rect_filled(
        Rect::from_min_max(bar.min, Pos2::new(pos, bar.bottom())),
        2,
        pal.accent,
    );
    let tick = |x, color| {
        p.vline(
            x,
            bar.center().y - 5.0..=bar.center().y + 5.0,
            Stroke::new(1.0_f32, color),
        )
    };
    markers.ticks(at, ui.ctx().pixels_per_point(), |x| {
        tick(x, pal.muted);
    });
    for ms in [selected, near.map(|m| m.ms)].into_iter().flatten() {
        tick(at(ms), pal.accent);
    }
    p.circle_filled(Pos2::new(pos, bar.center().y), 5., pal.accent);
    let mut picked = None;
    if (resp.clicked() || resp.drag_stopped())
        && let Some(ms) = seek_ms
    {
        player.seek(ms)?;
        picked = near.map(|slide| slide.slide_id);
        ui.ctx().request_repaint();
    }
    if let Some(ms) = seek_ms {
        let time = format_time(ms);
        let text = match (near, lang) {
            (Some(slide), Language::ZhCn) => format!("第 {} 页 · {time}", slide.index),
            (Some(slide), Language::EnUs) => format!("Slide {} · {time}", slide.index),
            _ => time,
        };
        resp.on_hover_cursor(egui::CursorIcon::PointingHand)
            .on_hover_text_at_pointer(text);
    }
    Ok(picked)
}

#[test]
fn click_snaps_to_the_nearest_slide_but_dragging_seeks_freely() {
    let ctx = egui::Context::default();
    let pal = Palette::from_dark_mode(false);
    let mut player = Player::new(Path::new("."), 100_000);
    let slides = [(9, 51_000), (6, 50_000)].map(|(slide_id, ms)| SlideRecord {
        slide_id,
        audio_offset_ms: Some(ms),
        ..Default::default()
    });
    let markers = Markers::new(&slides);
    let mut run = |events: Vec<egui::Event>| {
        let mut picked = None;
        let input = egui::RawInput {
            screen_rect: Some(Rect::from_min_size(Pos2::ZERO, Vec2::new(410., 28.))),
            events,
            ..Default::default()
        };
        let _ = ctx.run(input, |ctx| {
            egui::CentralPanel::default()
                .frame(egui::Frame::NONE)
                .show(ctx, |ui| {
                    picked =
                        scrubber(ui, &pal, &mut player, &markers, None, Language::ZhCn).unwrap();
                });
        });
        (picked, player.position())
    };
    let moved = |x| egui::Event::PointerMoved(Pos2::new(x, 14.));
    let button = |x, pressed| egui::Event::PointerButton {
        pos: Pos2::new(x, 14.),
        button: egui::PointerButton::Primary,
        pressed,
        modifiers: Default::default(),
    };
    run(vec![]);
    run(vec![moved(206.), button(206., true)]);
    assert_eq!(run(vec![button(206., false)]), (Some(6), 50_000));
    run(vec![moved(280.), button(280., true)]);
    run(vec![moved(206.)]);
    assert_eq!(run(vec![button(206., false)]), (None, 50_250));
    run(vec![moved(5.), button(5., true)]);
    assert_eq!(run(vec![button(5., false)]), (None, 0));
}

#[test]
fn dense_unsorted_audio_marks_keep_exact_targets_with_pixel_bounded_painting() {
    let mut slides: Vec<_> = (0..12_000)
        .rev()
        .map(|i| SlideRecord {
            slide_id: i,
            audio_offset_ms: Some(i * 1_000),
            ..Default::default()
        })
        .collect();
    slides.push(SlideRecord {
        slide_id: 42_000,
        audio_offset_ms: Some(5000),
        ..Default::default()
    });
    let markers = Markers::new(&slides);
    let at = |ms| ms as f32 / 20_000.;
    let mut painted = Vec::new();
    markers.ticks(at, 1., |x| painted.push(x.round() as u32));
    assert_eq!(painted, (0..=600).collect::<Vec<_>>());
    for id in [0, 5, 1111, 11999] {
        assert_eq!(markers.nearest(at(id * 1000), at).unwrap().slide_id, id);
    }
    assert!(markers.nearest(610., at).is_none());
}
