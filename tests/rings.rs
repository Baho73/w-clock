//! V-M-PAPER inner-ring coverage: 268-based packing, symmetric overflow, week arc, captions, DPI, limits and snapshots.
//!
//! Rings enter as plain data (`RingOverlay`): visible rings top-first with a
//! colour, a thickness at D=640 and half-open week-minute ranges. Nothing from
//! the schedule or projection modules is imported, so these tests stay
//! independent of T-002 and only exercise the T-004 renderer contract.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::PathBuf;

use w_clock::paper::{
    physical_side_px, PaperOptions, Point, RenderError, RenderFrame, Renderer, RingCaption,
    RingLayer, RingOverlay, TextRole, WeekdayPlacement, LOGICAL_DPI, SYSTEM_FONT_CANDIDATES,
};
use w_clock::week::WeekSnapshot;

const ACCEPTANCE_DIR: &str = "target/acceptance/c-inner-rings";
const EPS: f32 = 1e-3;
const WEEK: u16 = 10_080;

const PALETTE: [[u8; 3]; 12] = [
    [50, 130, 96],
    [47, 108, 143],
    [180, 83, 56],
    [124, 92, 158],
    [60, 138, 75],
    [199, 137, 45],
    [138, 99, 64],
    [43, 124, 131],
    [186, 82, 110],
    [103, 119, 45],
    [109, 96, 145],
    [169, 92, 46],
];

fn font_bytes() -> Vec<u8> {
    for candidate in SYSTEM_FONT_CANDIDATES {
        if let Ok(bytes) = fs::read(candidate) {
            return bytes;
        }
    }
    for candidate in [
        r"C:\Windows\Fonts\georgiab.ttf",
        r"C:\Windows\Fonts\arial.ttf",
        r"C:\Windows\Fonts\calibri.ttf",
    ] {
        if let Ok(bytes) = fs::read(candidate) {
            return bytes;
        }
    }
    panic!("no Cyrillic system font found for the ring tests");
}

fn renderer(dpi: u32) -> Renderer {
    Renderer::new(font_bytes(), dpi).expect("the system font must be a valid Cyrillic font")
}

fn snap() -> WeekSnapshot {
    WeekSnapshot::from_weekday(4, 16, 0, false).expect("Friday 16:00 is a valid literal reading")
}

fn snap_demo() -> WeekSnapshot {
    WeekSnapshot::from_weekday(4, 16, 0, true).expect("Friday 16:00 is a valid literal reading")
}

fn layer(color: [u8; 3], thickness: u8, ranges: &[(u16, u16)]) -> RingLayer {
    RingLayer { color, thickness, active_ranges: ranges.to_vec() }
}

fn with_rings(rings: Vec<RingLayer>) -> RingOverlay {
    RingOverlay { rings, caption: None }
}

/// Effective growth of the shared stack in design units: the sum of the
/// thicknesses of non-empty visible layers plus the configured gap between
/// neighbours only (no trailing gap, no gap for a single band).
fn growth_design(rings: &[RingLayer], gap: u8) -> u32 {
    let effective: Vec<&RingLayer> = rings
        .iter()
        .filter(|ring| !ring.active_ranges.is_empty())
        .collect();
    let thicknesses: u32 = effective.iter().map(|ring| ring.thickness as u32).sum();
    thicknesses + (effective.len().saturating_sub(1) as u32) * gap as u32
}

/// An empty stack keeps the original 313 paper field. Any non-empty stack
/// puts the paper edge 14 design units behind its outermost band, no matter
/// how many bands or which thicknesses it has.
fn paper_radius_design(rings: &[RingLayer], gap: u8) -> f32 {
    let has_band = rings.iter().any(|ring| !ring.active_ranges.is_empty());
    if has_band {
        268.0 + growth_design(rings, gap) as f32 + 14.0
    } else {
        313.0
    }
}

/// Expected logical frame side for a base diameter, gap and weekday placement.
fn expected_outer_diameter(
    rings: &[RingLayer],
    diameter: f32,
    gap: u8,
    weekdays: WeekdayPlacement,
) -> f32 {
    let field = if weekdays == WeekdayPlacement::Outside { 128.0 } else { 0.0 };
    diameter * (640.0 + 2.0 * growth_design(rings, gap) as f32 + field) / 640.0
}

/// Expected centreline radius of each ring (top/outer first) in design units.
fn expected_ring_radii(rings: &[RingLayer], gap: u8) -> Vec<f32> {
    let mut radii = vec![0.0_f32; rings.len()];
    let mut cursor = 268.0_f32;
    for index in (0..rings.len()).rev() {
        if rings[index].active_ranges.is_empty() {
            continue;
        }
        let thickness = rings[index].thickness as f32;
        radii[index] = cursor + thickness / 2.0;
        cursor += thickness + gap as f32;
    }
    radii
}

fn merged_ranges(mut ranges: Vec<(u16, u16)>) -> Vec<(u16, u16)> {
    ranges.sort_unstable();
    let mut out: Vec<(u16, u16)> = Vec::new();
    for (start, end) in ranges {
        match out.last_mut() {
            Some(last) if start <= last.1 => last.1 = last.1.max(end),
            _ => out.push((start, end)),
        }
    }
    out
}

fn sample_point(frame: &RenderFrame, radius: f32, angle_deg: f32) -> Point {
    let center = frame.width_px as f32 / 2.0;
    let k = frame.width_px as f32 / frame.outer_diameter_logical_px;
    let a = angle_deg.to_radians();
    Point::new(center + radius * k * a.sin(), center - radius * k * a.cos())
}

fn sample_pixel(frame: &RenderFrame, radius: f32, angle_deg: f32) -> [u8; 4] {
    let point = sample_point(frame, radius, angle_deg);
    let x = (point.x - 0.5).round() as i32;
    let y = (point.y - 0.5).round() as i32;
    assert!(x >= 0 && y >= 0);
    let index = (y as u32 * frame.width_px + x as u32) as usize * 4;
    frame.pixels[index..index + 4].try_into().unwrap()
}

fn is_opaque_color(pixel: [u8; 4], color: [u8; 3]) -> bool {
    pixel[3] >= 230
        && (pixel[0] as i32 - color[0] as i32).abs() <= 16
        && (pixel[1] as i32 - color[1] as i32).abs() <= 16
        && (pixel[2] as i32 - color[2] as i32).abs() <= 16
}

fn is_red_stroke(pixel: [u8; 4]) -> bool {
    pixel[3] >= 200
        && pixel[0] as i32 > pixel[1] as i32 + 40
        && pixel[0] as i32 > pixel[2] as i32 + 40
}

fn point_inside(p: Point, side: f32) -> bool {
    p.x >= 0.0 && p.y >= 0.0 && p.x <= side && p.y <= side
}

fn check_layout_clean(frame: &RenderFrame, context: &str) {
    let side = frame.outer_diameter_logical_px;
    let layout = &frame.layout;
    for (i, text) in layout.texts.iter().enumerate() {
        assert!(text.rect.width > 0.0 && text.rect.height > 0.0, "{context}: empty text");
        assert!(text.rect.is_inside(side, side), "{context}: clipped text {:?}", text.role);
        for other in layout.texts.iter().skip(i + 1) {
            assert!(!text.rect.intersects(&other.rect), "{context}: text overlap {:?}/{:?}", text.role, other.role);
        }
        for tick in &layout.hour_ticks {
            assert!(!text.rect.intersects_segment(&tick.segment), "{context}: text {:?} hits tick {}", text.role, tick.hour_index);
        }
        for segment in &layout.pointer.segments {
            assert!(!segment.intersects_rect(&text.rect), "{context}: pointer hits text {:?}", text.role);
        }
    }
    assert_eq!(layout.hour_ticks.len(), 168, "{context}");
    for (i, tick) in layout.hour_ticks.iter().enumerate() {
        assert_eq!(tick.hour_index, i as u16);
        assert!(point_inside(tick.segment.start, side), "{context}: tick start outside");
        assert!(point_inside(tick.segment.end, side), "{context}: tick end outside");
        for other in layout.hour_ticks.iter().skip(i + 1) {
            assert!(!tick.segment.intersects(&other.segment), "{context}: ticks intersect");
        }
    }
    for segment in &layout.pointer.segments {
        assert!(point_inside(segment.start, side) && point_inside(segment.end, side), "{context}: pointer outside");
        for tick in &layout.hour_ticks {
            assert!(!segment.intersects(&tick.segment), "{context}: pointer hits tick");
        }
    }
    assert!(point_inside(layout.pointer.tip, side), "{context}: tip outside");
    for ring in &layout.rings {
        assert!(
            ring.centerline_radius + ring.drawn_thickness / 2.0 <= side / 2.0 + EPS,
            "{context}: ring is clipped by the frame"
        );
    }
}

fn deepseek_week_ranges() -> Vec<(u16, u16)> {
    let mut ranges = Vec::new();
    let day_pattern: [(u16, u16); 3] = [(0, 60), (240, 360), (600, 1440)];
    for day in 0..5u16 {
        for (start, end) in day_pattern {
            ranges.push((day * 1440 + start, day * 1440 + end));
        }
    }
    ranges.push((5 * 1440, 6 * 1440));
    ranges.push((6 * 1440, 7 * 1440));
    ranges
}

fn sample_ranges(index: usize) -> Vec<(u16, u16)> {
    let offset = (index as u32 * 701) % u32::from(WEEK);
    let length = 240 + (index as u32 % 7) * 180;
    let mut ranges = vec![];
    let first_end = (offset + length).min(u32::from(WEEK));
    if offset < first_end {
        ranges.push((offset as u16, first_end as u16));
    }
    let second = (offset + length + 240) % u32::from(WEEK);
    let second_end = (second + length / 2).min(u32::from(WEEK));
    if second < second_end {
        ranges.push((second as u16, second_end as u16));
    }
    ranges
}

fn sample_ring(count: usize) -> Vec<RingLayer> {
    let thicknesses = [8u8, 1, 5, 3, 6, 2, 7, 4, 3, 6, 2, 5];
    (0..count)
        .map(|i| {
            let ranges = if i == 0 { deepseek_week_ranges() } else { sample_ranges(i) };
            layer(PALETTE[i % PALETTE.len()], thicknesses[i % thicknesses.len()], &ranges)
        })
        .collect()
}

#[test]
fn zero_rings_are_byte_identical_to_the_base_dial() {
    for diameter in [400.0_f32, 640.0] {
        for demo in [false, true] {
            let snapshot = WeekSnapshot::from_weekday(4, 12, 0, demo).unwrap();
            let base = renderer(96).render(&snapshot, diameter).unwrap();
            let empty = renderer(96)
                .render_with_rings(&snapshot, diameter, &RingOverlay::default())
                .unwrap();
            assert_eq!(base, empty);
            assert!(base.layout.rings.is_empty());
            assert_eq!(base.outer_diameter_logical_px, diameter);
            assert_eq!(
                RingOverlay::default().outer_diameter_logical_px(diameter).unwrap(),
                diameter
            );
        }
    }
}

#[test]
fn inner_rings_pack_from_268_with_gap_only_between_neighbours() {
    for gap in [0u8, 2, 8] {
        for count in [1usize, 5, 12] {
            let rings = sample_ring(count);
            let overlay = with_rings(rings.clone());
            let options = PaperOptions::new(gap, WeekdayPlacement::Inside);
            for diameter in [400.0_f32, 640.0] {
                let s = diameter / 640.0;
                let frame = renderer(96)
                    .render_with_options(&snap(), diameter, &overlay, true, &options)
                    .unwrap();
                let expected_outer =
                    expected_outer_diameter(&rings, diameter, gap, WeekdayPlacement::Inside);
                assert!(
                    (frame.outer_diameter_logical_px - expected_outer).abs() < EPS,
                    "outer at gap {gap}, {count} rings: {} vs {expected_outer}",
                    frame.outer_diameter_logical_px
                );
                assert!(
                    (overlay.outer_diameter_logical_px_with(diameter, &options).unwrap()
                        - frame.outer_diameter_logical_px)
                        .abs()
                        < EPS
                );
                assert_eq!(frame.logical_diameter_px, diameter);
                assert_eq!(frame.width_px, physical_side_px(frame.outer_diameter_logical_px, 96));
                assert_eq!(frame.height_px, frame.width_px);
                assert_eq!(frame.layout.rings.len(), count);
                assert_eq!(frame.layout.gap, gap);
                assert_eq!(frame.layout.weekdays, WeekdayPlacement::Inside);
                assert!((frame.layout.scale - s).abs() < EPS);
                assert!((frame.layout.center.x - frame.outer_diameter_logical_px / 2.0).abs() < EPS);
                assert!((frame.layout.center.y - frame.layout.center.x).abs() < EPS);

                let radii = expected_ring_radii(&rings, gap);
                for (i, ring) in rings.iter().enumerate() {
                    let measured = &frame.layout.rings[i];
                    assert_eq!(measured.layer_index, i, "layer identity at {count} rings");
                    assert_eq!(measured.color, ring.color);
                    assert!((measured.thickness - ring.thickness as f32 * s).abs() < EPS);
                    assert!((measured.centerline_radius - radii[i] * s).abs() < EPS);
                    assert!(
                        (measured.inner_radius + measured.drawn_thickness / 2.0
                            - measured.centerline_radius)
                            .abs()
                            < EPS
                    );
                    assert!(
                        (measured.outer_radius - measured.drawn_thickness / 2.0
                            - measured.centerline_radius)
                            .abs()
                            < EPS
                    );
                    assert_eq!(measured.active_ranges, merged_ranges(ring.active_ranges.clone()));
                }
                for i in 0..(count - 1) {
                    let outer = &frame.layout.rings[i];
                    let inner = &frame.layout.rings[i + 1];
                    // The gap is defined on the nominal bands; the one-pixel
                    // floor may widen small bands at low DPI.
                    let gap_nominal = (outer.centerline_radius - outer.thickness / 2.0)
                        - (inner.centerline_radius + inner.thickness / 2.0);
                    assert!(
                        (gap_nominal - gap as f32 * s).abs() < EPS,
                        "gap {gap_nominal} instead of {gap} at {count} rings, gap {gap}"
                    );
                    assert!(outer.centerline_radius > inner.centerline_radius);
                    assert!(outer.layer_index < inner.layer_index, "top-first order");
                }
                let top = &frame.layout.rings[0];
                let bottom = &frame.layout.rings[count - 1];
                let outer_edge_design = 268.0 + growth_design(&rings, gap) as f32;
                assert!(
                    (top.centerline_radius + top.thickness / 2.0 - outer_edge_design * s).abs()
                        < EPS
                );
                assert!((bottom.centerline_radius - bottom.thickness / 2.0 - 268.0 * s).abs() < EPS);
                // No trailing gap: for a single ring the gap must not move it.
                if count == 1 {
                    assert!((top.centerline_radius - (268.0 * s + top.thickness / 2.0)).abs() < EPS);
                }
                let expected_paper = paper_radius_design(&rings, gap) * s;
                assert!((frame.layout.paper_radius - expected_paper).abs() < EPS);
                assert!(
                    top.centerline_radius + top.drawn_thickness / 2.0
                        <= frame.layout.paper_radius + EPS,
                    "ring clipped by the paper edge at {count} rings"
                );
                assert!(frame.layout.paper_radius <= frame.outer_diameter_logical_px / 2.0 + EPS);
                assert!(
                    (frame.layout.pointer_tip_radius
                        - (frame.layout.paper_radius - 7.0 * s))
                        .abs()
                        < EPS
                );
                assert!(frame.layout.pointer_tip_radius < frame.layout.paper_radius);
                check_layout_clean(&frame, "rings geometry");
            }
        }
    }
}

#[test]
fn zero_one_five_twelve_thickness_four_rings_give_640_648_696_780() {
    for (count, expected_outer, expected_paper) in [
        (0usize, 640.0_f32, 313.0_f32),
        (1, 648.0, 286.0),
        (5, 696.0, 310.0),
        (12, 780.0, 352.0),
    ] {
        let rings: Vec<RingLayer> = (0..count)
            .map(|index| layer(PALETTE[index % PALETTE.len()], 4, &[(0, WEEK)]))
            .collect();
        let frame = renderer(96)
            .render_with_rings(&snap(), 640.0, &with_rings(rings.clone()))
            .unwrap();
        assert_eq!(frame.logical_diameter_px, 640.0);
        assert_eq!(frame.outer_diameter_logical_px, expected_outer, "{count} rings");
        assert_eq!(frame.width_px, expected_outer as u32, "{count} rings");
        assert_eq!(
            with_rings(rings.clone()).outer_diameter_logical_px(640.0).unwrap(),
            expected_outer,
            "{count} rings"
        );
        assert_eq!(frame.layout.rings.len(), count);
        assert_eq!(paper_radius_design(&rings, 2), expected_paper, "paper edge for {count} rings");
        assert_eq!(frame.layout.paper_radius, expected_paper, "paper edge for {count} rings");
        if count > 0 {
            let top = &frame.layout.rings[0];
            let bottom = &frame.layout.rings[count - 1];
            assert!((bottom.centerline_radius - bottom.thickness / 2.0 - 268.0).abs() < EPS);
            assert!(
                (top.centerline_radius + top.thickness / 2.0 - (266.0 + 6.0 * count as f32)).abs()
                    < EPS,
                "outer edge at {count} rings"
            );
            assert!(
                top.centerline_radius + top.thickness / 2.0
                    <= frame.outer_diameter_logical_px / 2.0,
                "outer ring is clipped at {count} rings"
            );
            let center = frame.outer_diameter_logical_px / 2.0;
            assert!((center - 320.0 - (expected_outer - 640.0) / 2.0).abs() < EPS);
            let pixel = sample_pixel(&frame, top.centerline_radius, 10.0);
            assert!(is_opaque_color(pixel, rings[0].color), "outermost band at {count}: {pixel:?}");
        }
        check_layout_clean(&frame, "thickness-four diameters");
    }
}

fn assert_base_disc_unchanged(base: &RenderFrame, grown: &RenderFrame, limit_logical: f32) {
    let base_k = base.width_px as f32 / base.outer_diameter_logical_px;
    let grown_k = grown.width_px as f32 / grown.outer_diameter_logical_px;
    let ratio = grown_k / base_k;
    let center_base = base.width_px as f32 / 2.0;
    let center_grown = grown.width_px as f32 / 2.0;
    // The base dial lives in the original inscribed circle. The square's
    // corners are transparent and legitimately carry parts of the outer
    // ring annulus, so only this disc is compared. The frame side is rounded
    // to whole physical pixels, so map by the actual scale and allow the
    // nearest-pixel neighbourhood (otherwise a half-pixel shift would fail).
    let mut compared = 0usize;
    let mut differing = 0usize;
    let mut max_difference = 0i32;
    for y in 0..base.height_px {
        for x in 0..base.width_px {
            let dx = x as f32 + 0.5 - center_base;
            let dy = y as f32 + 0.5 - center_base;
            if dx * dx + dy * dy > limit_logical * limit_logical {
                continue;
            }
            let gx = center_grown + dx * ratio - 0.5;
            let gy = center_grown + dy * ratio - 0.5;
            let x0 = gx.floor() as i32;
            let y0 = gy.floor() as i32;
            let x1 = (x0 + 1).min(grown.width_px as i32 - 1);
            let y1 = (y0 + 1).min(grown.height_px as i32 - 1);
            let tx = gx - x0 as f32;
            let ty = gy - y0 as f32;
            assert!(x0 >= 0 && y0 >= 0, "mapped pixel outside the grown frame");
            assert!(x1 < grown.width_px as i32 && y1 < grown.height_px as i32);
            let old = (y as usize * base.width_px as usize + x as usize) * 4;
            // Bilinear lookup at the exact fractional target because the
            // rounded physical side slightly changes the raster scale.
            let sample = |xi: i32, yi: i32, channel: usize| -> f32 {
                grown.pixels[(yi as usize * grown.width_px as usize + xi as usize) * 4 + channel]
                    as f32
            };
            let mut difference = 0i32;
            for channel in 0..4 {
                let top = sample(x0, y0, channel) * (1.0 - tx)
                    + sample(x1, y0, channel) * tx;
                let bottom = sample(x0, y1, channel) * (1.0 - tx)
                    + sample(x1, y1, channel) * tx;
                let value = top * (1.0 - ty) + bottom * ty;
                difference = difference.max(
                    (base.pixels[old + channel] as f32 - value).abs().round() as i32,
                );
            }
            max_difference = max_difference.max(difference);
            if difference > 16 {
                differing += 1;
            }
            compared += 1;
        }
    }
    assert!(compared > base.width_px as usize * base.width_px as usize / 5);
    // Callers only use this helper where the frame side maps the base
    // exactly (same physical k, whole-pixel shift), so the old strict bound
    // still holds: a handful of anti-alias samples, not a changed dial.
    assert!(
        differing * 1000 <= compared,
        "base dial changed at base {} -> grown {}: {differing} of {compared} pixels differ", base.outer_diameter_logical_px, grown.outer_diameter_logical_px
    );
    assert!(max_difference <= 32, "base dial edge changed too much: {max_difference}");
}


#[test]
fn rings_translate_the_inside_dial_unchanged_and_grow_only_the_frame() {
    let rings = sample_ring(5);
    let growth = growth_design(&rings, 2);
    assert_eq!(growth, 31);
    assert_eq!(
        paper_radius_design(&rings, 2),
        313.0,
        "five sample rings keep the base paper field"
    );
    for diameter in [400.0_f32, 640.0] {
        let s = diameter / 640.0;
        for demo in [false, true] {
            let snapshot = WeekSnapshot::from_weekday(4, 16, 0, demo).unwrap();
            let base = renderer(96).render(&snapshot, diameter).unwrap();
            let frame = renderer(96)
                .render_with_rings(&snapshot, diameter, &with_rings(rings.clone()))
                .unwrap();
            assert!(
                (frame.outer_diameter_logical_px
                    - expected_outer_diameter(&rings, diameter, 2, WeekdayPlacement::Inside))
                .abs()
                    < EPS
            );
            let shift = (frame.outer_diameter_logical_px - diameter) / 2.0;
            assert!((shift - growth as f32 * s).abs() < EPS);
            assert_eq!(frame.logical_diameter_px, diameter);
            assert_eq!(frame.layout.rings.len(), 5);
            assert_eq!(frame.layout.paper_radius, base.layout.paper_radius);
            assert_eq!(frame.layout.pointer_tip_radius, base.layout.pointer_tip_radius);
            assert_eq!(base.layout.demo_arcs, frame.layout.demo_arcs);
            // Only the frame grew: the dial content is the same, translated
            // by the symmetric growth. At 400 the rounded physical side makes
            // glyph ink differ by a fraction of a pixel, hence the tolerance.
            let tolerance = 1.5_f32;
            assert_eq!(base.layout.texts.len(), frame.layout.texts.len());
            for (old, new) in base.layout.texts.iter().zip(frame.layout.texts.iter()) {
                assert_eq!(old.role, new.role);
                assert_eq!(old.text, new.text);
                assert!((new.rect.x - old.rect.x - shift).abs() <= tolerance);
                assert!((new.rect.y - old.rect.y - shift).abs() <= tolerance);
                assert!((new.rect.width - old.rect.width).abs() <= tolerance);
                assert!((new.rect.height - old.rect.height).abs() <= tolerance);
            }
            for (old, new) in base.layout.hour_ticks.iter().zip(frame.layout.hour_ticks.iter()) {
                assert_eq!(old.hour_index, new.hour_index);
                assert!((new.segment.start.x - old.segment.start.x - shift).abs() < 1e-2);
                assert!((new.segment.start.y - old.segment.start.y - shift).abs() < 1e-2);
                assert!((new.segment.end.x - old.segment.end.x - shift).abs() < 1e-2);
                assert!((new.segment.end.y - old.segment.end.y - shift).abs() < 1e-2);
            }
            assert_eq!(base.layout.pointer.angle_deg, frame.layout.pointer.angle_deg);
            assert_eq!(
                base.layout.pointer.segments.len(),
                frame.layout.pointer.segments.len()
            );
            assert!((frame.layout.pointer.tip.x - base.layout.pointer.tip.x - shift).abs() < EPS);
            assert!((frame.layout.pointer.tip.y - base.layout.pointer.tip.y - shift).abs() < EPS);
            for (old, new) in base
                .layout
                .pointer
                .segments
                .iter()
                .zip(frame.layout.pointer.segments.iter())
            {
                for (a, b) in [
                    (old.start.x, new.start.x),
                    (old.start.y, new.start.y),
                    (old.end.x, new.end.x),
                    (old.end.y, new.end.y),
                ] {
                    assert!((b - a - shift).abs() <= tolerance);
                }
            }
            if let (Some(old), Some(new)) =
                (base.layout.current_day_underline, frame.layout.current_day_underline)
            {
                for (a, b) in [
                    (old.start.x, new.start.x),
                    (old.start.y, new.start.y),
                    (old.end.x, new.end.x),
                    (old.end.y, new.end.y),
                ] {
                    assert!((b - a - shift).abs() <= tolerance);
                }
            }
            assert_eq!(base.layout.weekend_hatch.len(), frame.layout.weekend_hatch.len());
            for (old, new) in base.layout.weekend_hatch.iter().zip(frame.layout.weekend_hatch.iter()) {
                for (a, b) in [
                    (old.start.x, new.start.x),
                    (old.start.y, new.start.y),
                    (old.end.x, new.end.x),
                    (old.end.y, new.end.y),
                ] {
                    assert!((b - a - shift).abs() < 1e-2);
                }
            }
            if diameter == 640.0 {
                // At 640 the raster scale is exactly 1; at 400 the rounded
                // frame side changes k by ~0.06% and glyph snapping differs.
                assert_base_disc_unchanged(&base, &frame, 260.0 * s);
            }
            check_layout_clean(&frame, "rings fit inside the field");
        }
    }
}

#[test]
fn pixel_identity_at_400_and_640_on_an_exact_scale_growth() {
    // Three 4-unit rings with the default gap 2: growth 16, so the frame
    // sides 672 (640) and 420 (400) scale the base dial exactly (k == s) and
    // the shift is a whole number of physical pixels. Here the inner disc
    // really is byte-identical after translation, at both diameters.
    let rings: Vec<RingLayer> = (0..3)
        .map(|index| layer(PALETTE[index], 4, &[(0, WEEK)]))
        .collect();
    assert_eq!(growth_design(&rings, 2), 16);
    for diameter in [400.0_f32, 640.0] {
        let snapshot = WeekSnapshot::from_weekday(4, 16, 0, false).unwrap();
        let base = renderer(96).render(&snapshot, diameter).unwrap();
        let grown = renderer(96)
            .render_with_rings(&snapshot, diameter, &with_rings(rings.clone()))
            .unwrap();
        assert_eq!(grown.outer_diameter_logical_px, diameter * 672.0 / 640.0);
        let shift = (grown.outer_diameter_logical_px - diameter) / 2.0;
        assert_eq!(shift, 16.0 * diameter / 640.0);
        assert_base_disc_unchanged(&base, &grown, 260.0 * diameter / 640.0);
        assert_eq!(grown.layout.rings.len(), 3);
    }
}

#[test]
fn overflowing_rings_grow_symmetrically_and_keep_the_pointer_gap() {
    let rings = vec![
        layer(PALETTE[0], 8, &[(0, WEEK)]),
        layer(PALETTE[1], 8, &[(0, WEEK)]),
        layer(PALETTE[2], 8, &[(0, WEEK)]),
        layer(PALETTE[3], 8, &[(0, WEEK)]),
        layer(PALETTE[4], 1, &[(0, WEEK)]),
    ];
    assert_eq!(growth_design(&rings, 2), 41);
    assert_eq!(
        paper_radius_design(&rings, 2),
        323.0,
        "non-empty stack: 268 + 41 + 14 units, independent of the layer count"
    );
    for diameter in [400.0_f32, 640.0] {
        let s = diameter / 640.0;
        for demo in [false, true] {
            let snapshot = WeekSnapshot::from_weekday(4, 16, 0, demo).unwrap();
            let base = renderer(96).render(&snapshot, diameter).unwrap();
            let grown = renderer(96)
                .render_with_rings(&snapshot, diameter, &with_rings(rings.clone()))
                .unwrap();
            let expected_outer =
                expected_outer_diameter(&rings, diameter, 2, WeekdayPlacement::Inside);
            assert!((grown.outer_diameter_logical_px - expected_outer).abs() < EPS);
            let shift = (grown.outer_diameter_logical_px - diameter) / 2.0;
            assert!((shift - 41.0 * s).abs() < EPS);
            assert_eq!(grown.logical_diameter_px, diameter);
            assert!(grown.outer_diameter_logical_px > diameter);
            assert_eq!(grown.layout.paper_radius, 323.0 * s);
            assert_eq!(grown.layout.pointer_tip_radius, 316.0 * s);
            if diameter == 640.0 {
                assert_base_disc_unchanged(&base, &grown, 260.0 * s);
            }
            let tolerance = 1.5_f32;
            assert_eq!(base.layout.texts.len(), grown.layout.texts.len());
            for (old, new) in base.layout.texts.iter().zip(grown.layout.texts.iter()) {
                assert_eq!(old.role, new.role);
                assert_eq!(old.text, new.text);
                assert!((new.rect.x - old.rect.x - shift).abs() <= tolerance);
                assert!((new.rect.y - old.rect.y - shift).abs() <= tolerance);
                assert!((new.rect.width - old.rect.width).abs() <= tolerance);
                assert!((new.rect.height - old.rect.height).abs() <= tolerance);
            }
            assert_eq!(base.layout.hour_ticks.len(), grown.layout.hour_ticks.len());
            for (old, new) in base.layout.hour_ticks.iter().zip(grown.layout.hour_ticks.iter()) {
                assert!((new.segment.start.x - old.segment.start.x - shift).abs() < 1e-2);
                assert!((new.segment.start.y - old.segment.start.y - shift).abs() < 1e-2);
                assert!((new.segment.end.x - old.segment.end.x - shift).abs() < 1e-2);
                assert!((new.segment.end.y - old.segment.end.y - shift).abs() < 1e-2);
            }
            assert_eq!(base.layout.demo_arcs, grown.layout.demo_arcs);
            assert_eq!(base.layout.pointer.segments.len(), 2);
            assert_eq!(base.layout.pointer.segments.len(), grown.layout.pointer.segments.len());
            let inner_old = &base.layout.pointer.segments[0];
            let inner_new = &grown.layout.pointer.segments[0];
            for (a, b) in [
                (inner_old.start.x, inner_new.start.x),
                (inner_old.start.y, inner_new.start.y),
                (inner_old.end.x, inner_new.end.x),
                (inner_old.end.y, inner_new.end.y),
            ] {
                assert!((b - a - shift).abs() <= tolerance);
            }
            let outer_old = &base.layout.pointer.segments[1];
            let outer_new = &grown.layout.pointer.segments[1];
            assert!((outer_new.start.x - outer_old.start.x - shift).abs() <= tolerance);
            assert!((outer_new.start.y - outer_old.start.y - shift).abs() <= tolerance);
            // The label/tick annulus gap between the two strokes is unchanged.
            let center = grown.outer_diameter_logical_px / 2.0;
            let gap_inner =
                ((inner_new.end.x - center).powi(2) + (inner_new.end.y - center).powi(2)).sqrt();
            let gap_outer =
                ((outer_new.start.x - center).powi(2) + (outer_new.start.y - center).powi(2)).sqrt();
            assert!((gap_inner - 156.0 * s).abs() < EPS);
            assert!((gap_outer - 258.0 * s).abs() < EPS);
            // The pointer reaches the paper edge minus 7 design units; the
            // paper itself now ends 4 units behind the outermost band.
            let tip_radius = ((grown.layout.pointer.tip.x - center).powi(2)
                + (grown.layout.pointer.tip.y - center).powi(2))
            .sqrt();
            assert!((tip_radius - (323.0 - 7.0) * s).abs() < EPS);
            assert_eq!(grown.layout.rings.len(), 5);
            let top = &grown.layout.rings[0];
            assert!(
                ((top.centerline_radius + top.thickness / 2.0) - 309.0 * s).abs() < EPS,
                "outermost band at 268 + growth = 309 design units"
            );
            assert!((grown.layout.paper_radius - (top.centerline_radius + top.thickness / 2.0) - 14.0 * s).abs() < EPS);
            assert!((center - diameter / 2.0 - shift).abs() < EPS);
            check_layout_clean(&grown, "base unchanged with overflowing rings");
        }
    }
}


#[test]
fn thicknesses_one_to_sixteen_scale_and_never_drop_below_one_physical_pixel() {
    for thickness in 1..=16u8 {
        let overlay = with_rings(vec![layer([30, 100, 150], thickness, &[(0, WEEK)])]);
        for (diameter, dpi) in [
            (640.0_f32, LOGICAL_DPI),
            (400.0, LOGICAL_DPI),
            (400.0, 144),
            (640.0, 144),
        ] {
            let frame = renderer(dpi)
                .render_with_rings(&snap(), diameter, &overlay)
                .unwrap();
            let ring = &frame.layout.rings[0];
            let s = diameter / 640.0;
            let nominal = thickness as f32 * s;
            assert!((ring.thickness - nominal).abs() < EPS);
            // The one-physical-pixel floor is applied in the same units as the
            // stroke: the drawn width follows the actual raster scale k.
            let frame_design = 640.0 + 2.0 * thickness as f32;
            let k = frame.width_px as f32 / frame_design;
            let expected_drawn = (thickness as f32 * k).max(1.0) / k * s;
            assert!((ring.drawn_thickness - expected_drawn).abs() < 2e-3, "t={thickness} D={diameter} dpi={dpi}: {:?}", ring.drawn_thickness);
            assert!(ring.drawn_thickness >= nominal - EPS);
            assert!(ring.drawn_thickness * dpi as f32 / 96.0 >= 1.0 - EPS);
            // A single band starts at 268; the frame is 640 + 2 * thickness
            // with no gap anywhere (N - 1 == 0). Non-empty: paper = 268 + t + 14.
            assert!(
                (frame.outer_diameter_logical_px
                    - expected_outer_diameter(&overlay.rings, diameter, 2, WeekdayPlacement::Inside))
                .abs()
                    < EPS
            );
            assert_eq!(frame.layout.paper_radius, (268.0 + thickness as f32 + 14.0) * s);
            assert_eq!(frame.layout.pointer_tip_radius, (268.0 + thickness as f32 + 7.0) * s);
            assert!((ring.centerline_radius - thickness as f32 / 2.0 * s - 268.0 * s).abs() < EPS);
            assert!(ring.inner_radius <= ring.centerline_radius + EPS);
            assert!(ring.outer_radius >= ring.centerline_radius - EPS);
        }
    }
}

#[test]
fn thickness_sixteen_is_a_real_valid_band_and_a_stack_of_them_still_frames_cleanly() {
    let one = with_rings(vec![layer(PALETTE[0], 16, &[(0, WEEK)])]);
    let frame = renderer(96).render_with_rings(&snap(), 640.0, &one).unwrap();
    let ring = &frame.layout.rings[0];
    assert!((ring.thickness - 16.0).abs() < EPS);
    assert!((ring.centerline_radius - 276.0).abs() < EPS, "268 + thickness/2");
    assert!((frame.outer_diameter_logical_px - (640.0 + 32.0)).abs() < EPS);
    check_layout_clean(&frame, "single 16-wide band");

    let many = with_rings(
        (0..6)
            .map(|index| layer(PALETTE[index % PALETTE.len()], 16, &[(0, WEEK)]))
            .collect(),
    );
    let frame = renderer(96).render_with_rings(&snap(), 640.0, &many).unwrap();
    assert_eq!(frame.layout.rings.len(), 6);
    assert!(frame.layout.rings.iter().all(|ring| (ring.thickness - 16.0).abs() < EPS));
    // default gap 2: 6 * 16 + 5 * 2 = 106 design units per side.
    assert!((frame.outer_diameter_logical_px - (640.0 + 2.0 * 106.0)).abs() < EPS);
    check_layout_clean(&frame, "six 16-wide bands");
}

#[test]
fn active_ranges_paint_clockwise_full_and_half_open() {
    let color = [20, 60, 140];
    let overlay = with_rings(vec![layer(
        color,
        6,
        &[(6960, 10080), (0, 60), (59, 480), (500, 600), (550, 700)],
    )]);
    let frame = renderer(96).render_with_rings(&snap(), 640.0, &overlay).unwrap();
    let ring = &frame.layout.rings[0];
    let radius = ring.centerline_radius;
    assert_eq!(ring.active_ranges, vec![(0, 480), (500, 700), (6960, 10080)]);
    for minute in [120.0_f32, 460.0, 600.0, 7000.0, 10000.0] {
        let pixel = sample_pixel(&frame, radius, minute * 360.0 / 10080.0);
        assert!(is_opaque_color(pixel, color), "active minute {minute}: {pixel:?}");
    }
    for minute in [490.0_f32, 900.0, 6000.0, 6900.0] {
        let pixel = sample_pixel(&frame, radius, minute * 360.0 / 10080.0);
        assert_eq!(pixel[3], 255, "opaque paper under inactive minute {minute}: {pixel:?}");
        assert!(!is_opaque_color(pixel, color), "inactive minute {minute} must be only the faint track: {pixel:?}");
        assert!(pixel[2] > pixel[0] && pixel[0] < 250, "faint track at {minute}: {pixel:?}");
    }

    let full_color = [30, 140, 80];
    let full = with_rings(vec![layer(full_color, 8, &[(0, WEEK)])]);
    let full_frame = renderer(96).render_with_rings(&snap(), 640.0, &full).unwrap();
    let full_radius = full_frame.layout.rings[0].centerline_radius;
    for angle in [0.0_f32, 45.0, 90.0, 180.0, 270.0, 359.0] {
        let pixel = sample_pixel(&full_frame, full_radius, angle);
        assert!(is_opaque_color(pixel, full_color), "full-week ring at {angle}: {pixel:?}");
    }
}

#[test]
fn optional_countdown_caption_is_independent_of_demo() {
    let rings = vec![layer(PALETTE[0], 4, &deepseek_week_ranges())];
    let caption = RingCaption {
        name: String::from("DeepSeek"),
        state: String::from("До конца: 60 ч 00 мин"),
    };
    for demo in [false, true] {
        for diameter in [400.0_f32, 640.0] {
            let snapshot = WeekSnapshot::from_weekday(4, 16, 0, demo).unwrap();
            let overlay = RingOverlay { rings: rings.clone(), caption: Some(caption.clone()) };
            let frame = renderer(96).render_with_rings(&snapshot, diameter, &overlay).unwrap();
            let texts = &frame.layout.texts;
            let name = texts.iter().find(|t| t.role == TextRole::RingName).expect("ring name text");
            let state = texts.iter().find(|t| t.role == TextRole::RingCountdown).expect("ring state text");
            assert_eq!(name.text, "DEEPSEEK");
            assert_eq!(state.text, caption.state);
            assert_eq!(texts.iter().filter(|t| t.role == TextRole::RingName).count(), 1);
            assert_eq!(texts.iter().filter(|t| t.role == TextRole::RingCountdown).count(), 1);
            assert!(name.rect.bottom() <= state.rect.y + EPS, "name must be above the countdown");
            let center = frame.outer_diameter_logical_px / 2.0;
            assert!(((name.rect.x + name.rect.width / 2.0) - center).abs() < 1.0);
            assert!(((state.rect.x + state.rect.width / 2.0) - center).abs() < 1.0);
            assert_eq!(texts.iter().any(|t| t.role == TextRole::DemoState), demo);
            assert_eq!(texts.iter().any(|t| t.role == TextRole::DemoCountdown), demo);
            assert_eq!(texts.len(), if demo { 14 } else { 12 });
            check_layout_clean(&frame, "ring caption");

            let plain = with_rings(rings.clone());
            let plain_frame = renderer(96).render_with_rings(&snapshot, diameter, &plain).unwrap();
            assert!(!plain_frame.layout.texts.iter().any(|t| matches!(t.role, TextRole::RingName | TextRole::RingCountdown)));
            assert_eq!(plain_frame.layout.texts.len(), if demo { 12 } else { 10 });
        }
    }
}

#[test]
fn long_names_are_limited_before_measurement_and_shortened_safely() {
    let mut dirty = String::from("  первая");
    dirty.push(char::from(10));
    dirty.push_str("строка");
    dirty.push(char::from(9));
    dirty.push(char::from(7));
    dirty.push_str("имени ");
    let huge = "Ж".repeat(512 * 1024);
    assert_eq!(huge.len(), 1024 * 1024, "one mebibyte of two-byte Cyrillic characters");
    dirty.push_str(&huge);
    let state = String::from("До конца: 60 ч 00 мин");
    for diameter in [400.0_f32, 640.0] {
        let overlay = RingOverlay {
            rings: vec![layer(PALETTE[0], 4, &[(0, WEEK)])],
            caption: Some(RingCaption { name: dirty.clone(), state: state.clone() }),
        };
        let frame = renderer(96).render_with_rings(&snap_demo(), diameter, &overlay).unwrap();
        let name = frame
            .layout
            .texts
            .iter()
            .find(|t| t.role == TextRole::RingName)
            .expect("long ring name");
        assert!(name.text.chars().count() <= 48, "bounded name: {:?}", name.text);
        assert!(name.text.chars().count() < 48, "wide name is shortened: {:?}", name.text);
        assert!(name.text.ends_with('…'));
        assert!(!name.text.chars().any(|c| c.is_control()));
        assert!(!name.text.contains("  "));
        assert!(name.text.chars().all(|c| !c.is_alphabetic() || c.is_uppercase()));
        assert_eq!(overlay.caption.as_ref().unwrap().name.len(), dirty.len());
        check_layout_clean(&frame, "long name caption");
        // The tail beyond the bounded prefix cannot affect the frame at all.
        let prefix: String = dirty.chars().take(48).collect();
        let short = RingOverlay {
            rings: overlay.rings.clone(),
            caption: Some(RingCaption { name: prefix, state: state.clone() }),
        };
        let short_frame = renderer(96).render_with_rings(&snap_demo(), diameter, &short).unwrap();
        assert_eq!(frame, short_frame);
    }
}

#[test]
fn invalid_rings_are_reported_and_leave_the_overlay_untouched() {
    let good = layer(PALETTE[0], 4, &[(0, 400)]);
    let bad_cases = [
        layer(PALETTE[1], 0, &[(0, 400)]),
        layer(PALETTE[1], 17, &[(0, 400)]),
        layer(PALETTE[1], 4, &[(10, 10)]),
        layer(PALETTE[1], 4, &[(20, 10)]),
        layer(PALETTE[1], 4, &[(0, 10081)]),
    ];
    for bad in bad_cases {
        let overlay = with_rings(vec![good.clone(), bad]);
        let before = overlay.clone();
        match renderer(96).render_with_rings(&snap(), 640.0, &overlay) {
            Err(RenderError::InvalidRing { index: 1, .. }) => {}
            other => panic!("expected InvalidRing at index 1, got {other:?}"),
        }
        assert_eq!(overlay, before);
        assert!(matches!(
            overlay.outer_diameter_logical_px(640.0),
            Err(RenderError::InvalidRing { index: 1, .. })
        ));
    }
    assert!(matches!(
        RingOverlay::default().outer_diameter_logical_px(399.0),
        Err(RenderError::InvalidDiameter(_))
    ));
}

#[test]
fn oversized_frames_fail_cleanly_without_losing_the_ring_list() {
    let many: Vec<RingLayer> = (0..4000)
        .map(|i| layer(PALETTE[i % PALETTE.len()], 8, &[(0, WEEK)]))
        .collect();
    let overlay = with_rings(many);
    let expected_outer = expected_outer_diameter(&overlay.rings, 640.0, 2, WeekdayPlacement::Inside);
    let measured = overlay.outer_diameter_logical_px(640.0).unwrap();
    assert!((measured - expected_outer).abs() < EPS);
    assert!(measured > 16_384.0);
    assert_eq!(overlay.rings.len(), 4000);
    assert!(matches!(
        renderer(96).render_with_rings(&snap(), 640.0, &overlay),
        Err(RenderError::LayoutOverflow(_))
    ));
    assert_eq!(overlay.rings.len(), 4000, "the ring set must survive an overflow error");
    assert_eq!(overlay.rings[1999].thickness, 8);

    let one = with_rings(vec![layer(PALETTE[0], 4, &[(0, WEEK)])]);
    for diameter in [1_000_000_000.0_f32, 1e20, f32::MAX] {
        assert!(matches!(
            renderer(96).render_with_rings(&snap(), diameter, &one),
            Err(RenderError::LayoutOverflow(_))
        ));
        assert!(matches!(
            renderer(96).render_with_rings(&snap(), diameter, &RingOverlay::default()),
            Err(RenderError::LayoutOverflow(_))
        ));
    }
    assert!(physical_side_px(f32::MAX, 96) > 16_384);
    assert_eq!(physical_side_px(f32::INFINITY, 96), 0);
    assert_eq!(one.rings.len(), 1, "an error must not consume the caller's overlay");
}

#[test]
fn dpi_changes_only_the_physical_resolution_not_ring_layout() {
    let overlay = with_rings(vec![
        layer(PALETTE[0], 4, &deepseek_week_ranges()),
        layer(PALETTE[3], 1, &[(500, 900)]),
        layer(PALETTE[5], 8, &[(0, WEEK)]),
    ]);
    let a = renderer(96).render_with_rings(&snap(), 400.0, &overlay).unwrap();
    let b = renderer(144).render_with_rings(&snap(), 400.0, &overlay).unwrap();
    assert_eq!(a.outer_diameter_logical_px, b.outer_diameter_logical_px);
    assert_eq!(a.width_px, physical_side_px(a.outer_diameter_logical_px, 96));
    assert_eq!(b.width_px, physical_side_px(b.outer_diameter_logical_px, 144));
    assert!(b.width_px > a.width_px);
    assert_eq!(a.layout.rings.len(), b.layout.rings.len());
    for (ra, rb) in a.layout.rings.iter().zip(b.layout.rings.iter()) {
        assert_eq!(ra.color, rb.color);
        assert_eq!(ra.thickness, rb.thickness);
        assert_eq!(ra.centerline_radius, rb.centerline_radius);
        assert_eq!(ra.active_ranges, rb.active_ranges);
        assert!(rb.drawn_thickness * 144.0 / 96.0 >= 1.0 - EPS);
    }
    assert_eq!(a.layout.hour_ticks, b.layout.hour_ticks);
    assert_eq!(a.layout.texts.len(), b.layout.texts.len());
    for (ta, tb) in a.layout.texts.iter().zip(b.layout.texts.iter()) {
        assert_eq!(ta.role, tb.role);
        assert_eq!(ta.text, tb.text);
        assert!((ta.rect.x - tb.rect.x).abs() <= 2.0);
        assert!((ta.rect.y - tb.rect.y).abs() <= 2.0);
        assert!((ta.rect.width - tb.rect.width).abs() <= 2.0);
        assert!((ta.rect.height - tb.rect.height).abs() <= 2.0);
    }
    assert_eq!(a.pixels.len(), a.width_px as usize * a.width_px as usize * 4);
    assert_eq!(b.pixels.len(), b.width_px as usize * b.width_px as usize * 4);
}

#[test]
fn hiding_and_reordering_pack_the_inner_bands_and_leave_the_base_alone() {
    let a = layer([50, 130, 96], 6, &[(0, 500)]);
    let b = layer([180, 83, 56], 2, &[(1000, 1500)]);
    let c = layer([47, 108, 143], 4, &[(2000, 2600)]);
    let s = 0.625_f32;
    let full = renderer(96)
        .render_with_rings(&snap(), 400.0, &with_rings(vec![a.clone(), b.clone(), c.clone()]))
        .unwrap();
    let hidden = renderer(96)
        .render_with_rings(&snap(), 400.0, &with_rings(vec![a.clone(), c.clone()]))
        .unwrap();
    assert_eq!(full.layout.rings.len(), 3);
    assert_eq!(hidden.layout.rings.len(), 2);
    assert_eq!(full.outer_diameter_logical_px, 420.0);
    assert_eq!(hidden.outer_diameter_logical_px, 415.0);
    // The innermost band keeps its 268 edge; bands outside the hidden slot
    // move inward by the freed `thickness + gap` slot (2 + 2 design units).
    assert!((full.layout.rings[2].centerline_radius - hidden.layout.rings[1].centerline_radius).abs() < EPS);
    assert!((full.layout.rings[0].centerline_radius - hidden.layout.rings[0].centerline_radius - (2.0 + 2.0) * s).abs() < EPS);
    assert_eq!(hidden.layout.rings[0].color, a.color);
    assert_eq!(hidden.layout.rings[1].color, c.color);
    // Hidden bands free exactly their slot: 2 * (thickness + gap) less frame.
    assert!(
        (full.outer_diameter_logical_px - hidden.outer_diameter_logical_px
            - 2.0 * (2.0 + 2.0) * s)
            .abs()
            < EPS
    );

    let swapped = renderer(96)
        .render_with_rings(&snap(), 400.0, &with_rings(vec![c.clone(), b.clone(), a.clone()]))
        .unwrap();
    assert_eq!(swapped.outer_diameter_logical_px, full.outer_diameter_logical_px);
    assert_eq!(swapped.layout.rings[0].color, c.color);
    assert_eq!(swapped.layout.rings[2].color, a.color);
    assert!(swapped.layout.rings[0].centerline_radius > swapped.layout.rings[1].centerline_radius);
    assert!(swapped.layout.rings[1].centerline_radius > swapped.layout.rings[2].centerline_radius);
    assert!((swapped.layout.rings[2].centerline_radius - 271.0 * s).abs() < EPS);

    // A thicker middle band repacks the outer rings.
    let thicker_middle = layer([180, 83, 56], 4, &[(1000, 1500)]);
    let thicker = renderer(96)
        .render_with_rings(&snap(), 400.0, &with_rings(vec![a.clone(), thicker_middle, c.clone()]))
        .unwrap();
    assert_eq!(thicker.outer_diameter_logical_px, 422.5);
    assert!((thicker.layout.rings[2].centerline_radius - 270.0 * s).abs() < EPS);
    assert!((thicker.layout.rings[1].centerline_radius - 276.0 * s).abs() < EPS);
    assert!((thicker.layout.rings[0].centerline_radius - 283.0 * s).abs() < EPS);

    // Changing the stack never moves the dial within its own coordinates: the
    // base reading is the same text, translated by the symmetric frame growth.
    let base = renderer(96).render(&snap(), 400.0).unwrap();
    for frame in [&full, &hidden, &swapped, &thicker] {
        let shift = (frame.outer_diameter_logical_px - 400.0) / 2.0;
        assert!((frame.outer_diameter_logical_px / 2.0 - 200.0 - shift).abs() < EPS);
        assert_eq!(base.layout.texts.len(), frame.layout.texts.len());
        for (old, new) in base.layout.texts.iter().zip(frame.layout.texts.iter()) {
            assert_eq!(old.role, new.role);
            assert_eq!(old.text, new.text);
            assert!((new.rect.x - old.rect.x - shift).abs() <= 1.5);
            assert!((new.rect.y - old.rect.y - shift).abs() <= 1.5);
        }
        check_layout_clean(frame, "hide/reorder");
    }

    // Hiding one of five equal bands shrinks the frame by exactly
    // 2 * (thickness + gap) and keeps the dial centred.
    let thick: Vec<RingLayer> = (0..5).map(|_| layer(PALETTE[0], 8, &[(0, WEEK)])).collect();
    let five = renderer(96)
        .render_with_rings(&snap(), 400.0, &with_rings(thick.clone()))
        .unwrap();
    let four = renderer(96)
        .render_with_rings(&snap(), 400.0, &with_rings(thick[1..].to_vec()))
        .unwrap();
    assert!((five.outer_diameter_logical_px - 460.0).abs() < EPS);
    assert!((four.outer_diameter_logical_px - 447.5).abs() < EPS);
    assert!((five.outer_diameter_logical_px - four.outer_diameter_logical_px - 2.0 * (8.0 + 2.0) * s).abs() < EPS);
    assert!((five.outer_diameter_logical_px / 2.0 - 230.0).abs() < EPS);
    assert!((four.outer_diameter_logical_px / 2.0 - 223.75).abs() < EPS);
    // Any non-empty stack puts the paper at cursor + 14: 268 + 48 + 14 = 330
    // for five bands, 268 + 38 + 14 = 320 for four.
    assert!((five.layout.paper_radius - 330.0 * s).abs() < EPS);
    assert!((four.layout.paper_radius - 320.0 * s).abs() < EPS);
}


#[test]
fn week_arc_flag_hides_only_the_red_arc_and_keeps_size_and_pointer() {
    let cases = [(0usize, Vec::new()), (5, sample_ring(5)), (12, sample_ring(12))];
    for diameter in [400.0_f32, 640.0] {
        let s = diameter / 640.0;
        for (count, rings) in cases.iter().cloned() {
            let overlay = with_rings(rings);
            let on = renderer(96)
                .render_with_rings_and_week_arc(&snap(), diameter, &overlay, true)
                .unwrap();
            let off = renderer(96)
                .render_with_rings_and_week_arc(&snap(), diameter, &overlay, false)
                .unwrap();
            let legacy = renderer(96).render_with_rings(&snap(), diameter, &overlay).unwrap();
            assert_eq!(legacy, on, "render_with_rings keeps the week arc on");
            assert_eq!(on.logical_diameter_px, off.logical_diameter_px);
            assert_eq!(on.outer_diameter_logical_px, off.outer_diameter_logical_px);
            assert_eq!(on.width_px, off.width_px);
            assert_eq!(on.layout, off.layout, "the flag must not move the layout");
            assert_ne!(on.pixels, off.pixels, "hiding the arc must change pixels");

            let arc_radius = 264.0 * s;
            let on_pixel = sample_pixel(&on, arc_radius, 120.0);
            let off_pixel = sample_pixel(&off, arc_radius, 120.0);
            assert!(is_red_stroke(on_pixel), "week arc at {diameter}/{count}: {on_pixel:?}");
            assert!(!is_red_stroke(off_pixel), "week arc hidden at {diameter}/{count}: {off_pixel:?}");

            // With the flag off every differing pixel belongs to the arc band.
            let width = on.width_px;
            let center = width as f32 / 2.0;
            let limit = 268.0 * s;
            let mut differing = 0usize;
            for y in 0..width {
                for x in 0..width {
                    let i = (y as usize * width as usize + x as usize) * 4;
                    if on.pixels[i..i + 4] == off.pixels[i..i + 4] {
                        continue;
                    }
                    let dx = x as f32 + 0.5 - center;
                    let dy = y as f32 + 0.5 - center;
                    assert!(
                        dx * dx + dy * dy <= limit * limit,
                        "week arc toggle changed a pixel outside the arc band"
                    );
                    differing += 1;
                }
            }
            assert!(differing > 0);
        }
    }
}

#[test]
fn week_arc_is_absent_at_week_start_even_when_enabled() {
    let midnight = WeekSnapshot::from_weekday(0, 0, 0, false).unwrap();
    for diameter in [400.0_f32, 640.0] {
        let on = renderer(96)
            .render_with_rings_and_week_arc(&midnight, diameter, &RingOverlay::default(), true)
            .unwrap();
        let off = renderer(96)
            .render_with_rings_and_week_arc(&midnight, diameter, &RingOverlay::default(), false)
            .unwrap();
        assert_eq!(on, off);
    }
}

#[test]
fn pointer_is_painted_over_the_inner_rings_up_to_the_paper_edge_minus_seven() {
    let color = [30, 130, 90];
    let ring = layer(color, 6, &[(0, WEEK)]);
    for diameter in [400.0_f32, 640.0] {
        let s = diameter / 640.0;
        let snapshot = snap();
        let frame = renderer(96)
            .render_with_rings(&snapshot, diameter, &with_rings(vec![ring.clone()]))
            .unwrap();
        let center = frame.outer_diameter_logical_px / 2.0;
        let radius = frame.layout.rings[0].centerline_radius;
        let angle = frame.layout.pointer.angle_deg;
        let on_pointer = sample_pixel(&frame, radius, angle);
        assert!(is_red_stroke(on_pointer), "pointer must cover the ring: {on_pointer:?}");
        let beside_pointer = sample_pixel(&frame, radius, angle + 3.0);
        assert!(is_opaque_color(beside_pointer, color), "ring beside pointer: {beside_pointer:?}");
        assert!((radius - 271.0 * s).abs() < EPS);
        let tip_radius = ((frame.layout.pointer.tip.x - center).powi(2)
            + (frame.layout.pointer.tip.y - center).powi(2))
        .sqrt();
        assert!((tip_radius - 281.0 * s).abs() < EPS);
    }
}

fn acceptance_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(ACCEPTANCE_DIR)
        .join(name)
}

fn straight_alpha(pixels: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(pixels.len());
    for px in pixels.chunks_exact(4) {
        let a = px[3] as u32;
        for c in 0..3 {
            let v = if a == 0 {
                0
            } else {
                ((px[c] as u32 * 255 + a / 2) / a).min(255) as u8
            };
            out.push(v);
        }
        out.push(px[3]);
    }
    out
}

fn write_png(frame: &RenderFrame, name: &str) -> PathBuf {
    let path = acceptance_path(name);
    fs::create_dir_all(path.parent().expect("acceptance directory")).unwrap();
    let file = File::create(&path).expect("snapshot file can be created");
    let mut encoder = png::Encoder::new(BufWriter::new(file), frame.width_px, frame.height_px);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    let mut writer = encoder.write_header().expect("PNG header");
    writer
        .write_image_data(&straight_alpha(&frame.pixels))
        .expect("PNG pixel data");
    writer.finish().expect("PNG trailer");
    path
}

#[test]
fn writes_zero_one_five_and_twelve_ring_snapshots_at_400_and_640() {
    let r = renderer(LOGICAL_DPI);
    for diameter in [400u32, 640] {
        for count in [0usize, 1, 5, 12] {
            let overlay = if count == 0 {
                with_rings(vec![])
            } else {
                RingOverlay {
                    rings: sample_ring(count),
                    caption: Some(RingCaption {
                        name: String::from(if count == 1 { "DeepSeek −50%" } else { "Рабочее время" }),
                        state: String::from("До конца: 60 ч 00 мин"),
                    }),
                }
            };
            let frame = r
                .render_with_rings(&snap(), diameter as f32, &overlay)
                .unwrap();
            assert_eq!(frame.width_px, physical_side_px(frame.outer_diameter_logical_px, 96));
            assert_eq!(frame.pixels.len(), frame.width_px as usize * frame.width_px as usize * 4);
            assert_eq!(frame.layout.rings.len(), count);
            assert_eq!(frame.layout.rings.is_empty(), count == 0);
            check_layout_clean(&frame, &format!("{diameter}-{count}.png"));
            let path = write_png(&frame, &format!("{diameter}-{count}.png"));
            assert!(path.is_file());
            if count == 0 {
                let base = r.render(&snap(), diameter as f32).unwrap();
                assert_eq!(frame, base);
            }
        }
    }
    for name in [
        "400-0.png", "400-1.png", "400-5.png", "400-12.png",
        "640-0.png", "640-1.png", "640-5.png", "640-12.png",
    ] {
        assert!(acceptance_path(name).is_file(), "missing snapshot {name}");
    }
    assert!(acceptance_path("640-12.png").is_file(), "target assertion 640-12.png");
}
