//! Hurricane Studio in-game UI adapter powered by `larp-overlay`.
//!
//! Renders Hurricane's native F9 Performance HUD (with live DLSS Frame Generation output FPS,
//! frametime graph, lows, GPU/VRAM/CPU/RAM) and full-screen Obsidian-Plum & Vice-Rose Studio
//! F10 Settings menu into premultiplied BGRA [`Pane`] buffers composited by `render::screen`.
use std::sync::{Arc, OnceLock};

use larp_overlay::perf::{Cpu, FrameGeneration, Full, Lows, Pipelines};
use larp_overlay::settings::{Control, Info, Row, SIZE as STUDIO_SIZE, Setting, Status, Tag, Target};
use larp_overlay::{KeyHint, PerfView, Picture, Point, SettingsView, Size, Theme, Vram};

use super::Pane;
use super::figures::Figures;
use super::menu::{Is, Menu};

const HUD_SCALE: f32 = 0.64;
const MIN_TEXT_SCALE: f32 = 11.0 / 13.5;

fn theme() -> Theme {
    static THEME: OnceLock<Theme> = OnceLock::new();
    *THEME.get_or_init(|| {
        let spec = std::env::var("LARP_OVERLAY_THEME").unwrap_or_default();
        Theme::parse(&spec)
    })
}

fn version_label() -> String {
    let build = option_env!("LARP_BUILD")
        .or(option_env!("HURRICANE_BUILD_ID"))
        .unwrap_or("Hurricane-v2.6.1");
    format!("{build} · DX12")
}

/// Converts a premultiplied-RGB + alpha `larp_overlay::Picture` into a premultiplied-BGRA `Pane`.
fn to_pane(at: [u32; 2], pic: Picture) -> Arc<Pane> {
    let mut texels = Vec::with_capacity(pic.pixels.len());
    for (&[r, g, b], &a) in pic.pixels.iter().zip(&pic.alpha) {
        texels.push(u32::from_le_bytes([b, g, r, a]));
    }
    Arc::new(Pane {
        at,
        size: [pic.width, pic.height],
        texels,
    })
}

/// Renders Hurricane's F9 performance HUD (compact bar when `!all`, full card when `all`).
pub(super) fn paint_perf(
    figures: &Figures,
    all: bool,
    picture: [u32; 2],
    scale_pct: u32,
    corner: u32,
    opacity: u32,
) -> Option<Arc<Pane>> {
    let [width, height] = picture;
    if width == 0 || height == 0 {
        return None;
    }
    let fps = figures.frame.filter(|&ms| ms > 0.01).map(|ms| 1000.0 / ms);
    let fg = crate::streamline::active_fg_ratio().and_then(|(ratio, backend)| {
        fps.map(|base| FrameGeneration {
            backend,
            ratio,
            fps: base * ratio,
        })
    });
    let lows = figures.slow.map(|[one, tenth, longest]| Lows {
        one_percent_ms: one,
        tenth_percent_ms: tenth,
        longest_ms: longest,
    });
    let full = all.then(|| {
        Box::new(Full {
            gpu_percent: figures.card,
            copied_mb: None,
            cpu: figures.processor.map(|[own, pc]| Cpu {
                own,
                pc,
                busiest_thread: None,
            }),
            ram: figures.memory.map_or(0, |[game, _]| game),
            ram_total: figures.ram_total,
            vram: figures.card_memory.map(|[used, budget]| Vram {
                used,
                target: None,
                budget,
                pools: Vec::new(),
            }),
            shared: None,
            frame_warp: None,
            pipelines: Pipelines {
                ready: figures.ready,
                making: figures.waiting,
                queued: 0,
            },
        })
    });
    let cpu = larp_overlay::cpu_name();
    let view = PerfView {
        version: version_label(),
        gpu_name: crate::render::card_name().map(str::to_owned),
        cpu_name: (!cpu.is_empty()).then(|| cpu.to_owned()),
        fps,
        frame_ms: figures.frame,
        frames_ms: figures.last.clone(),
        frame_generation: fg,
        upscaler: crate::dlss::active_label(),
        render: crate::dlss::last_sizes(),
        lows,
        gpu_percent: figures.card,
        limiter: None,
        full,
    };
    let size: Size = view.size();
    if size.width <= 0.0 || size.height <= 0.0 {
        return None;
    }
    let unit = height as f32 / 720.0;
    let inset = (11.0 * unit).round() as u32;
    let max_w = width.checked_sub(2 * inset)? as f32;
    let max_h = height.checked_sub(2 * inset)? as f32;
    let requested = (HUD_SCALE * unit * scale_pct.clamp(50, 200) as f32 / 100.0).max(MIN_TEXT_SCALE);
    let scale = requested.min(max_w / size.width).min(max_h / size.height);
    if scale < 0.45 {
        return None;
    }
    let pic = view.draw_with_opacity(&theme(), scale, opacity);
    let x = match corner {
        1 | 3 => inset,
        _ => width.saturating_sub(inset + pic.width),
    };
    let y = match corner {
        2 | 3 => height.saturating_sub(inset + pic.height),
        _ => inset,
    };
    Some(to_pane([x, y], pic))
}

#[derive(Clone, Copy, Debug)]
pub(super) struct StudioFit {
    pub content_x: u32,
    pub content_y: u32,
    pub scale: f32,
}

impl StudioFit {
    pub(super) fn compute([width, height]: [u32; 2], menu_scale_pct: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let base = (width as f32 / STUDIO_SIZE.width).min(height as f32 / STUDIO_SIZE.height);
        let scale = (base * (menu_scale_pct.clamp(75, 115) as f32 / 100.0))
            .min(width as f32 / STUDIO_SIZE.width)
            .min(height as f32 / STUDIO_SIZE.height);
        if scale <= 0.05 {
            return None;
        }
        let content_x = width.saturating_sub((STUDIO_SIZE.width * scale).round().max(1.0) as u32) / 2;
        let content_y = height.saturating_sub((STUDIO_SIZE.height * scale).round().max(1.0) as u32) / 2;
        Some(Self { content_x, content_y, scale })
    }

    /// Maps client window pixel coordinates `(px, py)` into Studio design-space coordinates.
    pub(super) fn to_design(self, px: i32, py: i32) -> Point {
        Point::new(
            (px as f32 - self.content_x as f32) / self.scale,
            (py as f32 - self.content_y as f32) / self.scale,
        )
    }
}

/// Converts Hurricane Native DX12's `Menu` state into a Hurricane Studio `SettingsView`
/// and a parallel map from Studio `rows` index to `menu` item index (`None` for section headings).
pub(super) fn build_settings_view(
    menu: &Menu,
    scroll: f32,
    hover: Option<Target>,
    fps: Option<f32>,
    vram: Option<[u64; 2]>,
) -> (SettingsView, Vec<Option<usize>>) {
    let leaves = menu.leaves();
    let leaf_idx = menu.leaf_index();
    let sel_idx = menu.selected_index();
    let tabs: Vec<String> = leaves.iter().map(|l| l.name.to_owned()).collect();
    let items = leaves.get(leaf_idx).map_or(&[][..], |l| l.items.as_slice());

    let mut rows = Vec::with_capacity(items.len() + 6);
    let mut row_to_item = Vec::with_capacity(items.len() + 6);
    let mut selected_row = 0usize;
    let mut last_section = "";
    for (i, item) in items.iter().enumerate() {
        if !item.section.is_empty() && item.section != last_section {
            rows.push(Row::Heading {
                title: item.section.to_owned(),
                note: None,
                major: false,
            });
            row_to_item.push(None);
            last_section = item.section;
        }
        let is_selected = i == sel_idx;
        if is_selected {
            selected_row = rows.len();
        }
        let (control, changed) = match &item.is {
            Is::One { of, at } => {
                let value = of.get(*at).cloned().unwrap_or_default();
                let is_pure_switch = of.len() == 2
                    && of[0].eq_ignore_ascii_case("off")
                    && of[1].eq_ignore_ascii_case("on");
                if is_pure_switch {
                    (Control::Switch(*at == 1), false)
                } else {
                    (
                        Control::Stepper {
                            value,
                            index: *at,
                            count: of.len().max(1),
                        },
                        *at != 0,
                    )
                }
            }
            Is::Key(text) => (
                Control::Key {
                    text: if is_selected && menu.listens() {
                        "Press key…".to_owned()
                    } else {
                        text.clone()
                    },
                    listening: is_selected && menu.listens(),
                },
                false,
            ),
            Is::Does => (Control::Button("Run".to_owned()), false),
            Is::Fixed { value, .. } => (Control::Fixed(value.clone()), false),
        };
        let tag = match (&item.is, item.when) {
            (Is::Fixed { .. }, _) => Some(Tag { text: "Locked".into(), warn: false }),
            (_, Some(w)) if w.eq_ignore_ascii_case("Next Launch") || w.contains("next start") => {
                Some(Tag { text: "Next Launch".into(), warn: false })
            }
            (_, Some(w)) if w.eq_ignore_ascii_case("Quick Refresh") => {
                Some(Tag { text: "Quick Refresh".into(), warn: true })
            }
            _ => None,
        };
        rows.push(Row::Setting(Setting {
            label: item.label.to_owned(),
            control,
            changed,
            tag,
        }));
        row_to_item.push(Some(i));
    }

    let info = items.get(sel_idx).map_or_else(Info::default, |item| {
        let mut facts = Vec::new();
        facts.push((
            "Applies".to_owned(),
            match item.when {
                None => "Live".to_owned(),
                Some(w) if w.eq_ignore_ascii_case("Next Launch") || w.contains("next start") => "Next Launch".to_owned(),
                Some(w) if w.eq_ignore_ascii_case("Quick Refresh") => "Quick Refresh".to_owned(),
                Some(other) => other.to_owned(),
            },
        ));
        let (notice, reset) = match &item.is {
            Is::One { of, at } => {
                if let Some(def) = of.first() {
                    facts.push(("Default".to_owned(), def.clone()));
                }
                (None, *at != 0)
            }
            Is::Fixed { by, .. } => (Some(format!("Locked by {by} environment variable.")), false),
            Is::Key(_) => (Some("Press Enter or click to rebind; Delete clears.".to_owned()), false),
            Is::Does => (None, false),
        };
        Info {
            title: item.label.to_owned(),
            notice,
            about: item.about.clone(),
            facts,
            reset,
        }
    });

    let status = menu.said().map(|(text, problem)| Status {
        text: text.to_owned(),
        problem,
    });

    let hints = vec![
        KeyHint { keys: vec!["F10".into(), "Esc".into()], action: "Close".into() },
        KeyHint { keys: vec!["↑".into(), "↓".into()], action: "Select".into() },
        KeyHint { keys: vec!["←".into(), "→".into()], action: "Change".into() },
        KeyHint { keys: vec!["Tab".into()], action: "Switch tab".into() },
    ];

    let display_fps = fps.map(|base| {
        crate::streamline::active_fg_ratio().map_or(base, |(ratio, _)| base * ratio)
    });

    let cpu = larp_overlay::cpu_name();
    let view = SettingsView {
        version: version_label(),
        gpu_name: crate::render::card_name().map(str::to_owned),
        cpu_name: (!cpu.is_empty()).then(|| cpu.to_owned()),
        tabs,
        tab: leaf_idx,
        limiter: None,
        fps: display_fps,
        vram: vram.map(|[used, budget]| Vram {
            used,
            target: None,
            budget,
            pools: Vec::new(),
        }),
        rows,
        selected: selected_row,
        scroll,
        info,
        status,
        hints,
        hover,
    };
    (view, row_to_item)
}

/// Paints the full-screen Hurricane Studio F10 overlay into a compositable `Pane`.
pub(super) fn paint_settings(
    view: &SettingsView,
    picture: [u32; 2],
    menu_scale_pct: u32,
    opacity: u32,
) -> Option<(Arc<Pane>, StudioFit)> {
    let fit = StudioFit::compute(picture, menu_scale_pct)?;
    let pic = view.draw_in_viewport(
        &theme(),
        fit.scale,
        opacity,
        (picture[0], picture[1]),
        (fit.content_x, fit.content_y),
    );
    Some((to_pane([0, 0], pic), fit))
}
