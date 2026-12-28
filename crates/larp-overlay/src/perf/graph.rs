use super::PerfView;
use super::draw::{left, low, right};
use super::layout::{CAPTION, LABEL, PAD, ROW, VALUE};
use crate::text::{Face, TextStyle, fit};
use crate::{Canvas, Point, Rect, Rgb, Theme};

const STYLE: TextStyle = TextStyle::new(Face::SemiBold, 9.5);
const AXIS: f32 = 36.0;
const BOX_PAD_X: f32 = 9.0;
const BOX_PAD_BOTTOM: f32 = 6.0;
/// Target spacing between pooled graph samples (in virtual pixels).
const BUCKET_PX: f32 = 4.5;

fn spike_color(t: &Theme) -> Rgb {
    let distinct = |a: Rgb, b: Rgb| {
        a.0.into_iter().zip(b.0)
            .map(|(a, b)| i32::from(a.abs_diff(b)).pow(2)).sum::<i32>() >= 64 * 64
    };
    [t.danger, t.warn].into_iter().find(|&c| distinct(c, t.accent) && distinct(c, t.panel)).unwrap_or(t.fg)
}

fn trace(frames: &[f32], width: f32) -> (Vec<f32>, f32) {
    let mut samples: Vec<_> = frames.iter().copied().filter(|v| v.is_finite() && *v >= 0.0).collect();
    let n = samples.len();
    if n == 0 {
        return (samples, 30.0);
    }
    let mut sorted = samples.clone();
    sorted.sort_unstable_by(f32::total_cmp);
    let median = sorted[n / 2] / 2.0 + sorted[(n - 1) / 2] / 2.0;
    let threshold = 30.0_f32.max(1.5 * median);
    let buckets = ((width / BUCKET_PX).round() as usize).clamp(24, 64);
    if n > buckets {
        for i in 0..buckets {
            let bucket = &samples[i * n / buckets..(i + 1) * n / buckets];
            let max = bucket.iter().copied().fold(0.0, f32::max);
            samples[i] = if max > threshold {
                max
            } else {
                (bucket.iter().map(|&v| f64::from(v)).sum::<f64>() / bucket.len() as f64) as f32
            };
        }
        samples.truncate(buckets);
    }
    (samples, threshold)
}

struct Spike {
    first: usize,
    last: usize,
}

fn peaks(samples: &[f32], threshold: f32) -> Vec<Spike> {
    let mut spikes = Vec::new();
    let mut i = 0;
    while i < samples.len() {
        if samples[i] > threshold {
            let first = i;
            while i + 1 < samples.len() && samples[i + 1] > threshold {
                i += 1;
            }
            spikes.push(Spike { first, last: i });
        }
        i += 1;
    }
    spikes
}

fn cap(points: &[Point], spike: &Spike, base: f32) -> Vec<Point> {
    let crossing = |a: Point, b: Point| {
        let fraction = if a.y == b.y { 0.5 } else { (base - a.y) / (b.y - a.y) };
        Point::new(a.x + (b.x - a.x) * fraction, base)
    };
    let mut path = Vec::with_capacity(spike.last - spike.first + 5);
    if spike.first > 0 {
        path.push(crossing(points[spike.first - 1], points[spike.first]));
    }
    path.extend_from_slice(&points[spike.first..=spike.last]);
    if spike.last + 1 < points.len() {
        path.push(crossing(points[spike.last], points[spike.last + 1]));
    }
    path
}

fn caption(c: &mut Canvas, t: &Theme, r: Rect, view: &PerfView) {
    let y = r.y + CAPTION - ROW / 2.0 + 1.0;
    let label = if view.frame_generation.is_some() { "Real frame time" } else { "Frame time" };
    let pad = if view.full.is_some() { BOX_PAD_X } else { PAD };
    let start = left(c, r.x + pad, y, label, LABEL, t.muted);
    let mut end = r.right() - pad;
    if view.full.is_none() {
        if let Some(lows) = view.lows {
            let x = right(c, end, y, &low(lows.one_percent_ms), VALUE, t.fg);
            end = right(c, x, y, "1% low ", LABEL, t.muted) - 10.0;
        }
        if let Some(ms) = view.frame_ms {
            left(c, start, y, &fit(&format!(" {ms:.1} ms"), VALUE, end - start), VALUE, t.fg);
        }
    } else if let Some(ms) = view.frame_ms {
        right(c, end, y, &fit(&format!("{ms:.1} ms"), VALUE, end - start - 10.0), VALUE, t.fg);
    }
}

pub(super) fn draw(c: &mut Canvas, t: &Theme, r: Rect, view: &PerfView) {
    let framed = view.full.is_some();
    let box_bg = if framed && *t == Theme::HURRICANE { Rgb::hex(0x140b21) } else { t.panel };
    let box_rim = if *t == Theme::HURRICANE { Rgb::hex(0x311d4a) } else { t.line };
    if framed {
        c.surface(r, 8.0, box_bg);
        c.outline(r, 8.0, 1.0, box_rim);
    } else {
        c.surface(r, 0.0, t.panel);
        c.fill(Rect::new(r.x, r.y, r.width, 1.0), t.line);
        c.fill(Rect::new(r.x, r.bottom() - 1.0, r.width, 1.0), t.line);
    }
    caption(c, t, r, view);
    let plot = if framed {
        Rect::new(
            r.x + BOX_PAD_X + AXIS,
            r.y + CAPTION,
            (r.width - 2.0 * BOX_PAD_X - AXIS).max(12.0),
            (r.height - CAPTION - BOX_PAD_BOTTOM).max(12.0),
        )
    } else {
        Rect::new(r.x, r.y + CAPTION, r.width, r.height - CAPTION)
    };
    let (samples, threshold) = trace(&view.frames_ms, plot.width);
    let longest = samples.iter().copied().fold(0.0, f32::max);
    let top = (f64::from(longest) * 1.1).clamp(46.0, 100.0);
    let y = |v: f32| (plot.bottom() - (f64::from(v) / top) as f32 * plot.height).clamp(plot.y, plot.bottom());
    if framed {
        let mut previous = plot.bottom() + 2.0;
        let mut labeled = false;
        let grid_col = box_bg.mix(t.muted, 0.18);
        for (time, label) in [(16.7, "17ms"), (33.3, "33ms")] {
            let y = y(time);
            if previous - y >= 13.0 && y >= plot.y + 6.0 {
                right(c, plot.x - 5.0, y, label, STYLE, t.subtle);
                previous = y;
                labeled = true;
            }
            c.fill(Rect::new(plot.x, y - 0.5, plot.width, 1.0), grid_col);
        }

        if !samples.is_empty() && !labeled {
            let label = fit(&format!("{longest:.0}ms"), STYLE, AXIS - 5.0);
            right(c, plot.x - 5.0, y(longest).clamp(plot.y + 6.0, plot.bottom() - 6.0), &label, STYLE, t.subtle);
        }
    }
    if samples.len() < 2 {
        return;
    }
    let inset = 2.0;
    let points: Vec<_> = samples.iter().enumerate().map(|(i, &v)| {
        let x = plot.x + inset + i as f32 / (samples.len() - 1) as f32 * (plot.width - 2.0 * inset);
        Point::new(x, y(v))
    }).collect();
    c.clipped(plot, |c| {
        let mut fill = points.clone();
        fill.push(Point::new(plot.right() - inset, plot.bottom()));
        fill.push(Point::new(plot.x + inset, plot.bottom()));
        let fill_col = if framed { box_bg.mix(t.accent, 0.24) } else { t.panel.mix(t.accent, 0.2) };
        c.polygon(&fill, fill_col);
        c.line(&points, 1.9, t.accent);

        let color = spike_color(t);
        let base = y(threshold);
        for spike in peaks(&samples, threshold) {
            let mut path = cap(&points, &spike, base);
            let n = path.len();
            path.push(Point::new(path[n - 1].x, base));
            path.push(Point::new(path[0].x, base));
            c.polygon(&path, box_bg.mix(color, 0.30));
            c.clipped(Rect::new(plot.x, plot.y, plot.width, base - plot.y), |c| {
                c.line(&path[..n], 2.0, color);
            });
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spikes_contrast_with_preset_and_custom_accents() {
        for preset in ["ember", "obsidian", "paper", "vice", "ocean", "sunset", "zinc", "chalk", "ink"] {
            let t = Theme::parse(preset);
            let expected = if matches!(preset, "vice" | "ink") { t.warn } else { t.danger };
            assert_eq!(spike_color(&t), expected, "{preset}");
        }
        let custom = Theme::parse("ocean;danger=#18e0cf;warn=#18e0d0");
        assert_eq!(spike_color(&custom), custom.fg);
        let custom = Theme::parse("ocean;danger=#0b1b29");
        assert_eq!(spike_color(&custom), custom.warn);
    }

    #[test]
    fn edge_spikes_survive_the_panel_outline_in_full_view() {
        let mut view = PerfView { frames_ms: vec![16.0; 480], full: Some(Box::default()), ..Default::default() };
        view.frames_ms[0] = 41.7;
        view.frames_ms[479] = 41.7;
        let plot_left = (PAD + BOX_PAD_X + AXIS) as usize;
        let plot_right = (super::super::layout::FULL_WIDTH - PAD - BOX_PAD_X) as usize;
        let picture = view.draw(&Theme::EMBER, 1.0);
        let width = picture.width as usize;
        for range in [plot_left..plot_left + 4, plot_right - 4..plot_right] {
            let colored_rows = picture.pixels.chunks_exact(width)
                .filter(|row| row[range.clone()].contains(&Theme::EMBER.danger.0)).count();
            assert!(colored_rows >= 5, "only {colored_rows} rows at {range:?}");
        }
    }

    #[test]
    fn pooling_smooths_normal_jitter_while_preserving_hitches_and_raw_median() {
        let mut frames = [8.0; 960];
        for i in (0..frames.len()).step_by(4) {
            frames[i] = 24.0;
        }
        frames[0] = 41.7;
        frames[302] = 31.0;
        frames[959] = 37.0;
        let (samples, threshold) = trace(&frames, 280.0);
        let expected_buckets = ((280.0 / BUCKET_PX).round() as usize).clamp(24, 64);
        assert_eq!(samples.len(), expected_buckets);
        assert_eq!(threshold, 30.0);
        assert_eq!(samples[0], 41.7);
        assert_eq!(samples[expected_buckets - 1], 37.0);
        assert!(samples.contains(&31.0));
        assert!((samples[5] - 12.0).abs() < 1.5, "got {}", samples[5]);
        assert_eq!(peaks(&samples, threshold).len(), 3);
        assert_eq!(trace(&[20.0, 30.0, 25.0, 40.0], 4.0).1, 41.25);
    }

    #[test]
    fn caps_interpolate_both_slopes_and_stop_at_plot_edges() {
        let samples = [40.0, 20.0, 50.0, 10.0, 30.0, 40.0, 45.0, 35.0, 20.0, 40.0];
        let points: Vec<_> = samples.iter().enumerate().map(|(i, v)| Point::new(i as f32 * 12.0, 50.0 - v)).collect();
        let spikes = peaks(&samples, 30.0);
        assert_eq!(spikes.len(), 4);
        assert_eq!(cap(&points, &spikes[0], 20.0), [points[0], Point::new(6.0, 20.0)]);
        assert_eq!(cap(&points, &spikes[1], 20.0), [Point::new(16.0, 20.0), points[2], Point::new(30.0, 20.0)]);
        assert_eq!(cap(&points, &spikes[2], 20.0), [
            points[4], points[5], points[6], points[7], Point::new(88.0, 20.0),
        ]);
        assert_eq!(cap(&points, &spikes[3], 20.0), [Point::new(102.0, 20.0), points[9]]);
    }

    #[test]
    fn a_frame_exactly_at_the_relative_threshold_is_not_a_spike() {
        let mut samples = [28.0; 120];
        samples[1] = 42.0;
        assert!(peaks(&samples, trace(&samples, 280.0).1).is_empty());
    }

    #[test]
    fn stall_reaches_the_ceiling_without_labels_or_flattening_normal_frames() {
        let mut view = PerfView { frames_ms: vec![16.0; 277], ..Default::default() };
        view.frames_ms[138] = 500.0;
        let theme = &Theme::EMBER;
        let rect = Rect::new(0.0, 0.0, 281.0, CAPTION + 100.0);
        let mut canvas = Canvas::new(crate::Size::new(rect.width, rect.height), 1.0, theme.bg);
        draw(&mut canvas, theme, rect, &view);
        let picture = canvas.finish(0.0);
        let mut plot = picture.pixels.chunks_exact(281).skip(CAPTION as usize);
        assert!(plot.next().unwrap()[132..149].contains(&theme.danger.0));
        for row in plot.take(81) {
            assert!(row[..130].iter().chain(&row[151..]).all(|&pixel| pixel == theme.panel.0));
        }
        assert_eq!(picture.pixels[(CAPTION as usize + 86) * 281 + 20], theme.panel.mix(theme.accent, 0.2).0);
    }
}
