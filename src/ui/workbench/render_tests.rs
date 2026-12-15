use super::*;

fn wait<T>(f: impl std::future::Future<Output = T>) -> T {
    let mut f = std::pin::pin!(f);
    let deadline = Instant::now() + Duration::from_secs(30);
    let mut cx = std::task::Context::from_waker(std::task::Waker::noop());
    loop {
        if let std::task::Poll::Ready(v) = f.as_mut().poll(&mut cx) {
            return v;
        }
        assert!(Instant::now() < deadline, "GPU initialization timed out");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[test]
#[ignore = "Render synthetic workbench screenshots using a DX12 device"]
fn render_review() {
    use eframe::egui_wgpu::{Renderer, ScreenDescriptor};
    let root = PathBuf::from("target/ui-review").join(format!(
        "render-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_micros()
    ));
    std::fs::create_dir_all(&root).unwrap();
    let mut app = test_app(&root);
    let ctx = app.state.borrow().egui_ctx.clone();
    let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
        backends: wgpu::Backends::DX12,
        ..Default::default()
    });
    let adapter = wait(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = wait(adapter.request_device(&Default::default())).unwrap();
    let format = wgpu::TextureFormat::Rgba8Unorm;
    let mut renderer = Renderer::new(&device, format, Default::default());
    let mut save = |app: &mut MeetingCaptureWorkbenchApp, name: &str, w: u32, h: u32| {
        let mut output = egui::FullOutput::default();
        for _ in 0..10 {
            output.append(render(app, w as f32, h as f32));
            std::thread::sleep(Duration::from_millis(20));
        }
        let jobs = ctx.tessellate(output.shapes, output.pixels_per_point);
        for (id, delta) in &output.textures_delta.set {
            renderer.update_texture(&device, &queue, *id, delta);
        }
        let screen = ScreenDescriptor {
            size_in_pixels: [w, h],
            pixels_per_point: 1.0,
        };
        let size = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let tex = device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = tex.create_view(&Default::default());
        let pitch = (4 * w).div_ceil(256) * 256;
        let buf = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (pitch * h) as u64,
            usage: wgpu::BufferUsages::MAP_READ | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut enc = device.create_command_encoder(&Default::default());
        let cb = renderer.update_buffers(&device, &queue, &mut enc, &jobs, &screen);
        {
            let mut pass = enc
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: None,
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        depth_slice: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::WHITE),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                })
                .forget_lifetime();
            renderer.render(&mut pass, &jobs, &screen);
        }
        enc.copy_texture_to_buffer(
            tex.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buf,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(pitch),
                    rows_per_image: Some(h),
                },
            },
            size,
        );
        queue.submit(cb.into_iter().chain([enc.finish()]));
        buf.slice(..).map_async(wgpu::MapMode::Read, |r| r.unwrap());
        device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
        let data = buf.slice(..).get_mapped_range();
        let rgba: Vec<u8> = data
            .chunks_exact(pitch as usize)
            .flat_map(|r| r[..(w * 4) as usize].iter().copied())
            .collect();
        image::save_buffer(
            format!("target/ui-review/{name}.png"),
            &rgba,
            w,
            h,
            image::ColorType::Rgba8,
        )
        .unwrap();
        for id in &output.textures_delta.free {
            renderer.free_texture(id);
        }
    };
    save(&mut app, "workspace", 1060, 700);
    let candidates = std::mem::take(&mut app.state.borrow_mut().candidates);
    save(&mut app, "no-windows", 840, 560);
    app.state.borrow_mut().candidates = candidates;
    app.state.borrow_mut().active_tab = WorkbenchTab::Settings;
    save(&mut app, "settings", 1060, 805);
    {
        let mut st = app.state.borrow_mut();
        st.draft_config.floating_bar.compact = true;
        st.draft_config.floating_bar.transparency = 28;
        st.draft_config.floating_bar.background = [14, 104, 98];
    }
    save(&mut app, "floating-compact", 840, 805);
    {
        let mut st = app.state.borrow_mut();
        st.draft_config.floating_bar = crate::FloatingBarSettings::default();
        st.settings_dirty = false;
    }
    app.state.borrow_mut().active_tab = WorkbenchTab::Gallery;
    save(&mut app, "empty", 840, 560);
    let mut mgr = SessionManager::new(&root);
    let sess = mgr
        .create_session(
            "产品设计周会",
            crate::AppKind::TencentMeeting,
            NormalizedRoi::full(),
        )
        .unwrap();
    for i in 1..=12 {
        let mut img = image::RgbaImage::from_pixel(480, 270, image::Rgba([255, 255, 255, 255]));
        for (x, y, pixel) in img.enumerate_pixels_mut() {
            if x < 10
                || (x > 35 && x < 230 && (33..50).contains(&y))
                || ((35..430).contains(&x)
                    && (90..235).contains(&y)
                    && x % 50 < 30
                    && (235 - y) < (x / 50 * 71 + i * 24) % 142)
            {
                *pixel = image::Rgba([33, 87 + (i * 9) as u8, 202, 255]);
            }
        }
        mgr.append_slide(
            SlideRecord {
                slide_id: i as u64,
                index: i,
                captured_mono_ms: i as u64 * 280000,
                captured_at_utc: "2026-12-11T07:32:15Z".into(),
                ..Default::default()
            },
            &crate::RawImageFrame {
                width: 480,
                height: 270,
                format: crate::PixelFormat::Rgba8,
                data: img.into_raw(),
            },
        )
        .unwrap();
    }
    mgr.complete_with_audio(
        Some(crate::session::AudioTrack {
            source: AudioMode::System,
            duration_ms: 3_700_000,
        }),
        Some,
    )
    .unwrap();
    {
        let mut st = app.state.borrow_mut();
        st.reload_sessions(mgr.list_sessions().unwrap());
        wait_for_session(&mut st);
        st.selected_slide_ids.insert(2);
    }
    save(&mut app, "gallery", 1060, 700);
    {
        let mut st = app.state.borrow_mut();
        st.player.as_mut().unwrap().seek(315_000).unwrap();
        st.force_reload_gallery = true;
        st.reload_sessions(mgr.list_sessions().unwrap());
        wait_for_session(&mut st);
        assert_eq!(st.player.as_ref().unwrap().position(), 315_000);
        st.cued_slide = None;
    }
    app.state.borrow_mut().pending_delete = Some(gallery::DeleteRequest::Slides {
        session: sess.session_id().into(),
        ids: vec![1, 2],
    });
    save(&mut app, "delete", 840, 560);
    app.state.borrow_mut().pending_delete = None;
    {
        let mut st = app.state.borrow_mut();
        st.config.language = Language::EnUs;
        st.config.theme = UiTheme::Dark;
        st.draft_config = st.config.clone();
    }
    save(&mut app, "gallery-en", 840, 560);
    app.state.borrow_mut().open_lightbox_for_slide(1);
    save(&mut app, "lightbox", 840, 560);
    {
        let mut st = app.state.borrow_mut();
        st.lightbox.close();
        st.active_tab = WorkbenchTab::Workspace;
        st.status = CaptureStatus::Capturing;
        st.bound_target = Some(sample_window());
        st.active_session_slide_count = 12;
        st.orchestrator
            .simulate_recording_status(AudioMode::SystemAndMic);
        st.recent_slides = st.displayed_slides.clone();
        st.recent_session_id = Some(sess.session_id().to_owned());
        st.recent_session_dir = Some(sess.session_dir);
    }
    save(&mut app, "live", 840, 560);
    assert_eq!(app.state.borrow().recording_mode, AudioMode::SystemAndMic);
    {
        let mut st = app.state.borrow_mut();
        st.config.language = Language::ZhCn;
        st.config.theme = UiTheme::Light;
        st.orchestrator.simulate_recording_status(AudioMode::Off);
    }
    save(&mut app, "background", 840, 560);
    {
        let mut st = app.state.borrow_mut();
        st.config.language = Language::EnUs;
        st.config.theme = UiTheme::Dark;
    }
    app.state.borrow_mut().active_tab = WorkbenchTab::Settings;
    app.state.borrow_mut().draft_config.audio_mode = AudioMode::SystemAndMic;
    app.state.borrow_mut().settings_dirty = true;
    save(&mut app, "settings-en", 840, 560);
    app.state.borrow_mut().draft_config.floating_bar.background = [243, 247, 254];
    save(&mut app, "floating-en", 840, 860);
    {
        let mut st = app.state.borrow_mut();
        st.config.language = Language::ZhCn;
        st.config.theme = UiTheme::Light;
        st.active_tab = WorkbenchTab::Gallery;
        st.status = CaptureStatus::Idle;
        st.orchestrator.simulate_recording_status(AudioMode::Off);
        st.displayed_slides.clear();
        st.preview_slide_id = None;
        st.sessions[0].slide_count = 0;
    }
    save(&mut app, "recording-only", 840, 560);
    drop(app);
    std::fs::remove_dir_all(root).unwrap();
}
