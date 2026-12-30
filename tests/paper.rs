//! V-M-PAPER: pure layout and pixel tests for the Paper week view.
//!
//! Every snapshot below is assembled as a literal `WeekSnapshot`. These tests
//! never call the M-WEEK constructors, so they stay independent of T-002.

use std::fs::{self, File};
use std::io::BufWriter;
use std::path::PathBuf;

use w_clock::paper::{
    physical_side_px, LayoutReport, Point, RenderError, RenderFrame, Renderer, Segment, TextRole,
    LOGICAL_DPI, MIN_DIAMETER_LOGICAL_PX, SYSTEM_FONT_CANDIDATES,
};
use w_clock::week::{DemoBoundary, DemoState, WeekSnapshot};

const ACCEPTANCE_DIR: &str = "target/acceptance/c-paper-clock";
const EPS: f32 = 1e-3;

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

fn demo_off() -> DemoState {
    DemoState { enabled: false, active: false, boundary: None, remaining_minutes: None }
}

/// Literal snapshot builder. All arithmetic below is local to the test and
/// never calls M-WEEK: the renderer receives an already finished snapshot.
fn snap(day_index: u8, hour: u16, minute: u16, demo_enabled: bool) -> WeekSnapshot {
    let minute_of_day = hour * 60 + minute;
    let minute_of_week = day_index as u16 * 1440 + minute_of_day;
    let angle_deg = minute_of_week as f32 * 360.0 / 10080.0;
    let day_percent = minute_of_day as f32 * 100.0 / 1440.0;
    let demo = if demo_enabled {
        let active = minute_of_week >= 6960 || minute_of_week < 480;
        let (boundary, remaining) = if active {
            let rem = if minute_of_week < 480 {
                480 - minute_of_week
            } else {
                10080 + 480 - minute_of_week
            };
            (DemoBoundary::End, rem)
        } else {
            (DemoBoundary::Start, 6960 - minute_of_week)
        };
        DemoState {
            enabled: true,
            active,
            boundary: Some(boundary),
            remaining_minutes: Some(remaining),
        }
    } else {
        demo_off()
    };
    WeekSnapshot {
        day_index,
        minute_of_week,
        minute_of_day,
        angle_deg,
        day_percent,
        demo,
    }
}

fn render(snapshot: &WeekSnapshot, diameter: f32) -> RenderFrame {
    renderer(LOGICAL_DPI)
        .render(snapshot, diameter)
        .expect("Paper frame must render for a literal snapshot")
}

fn text_of(layout: &LayoutReport, role: TextRole) -> &w_clock::paper::TextLayout {
    layout
        .texts
        .iter()
        .find(|t| t.role == role)
        .expect("expected text role is part of the layout")
}

fn acceptance_path(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(ACCEPTANCE_DIR)
        .join(name)
}

/// Premultiplied RGBA is converted to straight alpha only for the PNG file:
/// PNG viewers expect un-premultiplied samples.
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

fn check_frame_invariants(frame: &RenderFrame) {
    assert_eq!(frame.width_px, frame.height_px);
    assert_eq!(
        frame.pixels.len(),
        frame.width_px as usize * frame.height_px as usize * 4
    );
    assert!(frame.pixels.iter().any(|&v| v == 255));
    assert!(frame.pixels.iter().any(|&v| v == 0));
    // All channels are premultiplied: colour never exceeds alpha.
    for px in frame.pixels.chunks_exact(4) {
        assert!(px[0] <= px[3] && px[1] <= px[3] && px[2] <= px[3]);
    }
    // The four square corners are outside the dial and transparent.
    let w = frame.width_px;
    for (x, y) in [(0u32, 0u32), (w - 1, 0), (0, w - 1), (w - 1, w - 1)] {
        let i = ((y * w + x) * 4) as usize;
        assert_eq!(frame.pixels[i + 3], 0, "corner ({x},{y}) must be transparent");
    }
}

fn greenish_pixels(frame: &RenderFrame) -> usize {
    frame
        .pixels
        .chunks_exact(4)
        .filter(|p| p[1] as i32 - p[0] as i32 > 40 && p[1] as i32 - p[2] as i32 > 10)
        .count()
}

fn point_inside(p: Point, d: f32) -> bool {
    p.x >= 0.0 && p.y >= 0.0 && p.x <= d && p.y <= d
}

fn angle_of(point: Point, diameter: f32) -> f32 {
    let c = diameter / 2.0;
    (point.x - c).atan2(-(point.y - c)).to_degrees().rem_euclid(360.0)
}

fn radius_of(point: Point, diameter: f32) -> f32 {
    let c = diameter / 2.0;
    ((point.x - c).powi(2) + (point.y - c).powi(2)).sqrt()
}

fn check_layout_is_clean(layout: &LayoutReport, diameter: f32, context: &str) {
    for (i, t) in layout.texts.iter().enumerate() {
        assert!(t.rect.width > 0.0 && t.rect.height > 0.0, "{context}: empty text rect {i}");
        assert!(t.rect.is_inside(diameter, diameter), "{context}: clipped text {:?} {:?}", t.role, t.rect);
        for other in layout.texts.iter().skip(i + 1) {
            assert!(
                !t.rect.intersects(&other.rect),
                "{context}: text {:?} overlaps {:?}",
                t.role,
                other.role
            );
        }
        for tick in &layout.hour_ticks {
            assert!(
                !t.rect.intersects_segment(&tick.segment),
                "{context}: text {:?} collides with hour tick {}",
                t.role,
                tick.hour_index
            );
        }
        for seg in &layout.pointer.segments {
            assert!(
                !seg.intersects_rect(&t.rect),
                "{context}: pointer intersects text {:?}",
                t.role
            );
        }
    }
    for (i, tick) in layout.hour_ticks.iter().enumerate() {
        assert!(point_inside(tick.segment.start, diameter));
        assert!(point_inside(tick.segment.end, diameter));
        for other in layout.hour_ticks.iter().skip(i + 1) {
            assert!(
                !tick.segment.intersects(&other.segment),
                "{context}: hour ticks {} and {} intersect",
                tick.hour_index,
                other.hour_index
            );
        }
        for seg in &layout.pointer.segments {
            assert!(
                !seg.intersects(&tick.segment),
                "{context}: pointer intersects hour tick {}",
                tick.hour_index
            );
        }
    }
    for seg in &layout.pointer.segments {
        assert!(point_inside(seg.start, diameter));
        assert!(point_inside(seg.end, diameter));
    }
    assert!(point_inside(layout.pointer.tip, diameter));
    for arc in &layout.demo_arcs {
        assert!(arc.radius + arc.width / 2.0 < diameter / 2.0, "{context}: demo arc clipped");
        assert!(arc.start_angle_deg < arc.end_angle_deg);
    }
    if let Some(underline) = &layout.current_day_underline {
        assert!(point_inside(underline.start, diameter));
        assert!(point_inside(underline.end, diameter));
        for t in &layout.texts {
            assert!(!underline.intersects_rect(&t.rect), "{context}: underline hits text");
        }
    }
}

#[test]
fn writes_the_four_paper_acceptance_snapshots() {
    let r = renderer(LOGICAL_DPI);

    let normal = r.render(&snap(4, 16, 0, false), 640.0).unwrap();
    check_frame_invariants(&normal);
    assert_eq!(normal.width_px, 640);
    assert_eq!(normal.logical_diameter_px, 640.0);
    write_png(&normal, "normal-fri-16-00.png");

    let demo = r.render(&snap(4, 16, 0, true), 640.0).unwrap();
    check_frame_invariants(&demo);
    write_png(&demo, "demo-fri-16-00.png");

    let noon = r.render(&snap(4, 12, 0, true), 640.0).unwrap();
    check_frame_invariants(&noon);
    write_png(&noon, "demo-noon.png");

    let minimum = r.render(&snap(4, 16, 0, false), MIN_DIAMETER_LOGICAL_PX).unwrap();
    check_frame_invariants(&minimum);
    assert_eq!(minimum.width_px, 400);
    assert_eq!(minimum.logical_diameter_px, 400.0);
    write_png(&minimum, "min-400-normal.png");

    for name in [
        "normal-fri-16-00.png",
        "demo-fri-16-00.png",
        "demo-noon.png",
        "min-400-normal.png",
    ] {
        assert!(acceptance_path(name).is_file(), "missing snapshot {name}");
    }

    // The four snapshots really carry the readings named by their files.
    assert_eq!(text_of(&normal.layout, TextRole::CenterTime).text, "16:00");
    assert_eq!(text_of(&normal.layout, TextRole::CenterDay).text, "ПТ");
    assert!(text_of(&normal.layout, TextRole::DayPercent).text.contains("66,7%"));
    assert!(!normal.layout.texts.iter().any(|t| matches!(t.role, TextRole::DemoState | TextRole::DemoCountdown)));
    assert_eq!(text_of(&demo.layout, TextRole::CenterTime).text, "16:00");
    assert_eq!(text_of(&noon.layout, TextRole::CenterTime).text, "12:00");
    assert!(text_of(&noon.layout, TextRole::DayPercent).text.contains("50,0%"));
    assert!((noon.layout.pointer.angle_deg - 6480.0 * 360.0 / 10080.0).abs() < EPS);
    assert_eq!(text_of(&minimum.layout, TextRole::CenterTime).text, "16:00");
}

#[test]
fn hour_ticks_are_exactly_168_clockwise_positions() {
    let frame = render(&snap(4, 16, 0, false), 640.0);
    let ticks = &frame.layout.hour_ticks;
    assert_eq!(ticks.len(), 168);
    assert_eq!(ticks.iter().filter(|t| t.day_boundary).count(), 7);
    for (i, tick) in ticks.iter().enumerate() {
        assert_eq!(tick.hour_index, i as u16);
        let expected = i as f32 * 360.0 / 168.0;
        assert!((tick.angle_deg - expected).abs() < EPS);
        assert_eq!(tick.day_boundary, i % 24 == 0);
        assert!(tick.segment.start != tick.segment.end);
        assert!((angle_of(tick.segment.start, 640.0) - expected).abs() < 0.05);
        assert!((angle_of(tick.segment.end, 640.0) - expected).abs() < 0.05);
        assert!(radius_of(tick.segment.end, 640.0) > radius_of(tick.segment.start, 640.0));
        // Monday 00:00 is at the top and the order is clockwise.
        if i == 0 {
            assert!((tick.segment.end.x - 320.0).abs() < EPS);
            assert!(tick.segment.end.y < 320.0);
        }
    }
    let mut angles: Vec<f32> = ticks.iter().map(|t| t.angle_deg).collect();
    angles.sort_by(|a, b| a.partial_cmp(b).unwrap());
    angles.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    assert_eq!(angles.len(), 168);
}

#[test]
fn demo_off_has_no_demo_arcs_texts_or_green_ring() {
    let frame = render(&snap(4, 16, 0, false), 640.0);
    let layout = &frame.layout;
    assert!(layout.demo_arcs.is_empty());
    assert_eq!(layout.texts.len(), 10);
    assert!(!layout
        .texts
        .iter()
        .any(|t| matches!(t.role, TextRole::DemoState | TextRole::DemoCountdown)));
    assert_eq!(
        layout.texts.iter().filter(|t| matches!(t.role, TextRole::Weekday(_))).count(),
        7
    );
    assert_eq!(greenish_pixels(&frame), 0, "no green demo ring or demo text without --demo");
}

#[test]
fn demo_on_adds_arcs_state_and_countdown_only_with_flag() {
    let frame = render(&snap(4, 16, 0, true), 640.0);
    let layout = &frame.layout;
    assert_eq!(layout.texts.len(), 12);
    assert_eq!(layout.demo_arcs.len(), 2);
    let total: f32 = layout
        .demo_arcs
        .iter()
        .map(|a| a.end_angle_deg - a.start_angle_deg)
        .sum();
    assert!((total - 60.0 * 360.0 / 168.0).abs() < 0.01, "demo ring covers 60 hours");
    let first = layout.demo_arcs[0];
    assert!((first.start_angle_deg - 6960.0 * 360.0 / 10080.0).abs() < 0.01);
    assert!((first.end_angle_deg - 360.0).abs() < 0.01);
    let second = layout.demo_arcs[1];
    assert!(second.start_angle_deg.abs() < 0.01);
    assert!((second.end_angle_deg - 480.0 * 360.0 / 10080.0).abs() < 0.01);
    assert!((first.radius - 291.0).abs() < 0.01);
    assert!((first.width - 15.0).abs() < 0.01);

    let state = text_of(layout, TextRole::DemoState);
    assert!(state.text.contains("вне интервала"), "got {:?}", state.text);
    let countdown = text_of(layout, TextRole::DemoCountdown);
    assert!(countdown.text.contains("До начала"), "got {:?}", countdown.text);
    assert!(countdown.text.contains("4 ч 00 мин"), "got {:?}", countdown.text);
    assert!(greenish_pixels(&frame) > 0, "demo ring must be painted with --demo");
    // The demo ring exists because the flag is on; switching it off removes it.
    assert!(render(&snap(4, 16, 0, false), 640.0).layout.demo_arcs.is_empty());
}

#[test]
fn demo_boundaries_and_state_come_from_the_literal_snapshot() {
    let at = |day, hour, minute| snap(day, hour, minute, true);

    let before = render(&at(4, 19, 59), 640.0);
    let state = text_of(&before.layout, TextRole::DemoState);
    assert!(state.text.contains("вне интервала"));
    let cd = text_of(&before.layout, TextRole::DemoCountdown);
    assert!(cd.text.contains("До начала") && cd.text.contains("0 ч 01 мин"), "got {:?}", cd.text);

    let start = render(&at(4, 20, 0), 640.0);
    assert!(text_of(&start.layout, TextRole::DemoState).text.contains("в интервале"));
    let cd = text_of(&start.layout, TextRole::DemoCountdown);
    assert!(cd.text.contains("До конца") && cd.text.contains("60 ч 00 мин"), "got {:?}", cd.text);

    let monday = render(&at(0, 7, 59), 640.0);
    assert!(text_of(&monday.layout, TextRole::DemoState).text.contains("в интервале"));
    let cd = text_of(&monday.layout, TextRole::DemoCountdown);
    assert!(cd.text.contains("До конца") && cd.text.contains("0 ч 01 мин"), "got {:?}", cd.text);

    let end = render(&at(0, 8, 0), 640.0);
    assert!(text_of(&end.layout, TextRole::DemoState).text.contains("вне интервала"));
    let cd = text_of(&end.layout, TextRole::DemoCountdown);
    assert!(cd.text.contains("До начала") && cd.text.contains("108 ч 00 мин"), "got {:?}", cd.text);
}

#[test]
fn pointer_gap_keeps_the_noon_pointer_off_text_and_ticks() {
    let diameter = 640.0_f32;
    let frame = render(&snap(4, 12, 0, true), diameter);
    let layout = &frame.layout;
    assert!((layout.pointer.angle_deg - 6480.0 * 360.0 / 10080.0).abs() < EPS);
    assert!(layout.pointer.segments.len() >= 2, "the pointer must be split by the label gap");
    for seg in &layout.pointer.segments {
        for t in &layout.texts {
            assert!(!seg.intersects_rect(&t.rect), "pointer crosses {:?}", t.role);
        }
        for tick in &layout.hour_ticks {
            assert!(!seg.intersects(&tick.segment));
        }
    }
    // Without the gap this centre-to-tip ray would cross the central day caption.
    let full_ray = Segment::new(Point::new(diameter / 2.0, diameter / 2.0), layout.pointer.tip);
    let noon_caption = text_of(layout, TextRole::Weekday(4));
    assert!(full_ray.intersects_rect(&noon_caption.rect));
    assert_eq!(noon_caption.text, "ПТ");
    assert_eq!(text_of(layout, TextRole::CenterDay).text, "ПТ");
    // the gap really has pointer on both sides of it
    assert!(radius_of(layout.pointer.segments[0].end, diameter) < 200.0);
    assert!(radius_of(layout.pointer.segments[1].start, diameter) > 230.0);
    check_layout_is_clean(layout, diameter, "demo noon");
}

#[test]
fn pointer_never_touches_text_or_ticks_for_every_hour_position() {
    let r = renderer(LOGICAL_DPI);
    for day in 0..7u8 {
        for hour in 0..24u16 {
            for demo_enabled in [false, true] {
                let frame = r
                    .render(&snap(day, hour, 0, demo_enabled), MIN_DIAMETER_LOGICAL_PX)
                    .unwrap();
                check_layout_is_clean(
                    &frame.layout,
                    MIN_DIAMETER_LOGICAL_PX,
                    "400 logical px at an hour position",
                );
            }
        }
    }
}

#[test]
fn layout_at_400_has_room_for_readable_time_and_days() {
    let d = MIN_DIAMETER_LOGICAL_PX;
    for snapshot in [
        snap(4, 16, 0, false),
        snap(4, 16, 0, true),
        snap(4, 12, 0, true),
        snap(6, 23, 59, true),
        snap(0, 0, 0, true),
    ] {
        let frame = render(&snapshot, d);
        check_layout_is_clean(&frame.layout, d, "400 logical px");
        let layout = &frame.layout;
        let time = text_of(layout, TextRole::CenterTime);
        assert!(time.rect.height >= 18.0, "time at 400px must stay readable: {:?}", time.rect);
        assert!(time.rect.width >= 60.0);
        for i in 0..7u8 {
            let day_caption = text_of(layout, TextRole::Weekday(i));
            assert!(day_caption.rect.height >= 11.5, "weekday at 400px must stay readable");
            assert!(day_caption.rect.width >= 18.0);
        }
        let percent = text_of(layout, TextRole::DayPercent);
        assert!(percent.rect.height >= 9.0);
    }
}

#[test]
fn weekend_and_current_day_have_non_colour_markers() {
    let frame = render(&snap(4, 16, 0, false), 640.0);
    let layout = &frame.layout;
    let underline = layout.current_day_underline.expect("current day is always underlined");
    let caption = text_of(layout, TextRole::Weekday(4));
    assert!((underline.start.y - underline.end.y).abs() < EPS, "underline is horizontal");
    assert!(underline.start.y >= caption.rect.bottom());
    assert!(underline.start.y - caption.rect.bottom() <= 6.0);
    assert!(underline.start.x >= caption.rect.x && underline.end.x <= caption.rect.right());

    assert!(!layout.weekend_hatch.is_empty(), "weekend has a hatch, not only a colour");
    for seg in &layout.weekend_hatch {
        let mid = Point::new((seg.start.x + seg.end.x) / 2.0, (seg.start.y + seg.end.y) / 2.0);
        let angle = angle_of(mid, 640.0);
        assert!(angle >= 120.0 * 360.0 / 168.0 - 1.0, "hatch only inside the weekend band");
        assert!(radius_of(mid, 640.0) > 164.0 && radius_of(mid, 640.0) < 256.0);
    }

    // Saturday: current day is a weekend day, and both independent marks exist.
    let sat = render(&snap(5, 12, 0, false), 640.0);
    assert!(sat.layout.current_day_underline.is_some());
    assert!(!sat.layout.weekend_hatch.is_empty());
    let sat_caption = text_of(&sat.layout, TextRole::Weekday(5));
    assert!((sat.layout.current_day_underline.unwrap().start.y) > sat_caption.rect.bottom());
    check_layout_is_clean(&sat.layout, 640.0, "Saturday");
}

#[test]
fn physical_size_follows_dpi_while_layout_stays_logical() {
    let a = renderer(LOGICAL_DPI).render(&snap(4, 16, 0, true), 400.0).unwrap();
    let b = renderer(144).render(&snap(4, 16, 0, true), 400.0).unwrap();
    assert_eq!(a.width_px, 400);
    assert_eq!(b.width_px, 600);
    assert_eq!(b.height_px, 600);
    assert_eq!(b.logical_diameter_px, 400.0);
    assert_eq!(b.dpi, 144);
    // Layout stays in logical pixels: ink boxes differ only by raster rounding.
    assert_eq!(a.layout.texts.len(), b.layout.texts.len());
    for (ta, tb) in a.layout.texts.iter().zip(b.layout.texts.iter()) {
        assert_eq!(ta.role, tb.role);
        assert_eq!(ta.text, tb.text);
        assert!((ta.rect.x - tb.rect.x).abs() <= 2.0);
        assert!((ta.rect.y - tb.rect.y).abs() <= 2.0);
        assert!((ta.rect.width - tb.rect.width).abs() <= 2.0);
        assert!((ta.rect.height - tb.rect.height).abs() <= 2.0);
    }
    assert_eq!(a.layout.hour_ticks, b.layout.hour_ticks);
    assert_eq!(a.layout.demo_arcs, b.layout.demo_arcs);
    assert!((a.layout.pointer.angle_deg - b.layout.pointer.angle_deg).abs() < EPS);
    assert!((a.layout.pointer.tip.x - b.layout.pointer.tip.x).abs() < EPS);
    assert!((a.layout.pointer.tip.y - b.layout.pointer.tip.y).abs() < EPS);
    assert_eq!(a.layout.pointer.segments[1], b.layout.pointer.segments[1]);
    assert_eq!(physical_side_px(640.0, 96), 640);
    assert_eq!(physical_side_px(640.0, 144), 960);
    assert_eq!(physical_side_px(0.0, 96), 0);
    assert_eq!(physical_side_px(640.0, 0), 0);
}

#[test]
fn invalid_inputs_are_rejected_without_panics() {
    assert!(matches!(Renderer::new(Vec::new(), 96), Err(RenderError::InvalidFont(_))));
    assert!(matches!(Renderer::new(font_bytes(), 0), Err(RenderError::InvalidDpi(0))));
    let r = renderer(LOGICAL_DPI);
    assert!(matches!(
        r.render(&snap(4, 16, 0, false), 399.9),
        Err(RenderError::InvalidDiameter(_))
    ));
    assert!(matches!(
        r.render(&snap(4, 16, 0, false), f32::NAN),
        Err(RenderError::InvalidDiameter(_))
    ));
    let mut bad = snap(4, 16, 0, false);
    bad.day_index = 7;
    assert!(matches!(
        r.render(&bad, 640.0),
        Err(RenderError::LayoutOverflow(_))
    ));
    assert_eq!(MIN_DIAMETER_LOGICAL_PX, 400.0);
}
