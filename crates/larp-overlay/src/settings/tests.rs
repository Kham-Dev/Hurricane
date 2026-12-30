use super::layout::*;
use super::*;
use crate::{text::measure, widgets, Rect};

fn setting(label: &str, control: Control) -> Row {
    Row::Setting(Setting { label: label.into(), control, changed: false, tag: None })
}

fn page() -> SettingsView {
    let mut rows = vec![
        Row::Heading { title: "Image quality".into(), note: None, major: false },
        setting("Upscaling", Control::Stepper { value: "DLSS".into(), index: 1, count: 4 }),
        setting("HDR", Control::Switch(true)),
        setting("Peak brightness", Control::Slider { value: "1000 nits".into(), fraction: 0.5 }),
        setting("Special ability", Control::Key { text: "CapsLock, Mouse4".into(), listening: false }),
        setting("Reset mouse and keyboard", Control::Button("Reset".into())),
        setting("Resolution", Control::Fixed("1920×1080".into())),
    ];
    rows.extend(vec![setting("Shadows", Control::Switch(false)); 10]);
    rows.push(Row::Heading {
        title: "Engine overrides".into(),
        note: Some("Some settings can break the picture. ".repeat(3)),
        major: true,
    });
    rows.extend(vec![setting("Sun shadows", Control::Switch(true)); 12]);
    SettingsView {
        version: "0.7.8".into(),
        gpu_name: Some("NVIDIA GeForce RTX 4090".into()),
        cpu_name: Some("AMD Ryzen 7 9800X3D 8-Core".into()),
        tabs: ["Graphics", "Display", "Controls", "Key bindings", "Advanced"].map(String::from).into(),
        tab: 0,
        limiter: None,
        fps: None,
        vram: Some(Vram::default()),
        rows,
        selected: 1,
        scroll: 0.0,
        info: Info {
            title: "Neural Rendering resolution".into(),
            notice: None,
            about: "A long description of how the picture changes. ".repeat(12),
            facts: vec![("Applies".into(), "Next start".into()), ("Default".into(), "On".into())],
            reset: true,
        },
        status: None,
        hints: vec![],
        hover: None,
    }
}

fn control(view: &SettingsView, index: usize) -> Rect {
    let list = List::new(view);
    let (_, row, _) = list.visible_rows().find(|(i, _, _)| *i == index).unwrap();
    let Row::Setting(setting) = &view.rows[index] else { panic!("expected setting") };
    control_rect(&setting.control, row.center().y)
}

#[test]
fn pointer_hits_controls_before_their_rows() {
    let view = page();
    let mut right = EDGE;
    for (i, rect) in tabs(&view) {
        assert!(rect.x >= right && rect.right() <= SIZE.width - EDGE + 0.1);
        assert!(measure(&view.tabs[i], TAB) <= rect.inset(5.0).width);
        assert_eq!(view.target(rect.center()), Some(Target::Tab(i)));
        right = rect.right();
    }
    let step = widgets::stepper_parts(control(&view, 1));
    let card = InfoCard::new(&view);
    assert!(!card.about.is_empty() && card.about.len() <= 10);
    assert_eq!(card.fact_count, view.info.facts.len());
    assert!(card.rect.y > VRAM.bottom());
    assert!(card.rect.bottom() < FOOT.y);
    let reset = card.reset.unwrap();
    assert!(card.rect.contains(reset.center()));
    assert_eq!(
        crate::text::fit(RESET, widgets::BUTTON_STYLE, reset.width - widgets::BUTTON_PADDING * 2.0 + 0.001),
        RESET,
        "Reset to default must never truncate"
    );
    for (bounds, expected) in [
        (CLOSE, Target::Close),
        (step.previous, Target::Previous(1)),
        (step.next, Target::Next(1)),
        (step.value, Target::Row(1)),
        (control(&view, 2), Target::Switch(2)),
        (control(&view, 3), Target::Slider(3, 0.5)),
        (control(&view, 4), Target::Press(4)),
        (control(&view, 5), Target::Press(5)),
        (control(&view, 6), Target::Row(6)),
        (card.reset.unwrap(), Target::Reset),
        (List::new(&view).thumb().unwrap(), Target::Scrollbar(0.0)),
    ] {
        assert!(bounds.height >= 24.0);
        assert_eq!(view.target(bounds.center()), Some(expected));
    }
    assert_eq!(view.target(Point::new(-1.0, LIST.y)), None);
    assert_eq!(view.target(Point::new(LABEL_X, LIST.y + 16.0)), None);
}

#[test]
fn long_values_leave_room_for_the_label_tag_and_dot() {
    let mut setting = Setting {
        label: "Texture distance, medium mat.".into(),
        control: Control::Fixed("1920×1080".into()),
        changed: true,
        tag: Some("Environment".into()),
    };
    let bounds = control_rect(&setting.control, 0.0);
    assert_eq!(label(&setting, bounds).text, setting.label);
    setting.label = setting.label.repeat(4);
    let shortened = label(&setting, bounds);
    assert!(shortened.text.ends_with('…'));
    assert!(shortened.tag.unwrap().right() < shortened.dot.unwrap().x);
    assert!(shortened.dot.unwrap().x + DOT_RADIUS < bounds.x);
    let mut view = page();
    let track = control(&view, 3);
    if let Row::Setting(s) = &mut view.rows[3] {
        s.control = Control::Slider { value: "400 nits".into(), fraction: 0.0 };
    }
    assert_eq!(control(&view, 3), track);
}

#[test]
fn a_notice_stays_whole_and_never_pushes_the_facts_or_reset_out() {
    let mut view = page();
    let notice = "DLSS was not loaded when the game started. On RTX 20 and 30, turn on Unlock frame generation or DLSS \
                  INT8 in the launcher, then restart the game. To use frame generation now, pick FSR.";
    view.info.title = "Frame generation type".into();
    view.info.notice = Some(notice.into());
    view.info.facts = ["Applies", "Generating now", "Ready now", "Default"].map(|f| (f.into(), "FSR".into())).into();
    for (about, shown) in [("Short.".to_owned(), true), ("A long description. ".repeat(40), false)] {
        view.info.about = about;
        let card = InfoCard::new(&view);
        assert_eq!(card.notice.join(" "), notice);
        assert_eq!(!card.about.is_empty(), shown);
        assert_eq!(card.fact_count, 4);
        let notice_end = card.notice_box.map_or(card.notice_y, |r| r.bottom());
        assert!(card.about_y >= notice_end && card.facts_y > card.about_y);
        assert!(card.rect.bottom() < FOOT.y && card.rect.contains(card.reset.unwrap().center()));
        assert_eq!(view.target(card.reset.unwrap().center()), Some(Target::Reset));
    }
    // A warning tag uses the warning colour inside its tag box, and only then.
    let theme = Theme::EMBER;
    view.info = Info::default();
    let tag_has_warn = |view: &SettingsView| {
        let p = view.draw(&theme, 1.0);
        let list = List::new(view);
        let (_, row_rect, _) = list.visible_rows().find(|(i, _, _)| *i == 1).unwrap();
        let Row::Setting(s) = &view.rows[1] else { unreachable!() };
        let ctrl = control_rect(&s.control, row_rect.center().y);
        let tb = label(s, ctrl).tag.unwrap();
        let x0 = tb.x.floor().max(0.0) as usize;
        let x1 = (tb.right().ceil() as usize).min(p.width as usize);
        let y0 = tb.y.floor().max(0.0) as usize;
        let y1 = (tb.bottom().ceil() as usize).min(p.height as usize);
        (y0..y1).any(|y| (x0..x1).any(|x| p.pixels[y * p.width as usize + x] == theme.warn.0))
    };
    for warn in [false, true] {
        if let Row::Setting(s) = &mut view.rows[1] {
            s.tag = Some(Tag { text: "Restart required".into(), warn });
        }
        assert_eq!(tag_has_warn(&view), warn);
    }
}

#[test]
fn partial_rows_only_receive_hits_inside_the_clip() {
    let mut view = page();
    let switch = control(&view, 2).center();
    view.scroll = switch.y - LIST.y;
    assert_eq!(view.target(Point::new(switch.x, LIST.y - 1.0)), None);
    assert_eq!(view.target(Point::new(switch.x, LIST.y + 1.0)), Some(Target::Switch(2)));
    let bottom = control(&view, 14).center();
    view.scroll += bottom.y - LIST.bottom();
    assert_eq!(view.target(Point::new(bottom.x, LIST.bottom() - 1.0)), Some(Target::Switch(14)));
    assert_eq!(view.target(Point::new(bottom.x, LIST.bottom())), None);
}

#[test]
fn drag_continues_outside_the_control_and_clamps_at_either_end() {
    let mut view = page();
    let x = control(&view, 3).center().x;
    let before = Point::new(-100.0, -100.0);
    let after = Point::new(SIZE.width + 100.0, SIZE.height + 100.0);
    view.scroll = view.scroll_most();
    assert_eq!(view.slider_fraction(3, before), 0.0);
    assert_eq!(view.slider_fraction(3, Point::new(x, after.y)), 0.5);
    assert_eq!(view.slider_fraction(3, after), 1.0);
    assert_eq!(view.scroll_at(before), 0.0);
    assert_eq!(view.scroll_at(after), view.scroll);
    view.scroll *= 0.4;
    let thumb = List::new(&view).thumb().unwrap();
    assert!((view.scroll_at(thumb.center()) - view.scroll).abs() < 0.001);
    assert!(matches!(view.target(Point::new(TRACK.x + 0.5, thumb.y)), Some(Target::Scrollbar(_))));
}

#[test]
fn navigation_keeps_each_row_and_its_heading_visible() {
    let mut view = page();
    let most = view.scroll_most();
    for start in [0.0, most * 0.5, most] {
        for i in 0..view.rows.len() {
            view.scroll = start;
            view.scroll = view.scroll_to(i);
            let list = List::new(&view);
            let (_, rect, _) = list.visible_rows().find(|(n, _, _)| *n == i).unwrap();
            assert!(rect.y >= LIST.y && rect.bottom() <= LIST.bottom());
            if i > 0 && matches!(view.rows[i - 1], Row::Heading { .. }) {
                let (_, heading, _) = list.visible_rows().find(|(n, _, _)| *n == i - 1).unwrap();
                assert!(heading.y >= LIST.y);
            }
            assert_eq!(view.scroll_to(i), view.scroll);
        }
    }
    assert_eq!(view.scroll_to(1), 0.0);
    view.scroll = 0.0;
    assert_eq!(view.scroll_to(view.rows.len() - 1), most);
}

#[test]
fn empty_page_has_no_scroll_or_row_targets() {
    let mut view = page();
    view.rows.clear();
    view.tabs.clear();
    view.info = Info::default();
    view.vram = None;
    view.scroll = 100.0;
    assert_eq!(view.scroll_most(), 0.0);
    assert_eq!(view.scroll_at(TRACK.center()), 0.0);
    assert_eq!(view.scroll_to(0), 0.0);
    assert_eq!(view.slider_fraction(0, LIST.center()), 0.0);
    assert_eq!(view.target(LIST.center()), None);
    assert_eq!(view.target(TRACK.center()), None);
    assert_eq!(view.target(LOGO.center()), None);
    let picture = view.draw(&Theme::EMBER, 1.0);
    assert_eq!(picture.width, SIZE.width as u32);
}

#[test]
fn menu_hud_and_notices_keep_valid_glass_opacity_and_solid_ink() {
    use crate::{Notice, PerfView};
    let progress = Notice::Progress {
        headline: "Preparing shaders".into(), detail: None, done: Some((1, 2)), warning: None,
    };
    let perf = PerfView { fps: Some(60.0), frame_ms: Some(16.7), frames_ms: vec![16.7; 120], ..Default::default() };
    for preset in ["paper", "ember", "hurricane"] {
        let theme = Theme::parse(preset);
        for opacity in [40u32, 62, 80, 100] {
            let menu = page().draw_with_opacity(&theme, 1.0, opacity);
            let hud = perf.draw_with_opacity(&theme, 1.0, opacity);
            let note = progress.draw_with_opacity(&theme, 1.0, 520.0, opacity);
            assert_eq!(menu.corner, 0);
            assert!(hud.corner >= 9);
            assert_eq!(note.alpha[0], 0);
            // See-Through F10 keeps backdrop strictly airier than smoked cards.
            let u = opacity.clamp(35, 100) as f32 / 100.0;
            let back_a = ((u * 0.44).clamp(0.16, 0.56) * 255.0).round() as u8;
            let card_a = ((u * 1.08).clamp(0.56, 0.90) * 255.0).round() as u8;
            assert!(back_a < card_a, "backdrop must stay airier than cards at {opacity}%");
            assert!(menu.alpha.contains(&back_a));
            assert!(menu.alpha.contains(&card_a));
            for p in [&menu, &hud, &note] {
                assert!(p.pixels.iter().zip(&p.alpha).all(|(rgb, a)| rgb.iter().all(|v| v <= a)));
                assert!(p.pixels.iter().zip(&p.alpha).any(|(&rgb, &a)| a == 255 && rgb == theme.fg.0),
                    "{preset}, {opacity}, width {}", p.width);
            }
        }
    }
}

#[test]
fn dump_overlay_previews_when_requested() {
    let Some(dir) = std::env::var_os("LARP_UI_PREVIEW_DIR") else { return; };
    let dir = std::path::Path::new(&dir);
    let _ = std::fs::create_dir_all(dir);
    let write_ppm = |name: &str, pic: &crate::Picture| {
        let mut out = format!("P6\n{} {}\n255\n", pic.width, pic.height).into_bytes();
        out.reserve(pic.pixels.len() * 3);
        let w = pic.width.max(1) as f32;
        let h = pic.height.max(1) as f32;
        for (idx, (&rgb, &a)) in pic.pixels.iter().zip(&pic.alpha).enumerate() {
            let y = (idx as u32 / pic.width.max(1)) as f32 / h;
            let _x = (idx as u32 % pic.width.max(1)) as f32 / w;
            // Warm daylight sky/horizon backdrop behind translucent pixels.
            let bg = if y < 0.50 {
                let t = y / 0.50;
                [(75.0 + 140.0 * t) as u8, (123.0 + 55.0 * t) as u8, (176.0 - 27.0 * t) as u8]
            } else {
                let t = (y - 0.50) / 0.50;
                [(125.0 - 92.0 * t) as u8, (105.0 - 73.0 * t) as u8, (94.0 - 55.0 * t) as u8]
            };
            let inv = 255u16 - u16::from(a);
            out.push((u16::from(rgb[0]) + (u16::from(bg[0]) * inv + 127) / 255).min(255) as u8);
            out.push((u16::from(rgb[1]) + (u16::from(bg[1]) * inv + 127) / 255).min(255) as u8);
            out.push((u16::from(rgb[2]) + (u16::from(bg[2]) * inv + 127) / 255).min(255) as u8);
        }
        let _ = std::fs::write(dir.join(name), out);
    };

    let t = Theme::HURRICANE;
    let mut frames = vec![16.7f32; 160];
    frames[72] = 36.2;
    frames[73] = 28.4;

    let mini = crate::PerfView {
        version: "Hurricane-v2.6.0 · DX12".into(),
        gpu_name: Some("NVIDIA GeForce RTX 4090".into()),
        cpu_name: Some("12th Gen Intel Core i7-12700K".into()),
        fps: Some(60.0),
        frame_ms: Some(16.7),
        frames_ms: frames.clone(),
        frame_generation: Some(crate::perf::FrameGeneration { backend: "DLSS".into(), ratio: 2.0, fps: 120.0 }),
        upscaler: Some("DLSS".into()),
        render: Some(([2560, 1440], [2560, 1440])),
        lows: Some(crate::perf::Lows { one_percent_ms: 19.2, tenth_percent_ms: 23.8, longest_ms: 36.2 }),
        gpu_percent: Some(68.0),
        limiter: None,
        full: None,
    };
    write_ppm("overlay_f9_mini.ppm", &mini.draw_with_opacity(&t, 1.5, 88));

    let mut full = mini.clone();
    full.full = Some(Box::new(crate::perf::Full {
        gpu_percent: Some(68.0),
        copied_mb: None,
        cpu: Some(crate::perf::Cpu { own: 41.0, pc: 48.0, busiest_thread: None }),
        ram: 12_562_779_340,
        ram_total: 34_359_738_368,
        vram: Some(crate::Vram { used: 10_630_044_057, target: None, budget: 24_481_313_587, pools: vec![] }),
        shared: None,
        frame_warp: None,
        pipelines: crate::perf::Pipelines { ready: 0, making: 0, queued: 0 },
    }));
    write_ppm("overlay_f9_full.ppm", &full.draw_with_opacity(&t, 1.5, 88));

    let mut sv = page();
    sv.version = "Hurricane-v2.6.0 · DX12".into();
    sv.tabs = vec!["Picture".into(), "Engine".into(), "Keys and mouse".into()];
    sv.fps = Some(114.0);
    sv.vram = Some(crate::Vram { used: 10_630_044_057, target: None, budget: 24_481_313_587, pools: vec![] });
    if let Row::Setting(s) = &mut sv.rows[1] {
        s.tag = Some(Tag { text: "Next start".into(), warn: false });
        s.changed = true;
    }
    sv.hints = vec![
        crate::KeyHint { keys: vec!["F10".into(), "Esc".into()], action: "Close".into() },
        crate::KeyHint { keys: vec!["↑".into(), "↓".into()], action: "Select".into() },
        crate::KeyHint { keys: vec!["←".into(), "→".into()], action: "Change".into() },
        crate::KeyHint { keys: vec!["Tab".into()], action: "Switch tab".into() },
    ];
    write_ppm("overlay_f10.ppm", &sv.draw_with_opacity(&t, 0.85, 82));
}
