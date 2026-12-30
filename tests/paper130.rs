//! C-YANDEX-WINDOW T-005: one shared frame/hit geometry, gap and weekday view options.
//!
//! These tests only use the neutral paper API: plain RingLayer week-minute
//! ranges, no calendar or schedule projection imports.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::PathBuf;

use w_clock::paper::{
    physical_side_px, PaperOptions, Point, RenderError, RenderFrame, Renderer, RingLayer,
    RingOverlay, Segment, TextRole, WeekdayPlacement, LOGICAL_DPI, OUTSIDE_WEEKDAY_FIELD,
    RING_GAP_DEFAULT, RING_GAP_MAX, RING_GAP_MIN, RING_START_DESIGN, SYSTEM_FONT_CANDIDATES,
};
use w_clock::week::WeekSnapshot;

const EPS: f32 = 1e-3;
const WEEK: u16 = 10_080;
const ACCEPTANCE_DIR: &str = "target/acceptance";

const COLORS: [[u8; 3]; 4] = [[50, 130, 96], [47, 108, 143], [180, 83, 56], [124, 92, 158]];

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
    panic!("no Cyrillic system font found for the Paper tests");
}

fn renderer(dpi: u32) -> Renderer {
    Renderer::new(font_bytes(), dpi).expect("the system font must be a valid Cyrillic font")
}

fn snap() -> WeekSnapshot {
    WeekSnapshot::from_weekday(4, 16, 0, false).expect("Friday 16:00")
}

fn full(thickness: u8, color: [u8; 3]) -> RingLayer {
    RingLayer { color, thickness, active_ranges: vec![(0, WEEK)] }
}

fn overlay(rings: Vec<RingLayer>) -> RingOverlay {
    RingOverlay { rings, caption: None }
}

fn growth_for(rings: &[RingLayer], gap: u8) -> f32 {
    let effective: Vec<&RingLayer> = rings.iter().filter(|ring| !ring.active_ranges.is_empty()).collect();
    let sum: f32 = effective.iter().map(|ring| ring.thickness as f32).sum();
    sum + effective.len().saturating_sub(1) as f32 * gap as f32
}

fn corner_radii(rect: &w_clock::paper::Rect, center: Point) -> [f32; 4] {
    [
        Point::new(rect.x, rect.y),
        Point::new(rect.x + rect.width, rect.y),
        Point::new(rect.x, rect.y + rect.height),
        Point::new(rect.x + rect.width, rect.y + rect.height),
    ]
    .map(|p| ((p.x - center.x).powi(2) + (p.y - center.y).powi(2)).sqrt())
}

fn check_clean(frame: &RenderFrame, context: &str) {
    let side = frame.outer_diameter_logical_px;
    let layout = &frame.layout;
    for (index, text) in layout.texts.iter().enumerate() {
        assert!(text.rect.width > 0.0 && text.rect.height > 0.0, "{context}: empty text");
        assert!(text.rect.is_inside(side, side), "{context}: clipped text {:?}", text.role);
        for other in layout.texts.iter().skip(index + 1) {
            assert!(!text.rect.intersects(&other.rect), "{context}: text overlap {:?}/{:?}", text.role, other.role);
        }
        for tick in &layout.hour_ticks {
            assert!(!text.rect.intersects_segment(&tick.segment), "{context}: text {:?} hits tick {}", text.role, tick.hour_index);
        }
        for segment in &layout.pointer.segments {
            assert!(!segment.intersects_rect(&text.rect), "{context}: pointer hits text {:?}", text.role);
        }
    }
    for tick in &layout.hour_ticks {
        assert!(tick.segment.start.x >= 0.0 && tick.segment.end.x <= side);
    }
    assert!(layout.pointer.tip.x >= 0.0 && layout.pointer.tip.x <= side);
    for ring in &layout.rings {
        assert!(
            ring.centerline_radius + ring.drawn_thickness / 2.0 <= side / 2.0 + EPS,
            "{context}: ring clipped by the frame"
        );
        assert!(ring.centerline_radius >= ring.drawn_thickness / 2.0);
    }
    assert!((layout.center.x - side / 2.0).abs() < EPS, "{context}: centre x");
    assert!((layout.center.y - side / 2.0).abs() < EPS, "{context}: centre y");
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
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(ACCEPTANCE_DIR).join(name);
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

fn pixel_at(frame: &RenderFrame, point: Point) -> [u8; 4] {
    let x = point.x.floor() as i32;
    let y = point.y.floor() as i32;
    assert!(x >= 0 && y >= 0);
    assert!(x < frame.width_px as i32 && y < frame.height_px as i32, "point {point:?} outside frame");
    let index = (y as usize * frame.width_px as usize + x as usize) * 4;
    frame.pixels[index..index + 4].try_into().unwrap()
}

fn point_at(center: Point, radius: f32, angle_deg: f32) -> Point {
    let a = angle_deg.to_radians();
    Point::new(center.x + radius * a.sin(), center.y - radius * a.cos())
}

#[test]
fn control_diameters_in_and_out_match_the_approved_table() {
    let r = renderer(96);
    let cases: [(&[u8], u8, u32, u32); 6] = [
        (&[], 2, 640, 768),
        (&[1], 0, 642, 770),
        (&[1], 8, 642, 770),
        (&[1, 8], 0, 658, 786),
        (&[1, 8], 8, 674, 802),
        (&[1, 8], 2, 662, 790),
    ];
    for (thicknesses, gap, inside_side, outside_side) in cases {
        let rings: Vec<RingLayer> = thicknesses
            .iter()
            .enumerate()
            .map(|(index, thickness)| full(*thickness, COLORS[index % COLORS.len()]))
            .collect();
        let built = overlay(rings.clone());
        for (placement, expected) in [
            (WeekdayPlacement::Inside, inside_side),
            (WeekdayPlacement::Outside, outside_side),
        ] {
            let options = PaperOptions::new(gap, placement);
            let frame = r
                .render_with_options(&snap(), 640.0, &built, true, &options)
                .unwrap();
            assert_eq!(frame.logical_diameter_px, 640.0);
            assert_eq!(frame.outer_diameter_logical_px, expected as f32, "{thicknesses:?} gap {gap} {placement:?}");
            assert_eq!(frame.width_px, expected, "{thicknesses:?} gap {gap} {placement:?}");
            assert_eq!(frame.height_px, expected);
            assert_eq!(built.outer_diameter_logical_px_with(640.0, &options).unwrap(), expected as f32);
            assert_eq!(frame.layout.rings.len(), thicknesses.len());
            assert_eq!(frame.layout.gap, gap);
            assert_eq!(frame.layout.weekdays, placement);
            assert!((frame.layout.center.x - expected as f32 / 2.0).abs() < EPS);
            check_clean(&frame, "control diameters");
        }
    }

    // Hiding the second band returns the one-band sizes again.
    for gap in [0u8, 2, 8] {
        let two = overlay(vec![full(1, COLORS[0]), full(8, COLORS[1])]);
        let one = overlay(vec![full(1, COLORS[0])]);
        for (placement, expected) in [
            (WeekdayPlacement::Inside, 642u32),
            (WeekdayPlacement::Outside, 770u32),
        ] {
            let options = PaperOptions::new(gap, placement);
            let two_width = r.render_with_options(&snap(), 640.0, &two, true, &options).unwrap().width_px;
            let two_expected = match (gap, placement) {
                (0, WeekdayPlacement::Inside) => 658,
                (2, WeekdayPlacement::Inside) => 662,
                (8, WeekdayPlacement::Inside) => 674,
                (0, WeekdayPlacement::Outside) => 786,
                (2, WeekdayPlacement::Outside) => 790,
                _ => 802,
            };
            assert_eq!(two_width, two_expected, "two bands, gap {gap}, {placement:?}");
            let hidden = r.render_with_options(&snap(), 640.0, &one, true, &options).unwrap();
            assert_eq!(hidden.width_px, expected, "hiding the second band, gap {gap}, {placement:?}");
        }
    }
}

#[test]
fn defaults_are_gap_two_and_weekdays_inside_and_old_calls_use_them() {
    assert_eq!(RING_GAP_DEFAULT, 2);
    assert_eq!(RING_GAP_MIN, 0);
    assert_eq!(RING_GAP_MAX, 8);
    assert_eq!(RING_START_DESIGN, 268.0);
    let options = PaperOptions::default();
    assert_eq!(options.gap, 2);
    assert_eq!(options.weekdays, WeekdayPlacement::Inside);

    let built = overlay(vec![full(4, COLORS[0]), full(1, COLORS[1])]);
    let a = renderer(96).render_with_rings(&snap(), 640.0, &built).unwrap();
    let b = renderer(96)
        .render_with_options(&snap(), 640.0, &built, true, &options)
        .unwrap();
    let c = renderer(96)
        .render_with_rings_and_week_arc(&snap(), 640.0, &built, true)
        .unwrap();
    assert_eq!(a, b);
    assert_eq!(a, c);
    assert_eq!(options.gap, a.layout.gap);
    assert_eq!(
        built.outer_diameter_logical_px(640.0).unwrap(),
        built.outer_diameter_logical_px_with(640.0, &options).unwrap()
    );
    assert_eq!(a.outer_diameter_logical_px, 640.0 + 2.0 * (4.0 + 1.0 + 2.0));
}

#[test]
fn gap_outside_zero_to_eight_is_rejected_without_changing_the_overlay() {
    let built = overlay(vec![full(4, COLORS[0]), full(2, COLORS[1])]);
    let before = built.clone();
    for gap in [9u8, 10, 255] {
        let options = PaperOptions::new(gap, WeekdayPlacement::Inside);
        match renderer(96).render_with_options(&snap(), 640.0, &built, true, &options) {
            Err(RenderError::InvalidGap(value)) => assert_eq!(value, gap),
            other => panic!("expected InvalidGap({gap}), got {other:?}"),
        }
        assert!(matches!(
            built.outer_diameter_logical_px_with(640.0, &options),
            Err(RenderError::InvalidGap(_))
        ));
    }
    assert_eq!(built, before, "an invalid gap must leave the overlay untouched");
    for gap in 0..=8u8 {
        let options = PaperOptions::new(gap, WeekdayPlacement::Inside);
        assert!(renderer(96).render_with_options(&snap(), 640.0, &built, true, &options).is_ok());
    }
    // The gap is validated even for an empty stack.
    assert!(matches!(
        renderer(96).render_with_options(&snap(), 640.0, &RingOverlay::default(), true, &PaperOptions::new(9, WeekdayPlacement::Inside)),
        Err(RenderError::InvalidGap(9))
    ));
}

#[test]
fn empty_layers_take_no_space_and_layout_keeps_the_source_layer_index() {
    let make = |thickness: u8, ranges: Vec<(u16, u16)>| RingLayer {
        color: [40, 120, 160],
        thickness,
        active_ranges: ranges,
    };
    let rings = vec![
        make(2, vec![(0, WEEK)]),
        make(8, Vec::new()),
        make(2, vec![(0, WEEK)]),
    ];
    let built = overlay(rings.clone());
    let frame = renderer(96).render_with_rings(&snap(), 640.0, &built).unwrap();
    // Only two non-empty bands: 2 + 2 + one gap 2 = 6 -> 640 + 12 = 652.
    assert_eq!(frame.outer_diameter_logical_px, 652.0);
    assert_eq!(frame.layout.rings.len(), 2);
    assert_eq!(frame.layout.rings[0].layer_index, 0);
    assert_eq!(frame.layout.rings[1].layer_index, 2);
    assert!((frame.layout.rings[1].centerline_radius - 269.0).abs() < EPS);
    assert!((frame.layout.rings[0].centerline_radius - 273.0).abs() < EPS);
    let nominal_gap = (frame.layout.rings[0].centerline_radius
        - frame.layout.rings[0].thickness / 2.0)
        - (frame.layout.rings[1].centerline_radius + frame.layout.rings[1].thickness / 2.0);
    assert!((nominal_gap - 2.0).abs() < EPS);
    assert!(frame.layout.band_for_layer(1).is_none(), "the empty layer has no band");
    assert!(frame.layout.band_for_layer(3).is_none());
    assert_eq!(frame.layout.band_for_layer(2).unwrap().layer_index, 2);
    assert_eq!(frame.layout.band_for_layer(0).unwrap().layer_index, 0);
    assert_eq!(frame.layout.band_index_at_radius(269.0), Some(1));
    assert_eq!(frame.layout.band_index_at_radius(273.0), Some(0));

    // Two non-empty rings take the same space as the same layers with an
    // empty layer between them.
    let two = overlay(vec![make(2, vec![(0, WEEK)]), make(2, vec![(0, WEEK)])]);
    assert_eq!(two.outer_diameter_logical_px(640.0).unwrap(), 652.0);

    // All-empty stack is the original dial, byte for byte.
    let none = overlay(vec![make(8, Vec::new()), make(1, Vec::new())]);
    let plain = renderer(96).render(&snap(), 640.0).unwrap();
    let rendered = renderer(96).render_with_rings(&snap(), 640.0, &none).unwrap();
    assert_eq!(plain, rendered);
    assert!(rendered.layout.rings.is_empty());
    assert_eq!(rendered.outer_diameter_logical_px, 640.0);
    assert_eq!(rendered.layout.paper_radius, 313.0);
}

#[test]
fn outside_weekdays_live_in_the_64_unit_field_without_clipping_or_overlap() {
    let r = renderer(96);
    for count in [0usize, 1, 2, 12] {
        let rings: Vec<RingLayer> = (0..count)
            .map(|index| full([1u8, 8, 3, 4][index % 4], COLORS[index % COLORS.len()]))
            .collect();
        let built = overlay(rings.clone());
        for diameter in [400.0_f32, 640.0] {
            let s = diameter / 640.0;
            let options = PaperOptions::new(2, WeekdayPlacement::Outside);
            let frame = r
                .render_with_options(&snap(), diameter, &built, true, &options)
                .unwrap();
            let outer = frame.outer_diameter_logical_px;
            let expected = diameter * (768.0 + 2.0 * growth_for(&rings, 2)) / 640.0;
            assert!((outer - expected).abs() < EPS, "outside field at {count}/{diameter}");
            assert_eq!(frame.layout.weekdays, WeekdayPlacement::Outside);
            assert_eq!(frame.layout.scale, s);
            check_clean(&frame, "outside weekdays");

            let weekdays: Vec<_> = frame
                .layout
                .texts
                .iter()
                .filter(|text| matches!(text.role, TextRole::Weekday(_)))
                .collect();
            assert_eq!(weekdays.len(), 7);
            let anchor = outer / 2.0 - OUTSIDE_WEEKDAY_FIELD * s / 2.0;
            for text in &weekdays {
                // Horizontal text: wider than tall, upright bounding box.
                assert!(text.rect.width > text.rect.height, "{:?} is not horizontal: {:?}", text.role, text.rect);
                let center = Point::new(text.rect.x + text.rect.width / 2.0, text.rect.y + text.rect.height / 2.0);
                let radius = ((center.x - frame.layout.center.x).powi(2)
                    + (center.y - frame.layout.center.y).powi(2))
                .sqrt();
                assert!((radius - anchor).abs() <= 8.0, "{:?} radius {radius} vs anchor {anchor}", text.role);
                // The whole caption is outside the paper, in the transparent field.
                for corner in corner_radii(&text.rect, frame.layout.center) {
                    assert!(corner > frame.layout.paper_radius, "{:?} touches the paper", text.role);
                }
            }
            // The frame is exactly the base+stack field plus 64 on each side.
            let base_outer = diameter * (640.0 + 2.0 * growth_for(&rings, 2)) / 640.0;
            assert!((outer - base_outer - 2.0 * OUTSIDE_WEEKDAY_FIELD * s).abs() < EPS);
            // The labels are distinguishable from the inside placement.
            let inside = r
                .render_with_options(&snap(), diameter, &built, true, &PaperOptions::default())
                .unwrap();
            let inside_first = inside
                .layout
                .texts
                .iter()
                .find(|text| text.role == TextRole::Weekday(0))
                .unwrap();
            let outside_first = weekdays
                .iter()
                .find(|text| text.role == TextRole::Weekday(0))
                .unwrap();
            assert!(outside_first.rect.y < inside_first.rect.y, "outside top caption is in the outer field");
        }
    }
}

#[test]
fn pixels_show_paper_then_transparency_and_weekday_ink_in_both_variants() {
    let r = renderer(96);
    for placement in [WeekdayPlacement::Inside, WeekdayPlacement::Outside] {
        let rings = vec![full(4, COLORS[0])];
        let options = PaperOptions::new(2, placement);
        let frame = r
            .render_with_options(&snap(), 640.0, &overlay(rings), true, &options)
            .unwrap();
        let layout = &frame.layout;
        let side = frame.width_px as f32;
        let center = Point::new(side / 2.0, side / 2.0);
        // Just inside the paper edge there is opaque paper; just outside it
        // starts the transparent field.
        let inside = pixel_at(&frame, point_at(center, layout.paper_radius - 12.0, 33.0));
        assert_eq!(inside[3], 255, "{placement:?}: paper pixel");
        let mut transparent_seen = false;
        for degree in (0..360).step_by(3) {
            let px = pixel_at(&frame, point_at(center, layout.paper_radius + 2.0, degree as f32));
            if px[3] == 0 {
                transparent_seen = true;
                break;
            }
        }
        assert!(transparent_seen, "{placement:?}: transparent field immediately after the paper");

        // The red pointer tip has always carried a 12-unit halo, which may
        // poke a few pixels past the paper edge: everything else beyond the
        // paper must be transparent in the inside layout.
        let mut ink_away_from_tip = 0usize;
        let mut unexpected_beyond_paper = 0usize;
        let limit = side / 2.0;
        for y in 0..frame.height_px {
            for x in 0..frame.width_px {
                let dx = x as f32 + 0.5 - side / 2.0;
                let dy = y as f32 + 0.5 - side / 2.0;
                let radius = (dx * dx + dy * dy).sqrt();
                if radius <= layout.paper_radius + 3.0 || radius > limit {
                    continue;
                }
                let index = (y as usize * frame.width_px as usize + x as usize) * 4;
                if frame.pixels[index + 3] == 0 {
                    continue;
                }
                let tip_dx = x as f32 + 0.5 - layout.pointer.tip.x;
                let tip_dy = y as f32 + 0.5 - layout.pointer.tip.y;
                if (tip_dx * tip_dx + tip_dy * tip_dy).sqrt() <= 13.0 {
                    continue;
                }
                ink_away_from_tip += 1;
                if placement == WeekdayPlacement::Inside {
                    unexpected_beyond_paper += 1;
                }
            }
        }
        match placement {
            WeekdayPlacement::Inside => {
                assert_eq!(unexpected_beyond_paper, 0, "inside weekdays leave the field after paper transparent");
            }
            WeekdayPlacement::Outside => {
                assert!(ink_away_from_tip > 500, "outside weekdays have ink in the 64-unit field: {ink_away_from_tip}");
            }
        }
        // Each outside caption really contains ink; inside captions are inside.
        for text in layout.texts.iter().filter(|t| matches!(t.role, TextRole::Weekday(_))) {
            let mut ink = 0usize;
            let x0 = text.rect.x.floor().max(0.0) as u32;
            let y0 = text.rect.y.floor().max(0.0) as u32;
            let x1 = (text.rect.x + text.rect.width).ceil().min(side) as u32;
            let y1 = (text.rect.y + text.rect.height).ceil().min(side) as u32;
            for y in y0..y1 {
                for x in x0..x1 {
                    if frame.pixels[(y as usize * frame.width_px as usize + x as usize) * 4 + 3] > 0 {
                        ink += 1;
                    }
                }
            }
            assert!(ink > 10, "{placement:?} {:?} has no painted ink", text.role);
        }
    }
    // A gap 8 band pair really shows paper between the two rings.
    let pair = overlay(vec![full(1, COLORS[0]), full(8, COLORS[1])]);
    let frame = r
        .render_with_options(&snap(), 640.0, &pair, true, &PaperOptions::new(8, WeekdayPlacement::Inside))
        .unwrap();
    let layout = &frame.layout;
    let outer = &layout.rings[0];
    let inner = &layout.rings[1];
    let gap_mid = (outer.inner_radius + inner.outer_radius) / 2.0;
    let gap_px = pixel_at(&frame, point_at(layout.center, gap_mid, 33.0));
    assert_eq!(gap_px[3], 255, "gap shows paper, not a band: {gap_px:?}");
    assert!(
        gap_px[0] > 240 && gap_px[1] > 235 && gap_px[2] > 225,
        "gap must be paper-coloured: {gap_px:?}"
    );
    assert!(layout.band_index_at_radius(gap_mid).is_none());
}

#[test]
fn hit_testing_identifies_the_drawn_band_and_never_a_gap() {
    let rings = vec![
        full(6, [50, 130, 96]),
        full(2, [180, 83, 56]),
        full(4, [47, 108, 143]),
    ];
    let built = overlay(rings);
    let frame = renderer(96).render_with_rings(&snap(), 640.0, &built).unwrap();
    let layout = &frame.layout;
    assert_eq!(layout.rings.len(), 3);
    for (index, ring) in layout.rings.iter().enumerate() {
        assert_eq!(layout.band_index_at_radius(ring.centerline_radius), Some(index));
        assert_eq!(layout.band_at_radius(ring.centerline_radius).unwrap().color, ring.color);
        for angle in [3.0_f32, 37.0, 113.0, 189.0, 251.0, 333.0] {
            let point = point_at(layout.center, ring.centerline_radius, angle);
            assert_eq!(layout.band_index_at_point(point), Some(index), "{index} at {angle}");
            let identified = layout.band_at_point(point).unwrap();
            assert_eq!(identified.layer_index, index);
            let px = pixel_at(&frame, point);
            assert!(px[3] >= 230, "drawn band at {angle}: {px:?}");
            assert!((px[0] as i32 - ring.color[0] as i32).abs() <= 18, "{px:?}");
            assert!((px[1] as i32 - ring.color[1] as i32).abs() <= 18, "{px:?}");
            assert!((px[2] as i32 - ring.color[2] as i32).abs() <= 18, "{px:?}");
        }
    }
    for i in 0..2 {
        let outer = &layout.rings[i];
        let inner = &layout.rings[i + 1];
        let gap_mid = (
            (outer.centerline_radius - outer.thickness / 2.0)
                + (inner.centerline_radius + inner.thickness / 2.0)
        ) / 2.0;
        assert_eq!(layout.band_index_at_radius(gap_mid), None, "gap {i} must belong to no band");
        assert!(layout.band_at_point(point_at(layout.center, gap_mid, 45.0)).is_none());
    }
    assert_eq!(layout.band_index_at_radius(0.0), None);
    assert_eq!(layout.band_index_at_point(layout.center), None);
    assert_eq!(layout.band_index_at_radius(layout.paper_radius + 1.0), None);
    for layer_index in 0..3 {
        assert_eq!(layout.band_for_layer(layer_index).unwrap().layer_index, layer_index);
    }
    assert!(layout.band_for_layer(3).is_none());
    // The hit annuli are the drawn bounds, not some independent guess.
    for ring in &layout.rings {
        assert!((ring.inner_radius - (ring.centerline_radius - ring.drawn_thickness / 2.0)).abs() < EPS);
        assert!((ring.outer_radius - (ring.centerline_radius + ring.drawn_thickness / 2.0)).abs() < EPS);
        assert_eq!(layout.band_index_at_radius(ring.inner_radius + 1e-4), layout.band_index_at_radius(ring.centerline_radius));
    }
}

#[test]
fn covers_minute_is_half_open_and_layer_identity_survives_a_merge() {
    let ring = RingLayer {
        color: [20, 60, 140],
        thickness: 5,
        active_ranges: vec![(0, 60), (59, 480), (500, 600), (6960, 10080)],
    };
    let frame = renderer(96).render_with_rings(&snap(), 640.0, &overlay(vec![ring])).unwrap();
    let band = &frame.layout.rings[0];
    assert_eq!(band.active_ranges, vec![(0, 480), (500, 600), (6960, 10080)]);
    assert!(band.covers_minute(0));
    assert!(band.covers_minute(59));
    assert!(band.covers_minute(479));
    assert!(!band.covers_minute(480), "half-open at the end");
    assert!(!band.covers_minute(499));
    assert!(band.covers_minute(500));
    assert!(!band.covers_minute(600));
    assert!(band.covers_minute(6960));
    assert!(band.covers_minute(10079));
    assert_eq!(band.layer_index, 0);
}

#[test]
fn dpi_scales_the_frame_by_the_rounded_end_side_and_keeps_logical_geometry() {
    let built = overlay(vec![full(2, COLORS[0]), full(2, COLORS[1])]);
    let options = PaperOptions::new(1, WeekdayPlacement::Inside);
    // growth = 2 + 2 + 1 = 5 -> frame design 650 -> 400 * 650 / 640 = 406.25.
    let outer = 400.0 * 650.0 / 640.0;
    let low = renderer(96)
        .render_with_options(&snap(), 400.0, &built, true, &options)
        .unwrap();
    assert!((low.outer_diameter_logical_px - outer).abs() < EPS);
    assert_eq!(low.width_px, physical_side_px(outer, 96));
    assert_eq!(low.width_px, 406, "rounding happens at the very end of the physical side");
    for dpi in [120u32, 144, 192] {
        let high = renderer(dpi)
            .render_with_options(&snap(), 400.0, &built, true, &options)
            .unwrap();
        assert_eq!(high.outer_diameter_logical_px, low.outer_diameter_logical_px);
        assert_eq!(high.width_px, physical_side_px(low.outer_diameter_logical_px, dpi));
        assert_eq!(high.layout.rings, low.layout.rings);
        assert_eq!(high.layout.hour_ticks, low.layout.hour_ticks);
        assert_eq!(high.layout.pointer.angle_deg, low.layout.pointer.angle_deg);
        assert_eq!(high.layout.pointer.tip, low.layout.pointer.tip);
        assert_eq!(high.layout.pointer.segments[1], low.layout.pointer.segments[1]);
        assert_eq!(high.layout.paper_radius, low.layout.paper_radius);
        assert_eq!(high.layout.pointer_tip_radius, low.layout.pointer_tip_radius);
        assert_eq!(high.layout.center, low.layout.center);
        for ring in &high.layout.rings {
            assert!(ring.drawn_thickness * dpi as f32 / 96.0 >= 1.0 - EPS);
        }
        assert_eq!(high.pixels.len(), high.width_px as usize * high.width_px as usize * 4);
    }
}


fn distance_to_segment(point: Point, segment: &Segment) -> f32 {
    let vx = segment.end.x - segment.start.x;
    let vy = segment.end.y - segment.start.y;
    let length_squared = vx * vx + vy * vy;
    let t = if length_squared == 0.0 {
        0.0
    } else {
        (((point.x - segment.start.x) * vx + (point.y - segment.start.y) * vy) / length_squared)
            .clamp(0.0, 1.0)
    };
    let x = segment.start.x + t * vx;
    let y = segment.start.y + t * vy;
    ((point.x - x).powi(2) + (point.y - y).powi(2)).sqrt()
}

fn straight(pixel: [u8; 4]) -> [u8; 4] {
    let a = pixel[3] as u32;
    if a == 0 {
        return [0, 0, 0, 0];
    }
    [
        ((pixel[0] as u32 * 255 + a / 2) / a).min(255) as u8,
        ((pixel[1] as u32 * 255 + a / 2) / a).min(255) as u8,
        ((pixel[2] as u32 * 255 + a / 2) / a).min(255) as u8,
        pixel[3],
    ]
}

#[test]
fn paper_and_pointer_follow_every_non_empty_stack_from_the_first_unit() {
    let r = renderer(96);
    let empty = r.render(&snap(), 640.0).unwrap();
    assert_eq!(empty.layout.paper_radius, 313.0, "empty stack keeps the old paper");
    assert_eq!(empty.layout.pointer_tip_radius, 306.0, "empty stack keeps the old tip");

    // A single band: paper = 268 + t + 14 design units. It changes at every
    // thickness step, starting with t=1 (no plateau at 313/306 any more).
    let mut papers = Vec::new();
    for thickness in 1..=8u8 {
        let frame = r
            .render_with_rings(&snap(), 640.0, &overlay(vec![full(thickness, COLORS[0])]))
            .unwrap();
        let paper = 268.0 + thickness as f32 + 14.0;
        assert_eq!(frame.layout.paper_radius, paper, "t={thickness}");
        assert_eq!(frame.layout.pointer_tip_radius, paper - 7.0, "t={thickness}");
        let band = &frame.layout.rings[0];
        assert!(
            frame.layout.pointer_tip_radius - 6.2 > band.outer_radius - EPS,
            "t={thickness}: the opaque tip dot must end outside the band (tip {} dot edge {} band {})",
            frame.layout.pointer_tip_radius,
            frame.layout.pointer_tip_radius - 6.2,
            band.outer_radius
        );
        papers.push(paper);
    }
    assert!(papers.windows(2).all(|pair| pair[1] > pair[0]), "paper grows at every thickness step");
    assert_eq!(papers[0], 283.0);

    // 1, 2 and 12 bands: paper = outer band edge + 14, whatever the count.
    let twelve: Vec<RingLayer> = (0..12)
        .map(|index| full([1u8, 8, 3, 4][index % 4], COLORS[index % COLORS.len()]))
        .collect();
    let cases: Vec<(Vec<RingLayer>, u8)> = vec![
        (vec![full(1, COLORS[0])], 0),
        (vec![full(1, COLORS[0])], 8),
        (vec![full(1, COLORS[0]), full(8, COLORS[1])], 0),
        (vec![full(1, COLORS[0]), full(8, COLORS[1])], 8),
        (twelve, 2),
    ];
    for (rings, gap) in cases {
        let options = PaperOptions::new(gap, WeekdayPlacement::Inside);
        for diameter in [400.0_f32, 640.0] {
            let s = diameter / 640.0;
            let frame = r
                .render_with_options(&snap(), diameter, &overlay(rings.clone()), true, &options)
                .unwrap();
            let paper = (268.0 + growth_for(&rings, gap) + 14.0) * s;
            assert!((frame.layout.paper_radius - paper).abs() < EPS, "paper at gap {gap}, D={diameter}");
            assert!((frame.layout.pointer_tip_radius - (paper - 7.0 * s)).abs() < EPS);
            let top = frame.layout.rings.iter().max_by(|a, b| a.outer_radius.partial_cmp(&b.outer_radius).unwrap()).unwrap();
            assert!(
                frame.layout.pointer_tip_radius - 6.2 * s > top.outer_radius - EPS,
                "D={diameter} gap {gap}: opaque tip dot stays outside the outermost band"
            );
            assert!(
                frame.layout.pointer_tip_radius < frame.layout.paper_radius,
                "the tip stays inside the paper"
            );
        }
    }
}

#[test]
fn beyond_the_new_paper_only_the_pointer_glow_or_outside_days_are_painted() {
    let r = renderer(96);
    let twelve: Vec<RingLayer> = (0..12)
        .map(|index| full([1u8, 8, 3, 4][index % 4], COLORS[index % COLORS.len()]))
        .collect();
    let cases: Vec<(Vec<RingLayer>, bool)> = vec![
        (vec![], false),
        (vec![], true), // demo arc stays inside the untouched 313 paper
        (vec![full(1, COLORS[0])], false),
        (vec![full(1, COLORS[0]), full(8, COLORS[1])], false),
        (twelve, false),
    ];
    for (rings, demo) in cases {
        let snapshot = WeekSnapshot::from_weekday(4, 16, 0, demo).unwrap();
        for placement in [WeekdayPlacement::Inside, WeekdayPlacement::Outside] {
            let options = PaperOptions::new(2, placement);
            let frame = r
                .render_with_options(&snapshot, 640.0, &overlay(rings.clone()), true, &options)
                .unwrap();
            let layout = &frame.layout;
            let expected_paper = if rings.is_empty() {
                313.0
            } else {
                268.0 + growth_for(&rings, 2) + 14.0
            };
            assert_eq!(layout.paper_radius, expected_paper, "paper for {} rings, demo={demo}, {placement:?}", rings.len());
            assert!((layout.pointer_tip_radius - (layout.paper_radius - 7.0)).abs() < EPS);

            let mut unexpected = 0usize;
            let mut glow_pixels = 0usize;
            for y in 0..frame.height_px {
                for x in 0..frame.width_px {
                    let dx = x as f32 + 0.5 - layout.center.x;
                    let dy = y as f32 + 0.5 - layout.center.y;
                    let radius = (dx * dx + dy * dy).sqrt();
                    if radius <= layout.paper_radius + 3.0 {
                        continue;
                    }
                    let index = (y as usize * frame.width_px as usize + x as usize) * 4;
                    if frame.pixels[index + 3] == 0 {
                        continue;
                    }
                    let point = Point::new(x as f32 + 0.5, y as f32 + 0.5);
                    let tip_dx = point.x - layout.pointer.tip.x;
                    let tip_dy = point.y - layout.pointer.tip.y;
                    if (tip_dx * tip_dx + tip_dy * tip_dy).sqrt() <= 13.0 {
                        glow_pixels += 1;
                        continue;
                    }
                    let mut allowed = false;
                    if placement == WeekdayPlacement::Outside {
                        for text in layout.texts.iter().filter(|t| matches!(t.role, TextRole::Weekday(_))) {
                            if point.x >= text.rect.x - 6.0
                                && point.x <= text.rect.x + text.rect.width + 6.0
                                && point.y >= text.rect.y - 6.0
                                && point.y <= text.rect.y + text.rect.height + 6.0
                            {
                                allowed = true;
                                break;
                            }
                        }
                        if !allowed {
                            if let Some(underline) = &layout.current_day_underline {
                                if distance_to_segment(point, underline) <= 5.0 {
                                    allowed = true;
                                }
                            }
                        }
                    }
                    if !allowed {
                        unexpected += 1;
                    }
                }
            }
            assert_eq!(
                unexpected, 0,
                "{} rings, demo={demo}, {placement:?}: painted pixels beyond paper+3 that are neither glow nor outside days",
                rings.len()
            );
            assert!(glow_pixels > 0, "the pointer glow reaches past the paper edge for {} rings", rings.len());
        }
    }
}

#[test]
fn outside_weekdays_have_a_light_outline_and_underline_on_transparent_field() {
    let r = renderer(96);
    let built = overlay(vec![full(4, COLORS[0])]);
    let outside = r
        .render_with_options(&snap(), 640.0, &built, true, &PaperOptions::new(2, WeekdayPlacement::Outside))
        .unwrap();
    let inside = r
        .render_with_options(&snap(), 640.0, &built, true, &PaperOptions::default())
        .unwrap();
    let layout = &outside.layout;

    let mut light = 0usize;
    let mut dark = 0usize;
    for text in layout.texts.iter().filter(|t| matches!(t.role, TextRole::Weekday(_))) {
        let x0 = (text.rect.x - 2.0).floor().max(0.0) as u32;
        let y0 = (text.rect.y - 2.0).floor().max(0.0) as u32;
        let x1 = (text.rect.x + text.rect.width + 2.0).ceil().min(outside.width_px as f32) as u32;
        let y1 = (text.rect.y + text.rect.height + 2.0).ceil().min(outside.height_px as f32) as u32;
        let mut text_light = 0usize;
        for y in y0..y1 {
            for x in x0..x1 {
                let index = (y as usize * outside.width_px as usize + x as usize) * 4;
                let pixel: [u8; 4] = outside.pixels[index..index + 4].try_into().unwrap();
                if pixel[3] == 0 {
                    continue;
                }
                let c = straight(pixel);
                if c[0] > 170 && c[1] > 165 && c[2] > 150 {
                    text_light += 1;
                } else if c[0] < 90 {
                    dark += 1;
                }
            }
        }
        assert!(text_light > 20, "{:?} has no light outline: {text_light} light pixels", text.role);
        light += text_light;
    }
    assert!(light > 500, "thin light outline under all outside days: {light} light pixels; dark {dark}");
    assert!(dark > 100, "the dark letters are still drawn: {dark}");

    // The light rim is also under the current-day underline: the pixel just
    // below its red core is light, not transparent.
    let underline = layout.current_day_underline.expect("current day underline");
    let mid = Point::new((underline.start.x + underline.end.x) / 2.0, underline.start.y + 1.7);
    let px = pixel_at(&outside, mid);
    let straight_px = straight(px);
    assert!(
        px[3] > 0 && straight_px[0] > 160 && straight_px[1] > 150,
        "underline light rim: {px:?} -> {straight_px:?}"
    );
    let core = pixel_at(&outside, Point::new(mid.x, underline.start.y));
    assert!(core[0] > core[1] + 40 && core[0] > core[2] + 40, "red underline core: {core:?}");

    // Field transparency is kept: the huge majority of the field between the
    // paper and the frame stays fully transparent even with the halo.
    let mut transparent = 0usize;
    let mut field = 0usize;
    for y in 0..outside.height_px {
        for x in 0..outside.width_px {
            let dx = x as f32 + 0.5 - layout.center.x;
            let dy = y as f32 + 0.5 - layout.center.y;
            let radius = (dx * dx + dy * dy).sqrt();
            if radius <= layout.paper_radius + 3.0 {
                continue;
            }
            field += 1;
            if outside.pixels[(y as usize * outside.width_px as usize + x as usize) * 4 + 3] == 0 {
                transparent += 1;
            }
        }
    }
    assert!(transparent * 100 >= field * 80, "field transparency kept: {transparent}/{field}");

    // Inside mode drew no halo beyond the paper (already covered by the
    // boundary test): here we just prove its output still equals the default
    // call, i.e. no outline code touched it.
    let default_inside = r.render_with_rings(&snap(), 640.0, &built).unwrap();
    assert_eq!(inside, default_inside);
}

#[test]
fn writes_synthetic_paper131_acceptance_snapshots() {
    let r = renderer(LOGICAL_DPI);
    let cases: [(&str, Vec<RingLayer>, u8, WeekdayPlacement); 8] = [
        ("paper131-inside-empty.png", vec![], 2, WeekdayPlacement::Inside),
        ("paper131-inside-t1.png", vec![full(1, COLORS[0])], 2, WeekdayPlacement::Inside),
        ("paper131-inside-t1-t8-gap0.png", vec![full(1, COLORS[0]), full(8, COLORS[1])], 0, WeekdayPlacement::Inside),
        ("paper131-inside-t1-t8-gap8.png", vec![full(1, COLORS[0]), full(8, COLORS[1])], 8, WeekdayPlacement::Inside),
        ("paper131-outside-empty.png", vec![], 2, WeekdayPlacement::Outside),
        ("paper131-outside-t1.png", vec![full(1, COLORS[0])], 2, WeekdayPlacement::Outside),
        ("paper131-outside-t1-t8-gap0.png", vec![full(1, COLORS[0]), full(8, COLORS[1])], 0, WeekdayPlacement::Outside),
        ("paper131-outside-t1-t8-gap8.png", vec![full(1, COLORS[0]), full(8, COLORS[1])], 8, WeekdayPlacement::Outside),
    ];
    for (name, rings, gap, placement) in cases {
        let options = PaperOptions::new(gap, placement);
        let frame = r
            .render_with_options(&snap(), 640.0, &overlay(rings), true, &options)
            .unwrap();
        let path = write_png(&frame, name);
        assert!(path.is_file(), "missing synthetic snapshot {name}");
        assert_eq!(frame.width_px, frame.height_px);
        assert!(frame.pixels.iter().any(|&byte| byte == 0), "{name}: transparent field");
    }
    // A richer, synthetic example with several bands and a countdown caption.
    let rings: Vec<RingLayer> = (0..12)
        .map(|index| full([1u8, 8, 3, 4, 2, 6, 5, 7][index % 8], COLORS[index % COLORS.len()]))
        .collect();
    for (name, placement) in [
        ("paper131-inside-12.png", WeekdayPlacement::Inside),
        ("paper131-outside-12.png", WeekdayPlacement::Outside),
    ] {
        let built = RingOverlay {
            rings: rings.clone(),
            caption: Some(w_clock::paper::RingCaption {
                name: String::from("Рабочее время"),
                state: String::from("До конца: 60 ч 00 мин"),
            }),
        };
        let frame = r
            .render_with_options(&snap(), 640.0, &built, true, &PaperOptions::new(2, placement))
            .unwrap();
        assert!(write_png(&frame, name).is_file());
    }
    for name in [
        "paper131-inside-empty.png",
        "paper131-inside-t1.png",
        "paper131-inside-t1-t8-gap0.png",
        "paper131-inside-t1-t8-gap8.png",
        "paper131-outside-empty.png",
        "paper131-outside-t1.png",
        "paper131-outside-t1-t8-gap8.png",
        "paper131-outside-t1-t8-gap0.png",
        "paper131-inside-12.png",
        "paper131-outside-12.png",
    ] {
        assert!(
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(ACCEPTANCE_DIR).join(name).is_file(),
            "missing snapshot {name}"
        );
    }
}
