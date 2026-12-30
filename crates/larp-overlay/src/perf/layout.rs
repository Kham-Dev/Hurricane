use super::{Cpu, FrameGeneration, FrameWarp, Full, Lows, PerfView, Pipelines, Vram};
use crate::text::{self, Face, TextStyle};
use crate::{Pool, Rect, Size, count};

pub(super) const PAD: f32 = 15.0;
pub(super) const ROW: f32 = 19.0;
pub(super) const CAPTION: f32 = 24.0;
pub(super) const LABEL: TextStyle = TextStyle::new(Face::Regular, 12.5);
pub(super) const VALUE: TextStyle = TextStyle::new(Face::SemiBold, 12.5);
pub(super) const TITLE: TextStyle = TextStyle::new(Face::Bold, 14.5);
pub(super) const COLUMN_GAP: f32 = 18.0;
pub(super) const POOL_LABEL_X: f32 = 15.0;
pub(super) const POOL_GAP: f32 = 4.0;
pub(super) const COMPACT_HEIGHT: f32 = 40.0;
pub(super) const FULL_WIDTH: f32 = 344.0;

// Prefer two columns, but give long names such as "Ray Reconstruction"
// their own row. Reserve three digits so changing usage won't move rows.
pub(super) fn pool_rows(mut pools: &[Pool], width: f32) -> impl Iterator<Item = &[Pool]> {
    let column = (width - COLUMN_GAP) / 2.0;
    let available = column - POOL_LABEL_X - POOL_GAP - text::measure("100.0", VALUE);
    std::iter::from_fn(move || {
        if pools.is_empty() {
            return None;
        }
        let pair = pools.len() >= 2 && pools[..2].iter().all(|p| text::measure(&p.name, LABEL) <= available);
        let (row, rest) = pools.split_at(if pair { 2 } else { 1 });
        pools = rest;
        Some(row)
    })
}

pub(super) struct Layout<'a> {
    pub size: Size,
    pub blocks: Vec<(Rect, Block<'a>)>,
    pub wide_meters: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum MeterKind {
    Gpu,
    Cpu,
    Ram,
    Other,
}

pub(super) enum Block<'a> {
    CompactBar(&'a PerfView),
    Header { version: &'a str, fg: Option<&'a FrameGeneration> },
    HeroRate {
        /// Primary real/native FPS shown first in bold white.
        real_fps: f32,
        /// Optional Frame Generation output shown beside real FPS in purple/pink.
        fg: Option<&'a FrameGeneration>,
        frame_ms: Option<f32>,
        upscaler: Option<&'a str>,
        render: Option<([u32; 2], [u32; 2])>,
    },
    Hardware { gpu: Option<&'a str>, cpu: Option<&'a str> },
    Graph(&'a PerfView),
    Lows(Lows),
    Limiter { heading: Vec<String>, tip: Vec<String>, urgent: bool },
    Meter { label: &'static str, value: String, fraction: Option<f32>, warn: bool, kind: MeterKind },
    Line { label: &'static str, value: String, warn: bool },
    Memory(&'a Vram),
    Divider,
}

pub(super) fn short_version(raw: &str) -> &str {
    let s = raw.trim();
    let s = s.strip_prefix("Hurricane-").unwrap_or(s);
    if s.eq_ignore_ascii_case("dev") { "" } else { s }
}

pub(super) fn fg_mult_text(ratio: f32) -> String {
    let nearest = ratio.round();
    if (nearest - 0.15..=nearest + 0.15).contains(&ratio) {
        format!("{nearest:.0}X")
    } else {
        format!("{ratio:.1}X")
    }
}

/// Top-right emerald badge on F9 Full Card: `DLSS FG 2X`, `FSR FG 2X`, `FG 2X`, etc.
pub(super) fn fg_badge_text(fg: &FrameGeneration) -> String {
    let backend = fg.backend.trim();
    let mult = fg_mult_text(fg.ratio);
    if backend.is_empty() {
        format!("FG {mult}")
    } else if backend.to_ascii_uppercase().contains("FG") {
        format!("{backend} {mult}")
    } else {
        format!("{backend} FG {mult}")
    }
}

/// Purple/pink side badge on F9 Mini Bar: `120 FG · 2X`, `120 FG · DLSS 2X`, `120 FG · FSR 4.0.2 2X`.
pub(super) fn fg_compact_badge_text(fg: &FrameGeneration) -> String {
    let fg_fps = fg.fps.clamp(0.0, 9999.0);
    let backend = fg.backend.trim();
    let backend = backend
        .strip_suffix(" FG")
        .or_else(|| backend.strip_suffix(" fg"))
        .unwrap_or(backend)
        .trim();
    let mult = fg_mult_text(fg.ratio);
    if backend.is_empty() {
        format!("{fg_fps:.0} FG · {mult}")
    } else {
        format!("{fg_fps:.0} FG · {backend} {mult}")
    }
}

/// Purple/pink side badge beside real FPS in F9 Full Card hero: `120 FG`.
pub(super) fn fg_hero_pill_text(fg: &FrameGeneration) -> String {
    let fg_fps = fg.fps.clamp(0.0, 9999.0);
    format!("{fg_fps:.0} FG")
}

pub(super) fn compact_gpu_percent(view: &PerfView) -> Option<f32> {
    view.gpu_percent
        .or_else(|| view.full.as_ref().and_then(|f| f.gpu_percent))
        .filter(|v| v.is_finite() && *v >= 0.0)
}

fn compact_bar_width(view: &PerfView) -> f32 {
    const BRAND_STYLE: TextStyle = TextStyle::new(Face::Bold, 13.5);
    const FPS_NUM: TextStyle = TextStyle::new(Face::Bold, 19.0);
    const FPS_UNIT: TextStyle = TextStyle::new(Face::Bold, 10.5);
    const BADGE_STYLE: TextStyle = TextStyle::new(Face::Bold, 11.0);
    const STAT_VAL: TextStyle = TextStyle::new(Face::SemiBold, 13.0);
    const STAT_LBL: TextStyle = TextStyle::new(Face::Regular, 11.5);
    const SEP_SPAN: f32 = 17.0;

    let mut w = 13.0 + 18.0 + 7.0 + text::measure("Hurricane", BRAND_STYLE);

    let fg = view.frame_generation.as_ref();
    let real_fps = view.fps.or_else(|| fg.map(|f| f.fps));
    if let Some(fps) = real_fps {
        let digits = format!("{:.0}", fps.clamp(0.0, 9999.0));
        w += SEP_SPAN + text::measure(&digits, FPS_NUM) + 4.0 + text::measure("FPS", FPS_UNIT);
    }
    if let Some(fg) = fg {
        let tag = text::fit(&fg_compact_badge_text(fg), BADGE_STYLE, 176.0);
        w += 9.0 + text::measure(&tag, BADGE_STYLE) + 16.0;
    }
    if let Some(ms) = view.frame_ms.filter(|v| v.is_finite() && *v >= 0.0) {
        let val = format!("{ms:.1}");
        w += SEP_SPAN + text::measure(&val, STAT_VAL) + 3.0 + text::measure("ms", STAT_LBL);
    }
    if let Some(lows) = view.lows.filter(|l| l.one_percent_ms.is_finite() && l.one_percent_ms > 0.0) {
        let val = format!("{:.0}", (1000.0 / lows.one_percent_ms).min(9999.0));
        w += SEP_SPAN + text::measure("1%", STAT_LBL) + 4.0 + text::measure(&val, STAT_VAL);
    }
    if let Some(gpu) = compact_gpu_percent(view) {
        let val = format!("{:.0}%", gpu.clamp(0.0, 100.0));
        w += SEP_SPAN + text::measure("GPU", STAT_LBL) + 4.0 + text::measure(&val, STAT_VAL);
    }
    (w + 14.0).clamp(180.0, 820.0).ceil()
}

impl<'a> Layout<'a> {
    pub fn new(view: &'a PerfView) -> Self {
        let Some(full) = view.full.as_deref() else {
            let width = compact_bar_width(view);
            let mut layout = Self { size: Size::new(width, 0.0), blocks: Vec::with_capacity(2), wide_meters: false };
            layout.blocks.push((Rect::new(0.0, 0.0, width, COMPACT_HEIGHT), Block::CompactBar(view)));
            layout.size.height = COMPACT_HEIGHT;
            if let Some(limit) = &view.limiter {
                let inner_w = width - 2.0 * PAD;
                let headline = limit
                    .figure
                    .as_ref()
                    .map(|figure| format!("{}, {figure}", limit.headline));
                let heading = text::wrap(headline.as_deref().unwrap_or(&limit.headline), TITLE, inner_w, 2);
                let tip = limit
                    .tip
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .map(|s| wrap_tip(s, inner_w))
                    .unwrap_or_default();
                let height = 8.0 + ROW * (heading.len() + tip.len()) as f32 + 8.0;
                layout.push(0.0, height, Block::Limiter { heading, tip, urgent: limit.urgent });
            }
            return layout;
        };

        let width = FULL_WIDTH;
        let wide_meters = full.cpu.is_some_and(|c| c.pc >= 90.0 || c.pc - c.own >= 20.0 || c.busiest_thread.is_some());
        let mut layout = Self { size: Size::new(width, 0.0), blocks: Vec::with_capacity(22), wide_meters };
        let fg = view.frame_generation.as_ref();
        layout.push(13.0, 22.0, Block::Header { version: &view.version, fg });

        if let Some(real_fps) = view.fps.or_else(|| fg.map(|f| f.fps)) {
            let upscaler = view.upscaler.as_deref().map(str::trim).filter(|s| !s.is_empty());
            layout.push(
                10.0,
                44.0,
                Block::HeroRate {
                    real_fps,
                    fg: view.fps.and(fg),
                    frame_ms: view.frame_ms,
                    upscaler,
                    render: view.render,
                },
            );
        }

        let gpu = view.gpu_name.as_deref().map(str::trim).filter(|s| !s.is_empty());
        let cpu = view.cpu_name.as_deref().map(str::trim).filter(|s| !s.is_empty());
        if gpu.is_some() || cpu.is_some() {
            layout.push(9.0, 26.0, Block::Hardware { gpu, cpu });
        }

        if !view.frames_ms.is_empty() {
            layout.push(10.0, CAPTION + 64.0, Block::Graph(view));
        }

        if let Some(lows) = view.lows {
            layout.push(10.0, 40.0, Block::Lows(lows));
        }

        if let Some(limit) = &view.limiter {
            let inner_w = width - 2.0 * PAD;
            let heading = text::wrap(&limit.headline, TITLE, inner_w, 2);
            let tip = limit
                .tip
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(|s| wrap_tip(s, inner_w))
                .unwrap_or_default();
            let height = 9.0 + ROW * (heading.len() + tip.len()) as f32 + 9.0;
            layout.push(10.0, height, Block::Limiter { heading, tip, urgent: limit.urgent });
        }

        layout.resources(full);
        if let Some(warp) = &full.frame_warp {
            layout.warp(warp);
        }
        layout.pipelines(full.pipelines);
        layout.size.height += 14.0;
        layout
    }

    fn push(&mut self, gap: f32, height: f32, block: Block<'a>) {
        let inset = match block {
            Block::CompactBar(_) | Block::Limiter { .. } => 0.0,
            _ => PAD,
        };
        let rect = Rect::new(inset, self.size.height + gap, self.size.width - 2.0 * inset, height);
        self.blocks.push((rect, block));
        self.size.height = rect.bottom();
    }

    fn line(&mut self, gap: f32, label: &'static str, value: String, warn: bool) {
        self.push(gap, ROW, Block::Line { label, value, warn });
    }

    fn meter(&mut self, label: &'static str, value: String, fraction: Option<f32>, warn: bool, kind: MeterKind) {
        let gap = if matches!(self.blocks.last(), Some((_, Block::Meter { .. }))) { 5.0 } else { 12.0 };
        self.push(gap, ROW, Block::Meter { label, value, fraction, warn, kind });
    }

    fn resources(&mut self, full: &'a Full) {
        if let Some(gpu) = full.gpu_percent {
            self.meter("GPU", percent(gpu), Some(gpu / 100.0), false, MeterKind::Gpu);
        }
        if let Some(Cpu { own, pc, busiest_thread }) = full.cpu {
            self.meter("CPU", percent(own), Some(own / 100.0), own >= 90.0, MeterKind::Cpu);
            if pc >= 90.0 || pc - own >= 20.0 {
                self.meter("Whole PC", percent(pc), Some(pc / 100.0), pc >= 90.0, MeterKind::Other);
            }
            if let Some(thread) = busiest_thread {
                self.meter("Busiest thread", percent(thread), Some(thread / 100.0), thread >= 90.0, MeterKind::Other);
            }
        }
        let ram = (full.ram_total > 0).then(|| full.ram as f32 / full.ram_total as f32);
        self.meter("RAM", format!("{:.1} GB", gb(full.ram)), ram, ram.is_some_and(|f| f >= 1.0), MeterKind::Ram);
        if let Some(mb) = full.copied_mb {
            self.line(4.0, "Copied per frame", format!("{mb:.1} MB"), false);
        }
        if let Some(vram) = &full.vram {
            self.push(11.0, 1.0, Block::Divider);
            let rows = pool_rows(&vram.pools, self.size.width - 2.0 * PAD).count() as f32;
            let legend = if rows > 0.0 { 8.0 + rows * (ROW + 1.0) - 1.0 } else { 0.0 };
            self.push(9.0, ROW + 7.0 + 8.0 + legend, Block::Memory(vram));
            if vram.budget > 0 && vram.target.is_some_and(|target| target > 0 && target != vram.budget) {
                self.line(4.0, "Windows budget", format!("{:.1} GB", gb(vram.budget)), vram.used > vram.budget);
            }
        }
        if let Some((used, budget)) = full.shared.filter(|&(used, _)| used > 0) {
            let value = if budget > 0 {
                format!("{:.1} of {:.1} GB", gb(used), gb(budget))
            } else {
                format!("{:.1} GB", gb(used))
            };
            self.line(4.0, "Shared memory", value, budget > 0 && used >= budget);
        }
    }

    fn warp(&mut self, warp: &FrameWarp) {
        match warp {
            FrameWarp::Note { text, problem } => {
                let width = self.size.width - 2.0 * PAD;
                if text::measure(text, VALUE) + text::measure("Reflex Frame Warp", LABEL) + 10.0 <= width {
                    self.line(9.0, "Reflex Frame Warp", text.clone(), *problem);
                } else {
                    self.line(9.0, "Reflex Frame Warp", String::new(), false);
                    for line in text::wrap(text, VALUE, width, 2) {
                        self.line(0.0, "", line, *problem);
                    }
                }
            }
            FrameWarp::Active { input_age_ms, gpu_ms, degrees } => {
                self.line(9.0, "Reflex Frame Warp", format!("{degrees:.1}°"), false);
                self.line(1.0, "Input age", format!("{input_age_ms:.1} ms"), false);
                self.line(1.0, "Warp GPU time", format!("{gpu_ms:.2} ms"), false);
            }
        }
    }

    fn pipelines(&mut self, p: Pipelines) {
        // Hide empty pipeline counts (e.g. Native DX12 idle steady state with 0 building).
        if p.ready == 0 && p.making == 0 && p.queued == 0 {
            return;
        }
        self.push(10.0, 1.0, Block::Divider);
        if p.ready > 0 {
            self.line(8.0, "Pipelines", format!("{} ready", count(p.ready)), false);
        }
        if p.making > 0 || p.queued > 0 {
            let gap = if p.ready > 0 { 2.0 } else { 8.0 };
            let detail = if p.queued > 0 {
                format!("{} building, {} queued", count(p.making), count(p.queued))
            } else {
                format!("{} building", count(p.making))
            };
            self.line(gap, if p.ready > 0 { "In progress" } else { "Pipelines" }, detail, false);
        }
    }
}

// Balance short, two-line advice like the launcher does.
fn wrap_tip(tip: &str, width: f32) -> Vec<String> {
    let lines = text::wrap(tip, LABEL, width, 3);
    if lines.len() != 2 {
        return lines;
    }
    let mut best = width;
    let mut split = None;
    for (i, _) in tip.match_indices(' ') {
        let left = text::measure(&tip[..i], LABEL);
        if left > width {
            break;
        }
        let longest = left.max(text::measure(&tip[i + 1..], LABEL));
        if longest < best {
            best = longest;
            split = Some(i);
        }
    }
    match split {
        Some(i) => vec![tip[..i].to_owned(), tip[i + 1..].to_owned()],
        None => lines,
    }
}

pub(super) fn gb(bytes: u64) -> f64 {
    bytes as f64 / (1u64 << 30) as f64
}

fn percent(value: f32) -> String {
    format!("{:.0}%", value.clamp(0.0, 100.0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_legend_keeps_long_names_and_bar_order() {
        let pools = ["Streamed", "Textures", "Ray Reconstruction", "Frame generation", "Ray tracing", "Other"]
            .map(|name| Pool { name: name.into(), bytes: 1 << 30 });
        let width = 316.0 - 2.0 * PAD;
        let rows: Vec<_> = pool_rows(&pools, width).collect();
        assert_eq!(rows, [&pools[..2], &pools[2..3], &pools[3..4], &pools[4..]]);
        for row in rows {
            let column = if row.len() == 1 { width } else { (width - COLUMN_GAP) / 2.0 };
            for pool in row {
                let used = POOL_LABEL_X + text::measure(&pool.name, LABEL) + POOL_GAP + text::measure("100.0", VALUE);
                assert!(used <= column);
            }
        }
    }
}
