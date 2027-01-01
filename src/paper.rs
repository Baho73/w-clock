//! M-PAPER — pure renderer for the Paper week view.
//!
//! The renderer receives a finished `WeekSnapshot`, a logical diameter and an
//! optional `RingOverlay` (visible rings top-first as plain colour, thickness
//! and active week-minute ranges, plus one optional centre caption). Every
//! visible non-empty ring is an inner band packed outward from the fixed
//! radius 268 with one configured gap between neighbours; the frame side is
//! `640 + 2 * (sum of thicknesses + (N - 1) * gap)` design units (plus 64 per
//! side when the weekday captions are outside) scaled once by diameter/640.
//! The paper ends shortly behind the stack and everything further is
//! transparent. An empty stack keeps the original 313 paper radius and 306
//! pointer tip; any non-empty stack puts the paper 14 design units behind its
//! outermost band and the tip 7 units inside the paper edge, so both follow
//! the stack from the first ring.
//! `PaperOptions` sets gap 0..=8 (default 2) and inside/outside weekdays;
//! outside captions and their underline get a thin light halo so dark letters
//! stay readable on a black desktop. `LayoutReport::band_at_point` (and its
//! siblings) is the same geometry for hit identification. The red elapsed-week
//! arc can be toggled independently. The renderer never reads
//! the clock, OS, window or font files: the caller reads a system font with
//! Cyrillic coverage and passes its bytes to `Renderer::new`. Output pixels
//! are premultiplied sRGB RGBA8 (top-down, tightly packed). Converting RGBA
//! to the BGRA DIB layout is the Windows shell's job.

// START_MODULE_CONTRACT
//   PURPOSE: Rasterize a WeekSnapshot into the Paper skin, with optional visible rings and countdown caption, and report a measured layout for collision checks.
//   SCOPE: Pure rendering from snapshot, logical diameter, DPI, caller-supplied font bytes and plain ring ranges; no OS, window, clock or font discovery.
//   DEPENDS: M-WEEK
//   LINKS: M-PAPER, V-M-PAPER, M-WEEK, M-WINDOW, M-SCHEDULE
// END_MODULE_CONTRACT
//
// START_MODULE_MAP
//   Renderer - reusable Paper renderer created from caller-loaded font bytes and physical DPI.
//   RenderFrame - square physical premultiplied RGBA buffer plus the logical layout report.
//   LayoutReport - text rectangles, 168 hour ticks, pointer strokes, optional demo arcs and ring slots.
//   TextRole - semantic role of a measured text item.
//   TextLayout - text content and its bounding rectangle in logical pixels.
//   HourTick - one of exactly 168 hour positions.
//   PointerLayout - red pointer strokes and its tip.
//   DemoArc - demo-interval ring arc.
//   RingLayer - one visible ring: sRGB colour, thickness 1..=16 at D=640 and half-open week-minute ranges.
//   RingCaption - optional centre name and countdown state line of the selected ring.
//   RingOverlay - visible rings top (outermost) first plus the optional countdown caption.
//   RingLayout - measured ring band: layer_index, colour, thickness, drawn width, centreline/inner/outer radius and merged ranges.
//   PaperOptions - shared view parameters: ring gap 0..=8 (default 2) and WeekdayPlacement (default Inside).
//   WeekdayPlacement - weekday captions inside the tick band or in the 64-unit outside field.
//   FrameGeometry helpers on LayoutReport - band_at_point, band_at_radius, band_for_layer, band_index_at_*: the same measured geometry used to draw.
//   Point, Rect, Segment - logical-pixel geometry with collision helpers.
//   physical_side_px - physical pixel side for a logical diameter at a DPI.
//   Renderer::render_with_rings - render with plain visible rings and default options (gap 2, weekdays inside).
//   Renderer::render_with_options - render with explicit PaperOptions (gap and weekdays).
//   Renderer::render_with_rings_and_week_arc - same, with an explicit toggle for the red elapsed-week arc.
//   RING_GAP_MIN, RING_GAP_MAX, RING_GAP_DEFAULT, RING_START_DESIGN, OUTSIDE_WEEKDAY_FIELD.
//   MIN_DIAMETER_LOGICAL_PX, LOGICAL_DPI, SYSTEM_FONT_CANDIDATES.
// END_MODULE_MAP

use std::fmt;

use fontdue::{Font, FontSettings};
use tiny_skia::{
    FillRule, IntSize, LineCap, LineJoin, Paint, Path, PathBuilder, Pixmap, Stroke, Transform,
};

use crate::week::{DemoBoundary, WeekSnapshot, MINUTES_PER_WEEK};

/// Windows logical DPI: one logical pixel is 1/96 inch.
pub const LOGICAL_DPI: u32 = 96;
/// Smallest permitted window/dial diameter in logical pixels.
pub const MIN_DIAMETER_LOGICAL_PX: f32 = 400.0;

/// System font files that cover Cyrillic, in preference order. This module
/// never opens them: the Windows shell and the test harness read the bytes of
/// the first existing file and pass them to `Renderer::new`. No font is
/// embedded in the executable.
pub const SYSTEM_FONT_CANDIDATES: &[&str] = &[
    r"C:\Windows\Fonts\georgia.ttf",
    r"C:\Windows\Fonts\segoeui.ttf",
    r"C:\Windows\Fonts\times.ttf",
];

/// A point in a logical-pixel square whose origin is its top-left corner.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    // START_CONTRACT: Point::new
    //   PURPOSE: Construct a logical-pixel point.
    //   INPUTS: { x: f32; y: f32 - top-left origin }
    //   OUTPUTS: { Point }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Point::new
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    // START_CONTRACT: Point::from_polar
    //   PURPOSE: Convert radius and clockwise-from-top angle to a logical-pixel point.
    //   INPUTS: { center: Point; radius: f32; angle_deg: f32 - clockwise from screen-up }
    //   OUTPUTS: { Point - center + (r*sin(a), -r*cos(a)) }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Point::from_polar
    /// Point at `radius` from `center`; `angle_deg` is clockwise from screen-up.
    pub fn from_polar(center: Point, radius: f32, angle_deg: f32) -> Self {
        let angle = angle_deg.to_radians();
        Self {
            x: center.x + radius * angle.sin(),
            y: center.y - radius * angle.cos(),
        }
    }
}

/// Axis-aligned rectangle in logical pixels (`x`,`y` is its top-left corner).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub width: f32,
    pub height: f32,
}

impl Rect {
    // START_CONTRACT: Rect::new
    //   PURPOSE: Construct a logical-pixel rectangle from its top-left corner and size.
    //   INPUTS: { x: f32; y: f32; width: f32; height: f32 }
    //   OUTPUTS: { Rect }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Rect::new
    pub const fn new(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self { x, y, width, height }
    }

    // START_CONTRACT: Rect::right
    //   PURPOSE: Return the exclusive right edge x.
    //   INPUTS: { self: &Rect }
    //   OUTPUTS: { f32 - x + width }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Rect::right
    pub fn right(&self) -> f32 {
        self.x + self.width
    }

    // START_CONTRACT: Rect::bottom
    //   PURPOSE: Return the exclusive bottom edge y.
    //   INPUTS: { self: &Rect }
    //   OUTPUTS: { f32 - y + height }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Rect::bottom
    pub fn bottom(&self) -> f32 {
        self.y + self.height
    }

    // START_CONTRACT: Rect::contains
    //   PURPOSE: Test whether a point lies in this rectangle (edges included).
    //   INPUTS: { self: &Rect; point: Point }
    //   OUTPUTS: { bool }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Rect::contains
    pub fn contains(&self, point: Point) -> bool {
        point.x >= self.x && point.x <= self.right() && point.y >= self.y && point.y <= self.bottom()
    }

    // START_CONTRACT: Rect::intersects
    //   PURPOSE: Test whether two text/geometry rectangles overlap by area.
    //   INPUTS: { self: &Rect; other: &Rect }
    //   OUTPUTS: { bool - true when interiors overlap; touching edges do not count }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Rect::intersects
    /// True when interiors overlap. Touching edges are not an overlap.
    pub fn intersects(&self, other: &Rect) -> bool {
        self.x < other.right()
            && other.x < self.right()
            && self.y < other.bottom()
            && other.y < self.bottom()
    }

    // START_CONTRACT: Rect::is_inside
    //   PURPOSE: Test that the whole rectangle is inside a frame without clipping.
    //   INPUTS: { self: &Rect; width: f32; height: f32 - square frame side in the same units }
    //   OUTPUTS: { bool - all four edges lie in [0,width] x [0,height] }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Rect::is_inside
    /// True when the whole rectangle lies inside a `width` x `height` square.
    pub fn is_inside(&self, width: f32, height: f32) -> bool {
        self.x >= 0.0 && self.y >= 0.0 && self.right() <= width && self.bottom() <= height
    }

    // START_CONTRACT: Rect::intersects_segment
    //   PURPOSE: Test whether a segment touches or crosses this rectangle (Liang-Barsky).
    //   INPUTS: { self: &Rect; segment: &Segment }
    //   OUTPUTS: { bool - true also when a segment endpoint or edge lies on the boundary }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Rect::intersects_segment
    /// True when any part of `segment` touches this rectangle (boundary included).
    pub fn intersects_segment(&self, segment: &Segment) -> bool {
        let (x0, y0) = (segment.start.x, segment.start.y);
        let dx = segment.end.x - x0;
        let dy = segment.end.y - y0;
        let mut enter = 0.0_f32;
        let mut exit = 1.0_f32;
        for (p, q) in [
            (-dx, x0 - self.x),
            (dx, self.right() - x0),
            (-dy, y0 - self.y),
            (dy, self.bottom() - y0),
        ] {
            if p == 0.0 {
                if q < 0.0 {
                    return false;
                }
            } else {
                let t = q / p;
                if p < 0.0 {
                    if t > exit {
                        return false;
                    }
                    if t > enter {
                        enter = t;
                    }
                } else {
                    if t < enter {
                        return false;
                    }
                    if t < exit {
                        exit = t;
                    }
                }
            }
        }
        enter <= exit
    }
}

/// Straight segment in logical pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Segment {
    pub start: Point,
    pub end: Point,
}

impl Segment {
    // START_CONTRACT: Segment::new
    //   PURPOSE: Construct a straight logical-pixel segment.
    //   INPUTS: { start: Point; end: Point }
    //   OUTPUTS: { Segment }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Segment::new
    pub const fn new(start: Point, end: Point) -> Self {
        Self { start, end }
    }

    // START_CONTRACT: Segment::intersects_rect
    //   PURPOSE: Test whether this segment touches a rectangle.
    //   INPUTS: { self: &Segment; rect: &Rect }
    //   OUTPUTS: { bool }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Segment::intersects_rect
    pub fn intersects_rect(&self, rect: &Rect) -> bool {
        rect.intersects_segment(self)
    }

    // START_CONTRACT: Segment::intersects
    //   PURPOSE: Test whether two segments cross or touch (endpoints included).
    //   INPUTS: { self: &Segment; other: &Segment }
    //   OUTPUTS: { bool }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Segment::intersects
    pub fn intersects(&self, other: &Segment) -> bool {
        fn cross(a: Point, b: Point, c: Point) -> f32 {
            (b.x - a.x) * (c.y - a.y) - (b.y - a.y) * (c.x - a.x)
        }
        fn on_segment(a: Point, b: Point, p: Point) -> bool {
            p.x >= a.x.min(b.x)
                && p.x <= a.x.max(b.x)
                && p.y >= a.y.min(b.y)
                && p.y <= a.y.max(b.y)
        }

        let (p1, q1, p2, q2) = (self.start, self.end, other.start, other.end);
        let o1 = cross(p1, q1, p2);
        let o2 = cross(p1, q1, q2);
        let o3 = cross(p2, q2, p1);
        let o4 = cross(p2, q2, q1);
        if ((o1 > 0.0 && o2 < 0.0) || (o1 < 0.0 && o2 > 0.0))
            && ((o3 > 0.0 && o4 < 0.0) || (o3 < 0.0 && o4 > 0.0))
        {
            return true;
        }
        (o1 == 0.0 && on_segment(p1, q1, p2))
            || (o2 == 0.0 && on_segment(p1, q1, q2))
            || (o3 == 0.0 && on_segment(p2, q2, p1))
            || (o4 == 0.0 && on_segment(p2, q2, q1))
    }
}

/// Semantic role of a layout text item. `Weekday(0)` is Monday through
/// `Weekday(6)` Sunday. Demo roles must not be present when demo is disabled.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TextRole {
    /// One of the seven weekday captions around the dial, 0=Mon..6=Sun.
    Weekday(u8),
    /// Central current-day caption (for example "ПТ").
    CenterDay,
    /// Central HH:MM reading.
    CenterTime,
    /// Central "Прошло X,X% суток" reading.
    DayPercent,
    /// Demo text status (whether the interval is active).
    DemoState,
    /// Demo text countdown to the nearest boundary.
    DemoCountdown,
    /// Countdown ring name in the centre (upper-case, safely shortened).
    RingName,
    /// Countdown ring state line in the centre (for example "До конца: 63 ч 00 мин").
    RingCountdown,
}

/// Text content and its non-clipped bounding box in logical pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct TextLayout {
    pub role: TextRole,
    pub text: String,
    /// Bounding rectangle of the drawn glyphs, top-left origin, logical px.
    pub rect: Rect,
}

/// One of exactly 168 hour positions, clockwise from Monday 00:00.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HourTick {
    /// 0 = Monday 00:00, ..., 167 = Sunday 23:00. Angle = hour_index * 360 / 168.
    pub hour_index: u16,
    /// Clockwise from the top, degrees.
    pub angle_deg: f32,
    /// Radial tick stroke, logical pixels.
    pub segment: Segment,
    /// True when this is the first hour of a day (hour_index % 24 == 0).
    pub day_boundary: bool,
}

/// Red pointer strokes. Text-zone gaps are deliberate: segments must not
/// intersect any `TextLayout::rect`. `angle_deg` matches snapshot.angle_deg.
#[derive(Debug, Clone, PartialEq)]
pub struct PointerLayout {
    pub angle_deg: f32,
    /// Straight pointer strokes in logical pixels (two or more due to gaps).
    pub segments: Vec<Segment>,
    /// Centre of the outer pointer tip (logical px).
    pub tip: Point,
}

/// One arc of the demo interval's outer ring, in logical pixels. Angles are
/// clockwise from the top and do not wrap (start_angle_deg < end_angle_deg).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DemoArc {
    /// Centreline radius.
    pub radius: f32,
    pub start_angle_deg: f32,
    pub end_angle_deg: f32,
    /// Stroke width.
    pub width: f32,
}

/// One visible schedule ring as plain renderer input. Colours are sRGB;
/// thickness is 1..=16 in logical pixels at base diameter 640 and scales with
/// the base diameter. Ranges are half-open week-minute pairs `(start, end)` in
/// `0..=10080`, clockwise from Monday 00:00; a range that wraps the week seam
/// is split by the caller. These are the plain week-minute pairs produced by
/// the M-SCHEDULE projection; the renderer has no code dependency on it.
/// `RingOverlay::rings` is ordered top-first, so index 0 is the outermost ring.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingLayer {
    pub color: [u8; 3],
    pub thickness: u8,
    pub active_ranges: Vec<(u16, u16)>,
}

/// Optional centre caption for the one ring selected for the countdown.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RingCaption {
    /// Schedule name. The renderer replaces control characters with spaces,
    /// upper-cases and shortens it before any font measurement.
    pub name: String,
    /// Ready state line, for example "До конца: 63 ч 00 мин".
    pub state: String,
}

/// Renderer input for visible rings. It is plain data and deliberately does
/// not depend on the schedule/projection module. `rings` contains only the
/// visible rings in list order, top (outermost) first. `caption` is present
/// for exactly one visible countdown ring, or None when no countdown is
/// selected. With no rings and no caption the renderer is the original dial.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RingOverlay {
    pub rings: Vec<RingLayer>,
    pub caption: Option<RingCaption>,
}

/// Where the seven weekday captions are drawn. The default is the original
/// Paper layout: inside the hour scale.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WeekdayPlacement {
    /// Original layout: captions inside the tick band at radius 199.
    Inside,
    /// Captions in the dedicated transparent field around the stack.
    Outside,
}

impl Default for WeekdayPlacement {
    fn default() -> Self {
        Self::Inside
    }
}

/// Inclusive limits and default of the common ring gap, in design units at
/// diameter 640. The gap is only inserted between two non-empty visible
/// neighbours.
pub const RING_GAP_MIN: u8 = 0;
pub const RING_GAP_MAX: u8 = 8;
pub const RING_GAP_DEFAULT: u8 = 2;

/// Fixed innermost edge of the shared ring stack in design units. Changing
/// the gap never moves this start.
pub const RING_START_DESIGN: f32 = 268.0;

/// Fixed transparent field around the stack used by `WeekdayPlacement::Outside`:
/// 64 design units on each side of the complete frame.
pub const OUTSIDE_WEEKDAY_FIELD: f32 = 64.0;

/// View settings shared by every ring source. They are parameters, not saved
/// state: the default is gap 2 and weekdays inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PaperOptions {
    /// 0..=8 design units between adjacent non-empty visible rings.
    pub gap: u8,
    /// Where the seven weekday captions live.
    pub weekdays: WeekdayPlacement,
}

impl Default for PaperOptions {
    fn default() -> Self {
        Self { gap: RING_GAP_DEFAULT, weekdays: WeekdayPlacement::Inside }
    }
}

impl PaperOptions {
    pub const fn new(gap: u8, weekdays: WeekdayPlacement) -> Self {
        Self { gap, weekdays }
    }
}

/// Measured geometry of one visible, non-empty ring in logical pixels
/// relative to the frame centre. Top (outermost) first, as in `RingOverlay`.
#[derive(Debug, Clone, PartialEq)]
pub struct RingLayout {
    /// Index of the source layer in `RingOverlay::rings`. Empty layers take no
    /// space, so this index can skip entries; it is the identity T-006 maps
    /// back to its own per-layer instance list.
    pub layer_index: usize,
    pub color: [u8; 3],
    /// Requested logical thickness: `thickness * base_diameter / 640`.
    pub thickness: f32,
    /// Effective logical stroke width after the one-physical-pixel floor.
    pub drawn_thickness: f32,
    /// Centreline radius from the dial centre in logical pixels.
    pub centerline_radius: f32,
    /// Inner edge of the drawn band: centreline minus half the drawn thickness.
    pub inner_radius: f32,
    /// Outer edge of the drawn band: centreline plus half the drawn thickness.
    pub outer_radius: f32,
    /// Sorted, merged half-open active ranges in week minutes.
    pub active_ranges: Vec<(u16, u16)>,
}

impl RingLayout {
    /// Whether the merged half-open active ranges cover `minute` (0..10080).
    pub fn covers_minute(&self, minute: u16) -> bool {
        self.active_ranges.iter().any(|&(start, end)| start <= minute && minute < end)
    }
}

/// Measured layout of one frame, all coordinates in logical pixels.
#[derive(Debug, Clone, PartialEq)]
pub struct LayoutReport {
    /// Seven weekday captions and the central readings; the two demo texts
    /// only with demo enabled, and the two ring caption texts only when a
    /// caption was supplied.
    pub texts: Vec<TextLayout>,
    /// Exactly 168 hour ticks, hour_index 0..=167 in clockwise order.
    pub hour_ticks: Vec<HourTick>,
    /// Red pointer, split around text zones.
    pub pointer: PointerLayout,
    /// Empty when `snapshot.demo.enabled == false` (no arcs and no empty ring).
    pub demo_arcs: Vec<DemoArc>,
    /// Visible schedule rings, top (outermost) first. Empty without rings.
    pub rings: Vec<RingLayout>,
    /// Frame centre in logical frame coordinates.
    pub center: Point,
    /// Scale of every design value: `base_diameter / 640`.
    pub scale: f32,
    /// Gap actually used in this frame (0..=8 design units).
    pub gap: u8,
    /// Where the weekday captions were placed for this frame.
    pub weekdays: WeekdayPlacement,
    /// Radius of the white paper disc in logical pixels.
    pub paper_radius: f32,
    /// Distance from the centre to the pointer tip in logical pixels.
    pub pointer_tip_radius: f32,
    /// Non-colour emphasis of the current day: an underline below its caption.
    pub current_day_underline: Option<Segment>,
    /// Non-colour emphasis of the weekend: light hatch strokes inside the
    /// Saturday/Sunday band (empty only if the band could not be drawn).
    pub weekend_hatch: Vec<Segment>,
}

impl LayoutReport {
    /// Identify the drawn ring band at a radius from the frame centre, in
    /// logical pixels. A radius in a gap belongs to no band. When the
    /// one-physical-pixel floor makes two drawn bands overlap, the band with
    /// the nearer centreline wins; an exact tie keeps the outer one.
    pub fn band_index_at_radius(&self, radius: f32) -> Option<usize> {
        let mut best: Option<(usize, f32)> = None;
        for (index, ring) in self.rings.iter().enumerate() {
            if !(radius >= ring.inner_radius && radius <= ring.outer_radius) {
                continue;
            }
            let distance = (radius - ring.centerline_radius).abs();
            match best {
                Some((_, best_distance)) if distance >= best_distance => {}
                _ => best = Some((index, distance)),
            }
        }
        best.map(|(index, _)| index)
    }

    /// Same identification by a logical point in frame coordinates.
    pub fn band_index_at_point(&self, point: Point) -> Option<usize> {
        let dx = point.x - self.center.x;
        let dy = point.y - self.center.y;
        self.band_index_at_radius((dx * dx + dy * dy).sqrt())
    }

    /// The identified band, or `None` for a gap or a point outside the stack.
    pub fn band_at_point(&self, point: Point) -> Option<&RingLayout> {
        self.band_index_at_point(point).and_then(|index| self.rings.get(index))
    }

    /// The band at a logical radius from the centre.
    pub fn band_at_radius(&self, radius: f32) -> Option<&RingLayout> {
        self.band_index_at_radius(radius).and_then(|index| self.rings.get(index))
    }

    /// The drawn band belonging to layer `layer_index` of `RingOverlay::rings`.
    pub fn band_for_layer(&self, layer_index: usize) -> Option<&RingLayout> {
        self.rings.iter().find(|ring| ring.layer_index == layer_index)
    }
}

/// Square physical frame. `pixels` is premultiplied sRGB RGBA8, row-major,
/// top-down, tightly packed: `pixels.len() == width_px * height_px * 4`.
#[derive(Debug, Clone, PartialEq)]
pub struct RenderFrame {
    /// Requested base dial diameter in logical (96-DPI) pixels, unchanged by
    /// DPI scaling and by the ring stack. Use
    /// `outer_diameter_logical_px` for the complete square frame side.
    pub logical_diameter_px: f32,
    /// Complete square frame side in logical pixels:
    /// `base * (640 + 2 * (sum of thicknesses + (N - 1) * gap) + outside field) / 640`.
    pub outer_diameter_logical_px: f32,
    /// Physical DPI used for rasterization; 96 = 100%.
    pub dpi: u32,
    /// Physical buffer side: round(outer_diameter_logical_px * dpi / 96).
    pub width_px: u32,
    /// Equal to `width_px` for the square dial.
    pub height_px: u32,
    /// Premultiplied sRGB RGBA8. The shell alone converts RGBA to BGRA for GDI.
    pub pixels: Vec<u8>,
    /// Collision-check report; coordinates always stay in logical pixels.
    pub layout: LayoutReport,
}

/// Errors of the pure renderer. No variant carries OS data.
#[derive(Debug, Clone, PartialEq)]
pub enum RenderError {
    /// Font bytes could not be parsed as a usable font.
    InvalidFont(String),
    /// DPI must be positive (96 is 100%).
    InvalidDpi(u32),
    /// Diameter must be finite and at least `MIN_DIAMETER_LOGICAL_PX`.
    InvalidDiameter(f32),
    /// The composition could not be laid out without clipping/overlap.
    LayoutOverflow(&'static str),
    /// One ring layer is malformed: thickness outside 1..=16 or a bad range.
    InvalidRing { index: usize, reason: &'static str },
    /// The shared ring gap is outside `RING_GAP_MIN..=RING_GAP_MAX`.
    InvalidGap(u8),
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidFont(reason) => write!(f, "invalid font: {reason}"),
            Self::InvalidDpi(dpi) => write!(f, "invalid dpi {dpi}: expected a positive value"),
            Self::InvalidDiameter(diameter) => write!(
                f,
                "invalid logical diameter {diameter}: expected a finite value >= {MIN_DIAMETER_LOGICAL_PX}"
            ),
            Self::LayoutOverflow(what) => write!(f, "layout overflow: {what}"),
            Self::InvalidRing { index, reason } => write!(f, "invalid ring {index}: {reason}"),
            Self::InvalidGap(gap) => write!(
                f,
                "invalid ring gap {gap}: expected {RING_GAP_MIN}..={RING_GAP_MAX}"
            ),
        }
    }
}

impl std::error::Error for RenderError {}

// START_CONTRACT: physical_side_px
//   PURPOSE: Define the physical square buffer side from a logical diameter and Windows DPI.
//   INPUTS: { diameter_logical_px: f32 - logical (96-DPI) diameter; dpi: u32 - Windows DPI, 96 = 100% }
//   OUTPUTS: { u32 - round(diameter_logical_px * dpi / 96), at least 1; 0 for invalid input }
//   SIDE_EFFECTS: none
// END_CONTRACT: physical_side_px
/// Physical side of the square buffer for a logical diameter at `dpi`.
/// `dpi` is Windows DPI in dots per inch (96 = 100%, 144 = 150%).
/// Returns 0 for a non-finite/non-positive diameter or a zero DPI.
pub fn physical_side_px(diameter_logical_px: f32, dpi: u32) -> u32 {
    if !diameter_logical_px.is_finite() || diameter_logical_px <= 0.0 || dpi == 0 {
        return 0;
    }
    let side = (diameter_logical_px * dpi as f32 / LOGICAL_DPI as f32).round();
    if side < 1.0 {
        1
    } else {
        side as u32
    }
}

/// Reusable pure Paper renderer.
///
/// `new` receives the bytes of a Cyrillic-capable system font that the shell
/// (or test harness) read from disk. A renderer is bound to the window DPI;
/// recreate it when the window moves to a monitor with another DPI.
pub struct Renderer {
    dpi: u32,
    font: Font,
}

/// Fixed Paper design geometry. Everything is authored in a 640-unit square
/// and scaled to the requested logical diameter (diameter / 640).
const DESIGN: f32 = 640.0;
const CENTER: f32 = DESIGN / 2.0;

/// Original Paper white-field radius, used only while the visible stack is
/// empty: the base dial and its demo ring keep their old 313/306 look.
const PAPER_BASE_RADIUS: f32 = 313.0;
/// Distance from the outermost band edge to the paper edge whenever at
/// least one non-empty ring is shown (independent of the number of layers):
/// the paper always follows the stack, 14 design units behind it.
const PAPER_TAIL_DESIGN: f32 = 14.0;
const BAND_INNER_RADIUS: f32 = 164.0;
const BAND_OUTER_RADIUS: f32 = 256.0;
const LABEL_RADIUS: f32 = 199.0;

const TICK_DAY_INNER: f32 = 163.0;
const TICK_MAJOR_INNER: f32 = 232.0;
const TICK_MINOR_INNER: f32 = 243.0;
const TICK_OUTER: f32 = 252.0;

const PROGRESS_RADIUS: f32 = 264.0;
const PROGRESS_WIDTH: f32 = 4.0;

const DEMO_ARC_RADIUS: f32 = 291.0;
const DEMO_ARC_WIDTH: f32 = 15.0;

const POINTER_WIDTH: f32 = 4.0;
/// The pointer is interrupted by this whole annulus: it holds the weekday
/// captions and every hour tick, and also the centre text zone below.
const POINTER_GAP_INNER: f32 = 156.0;
const POINTER_GAP_OUTER: f32 = 258.0;

const WEEKEND_START_DEG: f32 = 120.0 * 360.0 / 168.0;
const DEMO_START_DEG: f32 = 6960.0 / 10080.0 * 360.0;
const DEMO_END_DEG: f32 = 480.0 / 10080.0 * 360.0;

const SIZE_WEEKDAY: f32 = 26.0;
const SIZE_CENTER_DAY: f32 = 31.0;
const SIZE_CENTER_TIME: f32 = 56.0;
const SIZE_DAY_PERCENT: f32 = 18.5;
const SIZE_DEMO_STATE: f32 = 16.0;
const SIZE_DEMO_COUNTDOWN: f32 = 17.5;

/// Distance from the paper edge to the outer pointer tip.
const POINTER_TIP_GAP: f32 = 7.0;
const RING_NAME_PX: f32 = 11.0;
const RING_STATE_PX: f32 = 17.0;
/// The schedule name may be up to 1 MiB. Only this bounded prefix is ever
/// copied, upper-cased and measured; the rest never enters the renderer.
const RING_NAME_SOURCE_CHARS: usize = 48;
/// Widest allowed ring name box in 640-unit design pixels, before shortening.
const RING_NAME_MAX_WIDTH: f32 = 232.0;
const RING_NAME_INK: (u8, u8, u8) = (64, 84, 90);
const MAX_FRAME_SIDE_PX: u32 = 16_384;

const WEEKDAYS: [&str; 7] = ["ПН", "ВТ", "СР", "ЧТ", "ПТ", "СБ", "ВС"];

const PAPER: (u8, u8, u8) = (255, 250, 240);
const INK: (u8, u8, u8) = (30, 44, 54);
const MUTED: (u8, u8, u8) = (111, 116, 119);
const RED: (u8, u8, u8) = (207, 62, 36);
const GREEN: (u8, u8, u8) = (0, 139, 112);
const GREEN_SOFT: (u8, u8, u8) = (126, 177, 159);
const WEEKEND_BAND: (u8, u8, u8) = (243, 232, 216);
const CURRENT_BAND: (u8, u8, u8) = (250, 224, 206);
const TICK: (u8, u8, u8) = (125, 115, 100);
const TICK_ACCENT: (u8, u8, u8) = (92, 84, 72);
const HATCH: (u8, u8, u8) = (224, 210, 190);
const OUTLINE: (u8, u8, u8) = (222, 213, 199);
/// Thin light halo under the outside weekday captions and their underline:
/// the dark letters stay readable on a black desktop background.
const OUTSIDE_HALO: (u8, u8, u8) = (255, 250, 240);
/// Halo glyph offsets around the caption, in design units (scaled with k).
const OUTSIDE_HALO_OFFSETS: [(f32, f32); 8] = [
    (-1.0, 0.0),
    (1.0, 0.0),
    (0.0, -1.0),
    (0.0, 1.0),
    (-0.75, -0.75),
    (0.75, -0.75),
    (-0.75, 0.75),
    (0.75, 0.75),
];
/// Wider light stroke drawn under the outside current-day underline.
const UNDERLINE_HALO_WIDTH: f32 = 5.2;

/// Every non-space glyph the Paper skin can render. `Renderer::new` rejects a
/// font that cannot draw these (for example a font without Cyrillic).
const GLYPH_PROBE: &str =
    "ПНВТСРЧТСБВС0123456789:%.,— ДемовинтерваленеактивноПрошлосутокДо началаконцаграницычмин";

const BOLD_OFFSET_EM: f32 = 0.02;

#[derive(Debug, Clone, Copy)]
struct TextInk {
    advance: f32,
    left: f32,
    right: f32,
    top: f32,
    bottom: f32,
}

#[derive(Debug, Clone)]
struct PlacedText {
    role: TextRole,
    text: String,
    px: f32,
    center_x: f32,
    baseline: f32,
    color: (u8, u8, u8),
    alpha: u8,
    bold: bool,
    /// Ink bounding rectangle in design units (640-unit square).
    rect: Rect,
}

fn text_advance(font: &Font, text: &str, px: f32) -> f32 {
    let mut pen = 0.0_f32;
    let mut prev: Option<char> = None;
    for ch in text.chars() {
        if let Some(p) = prev {
            if let Some(kern) = font.horizontal_kern(p, ch, px) {
                pen += kern;
            }
        }
        pen += font.metrics(ch, px).advance_width;
        prev = Some(ch);
    }
    pen
}

fn text_ink(font: &Font, text: &str, px: f32, bold: bool) -> TextInk {
    let mut pen = 0.0_f32;
    let mut left = f32::INFINITY;
    let mut right = f32::NEG_INFINITY;
    let mut top = f32::INFINITY;
    let mut bottom = f32::NEG_INFINITY;
    let mut any = false;
    let mut prev: Option<char> = None;
    for ch in text.chars() {
        if let Some(p) = prev {
            if let Some(kern) = font.horizontal_kern(p, ch, px) {
                pen += kern;
            }
        }
        let m = font.metrics(ch, px);
        if m.width > 0 && m.height > 0 {
            any = true;
            let gx = pen + m.xmin as f32;
            left = left.min(gx);
            right = right.max(gx + m.width as f32);
            top = top.min(-(m.ymin as f32 + m.height as f32));
            bottom = bottom.max(-(m.ymin as f32));
        }
        pen += m.advance_width;
        prev = Some(ch);
    }
    if !any {
        return TextInk { advance: pen, left: 0.0, right: 0.0, top: 0.0, bottom: 0.0 };
    }
    if bold {
        right += px * BOLD_OFFSET_EM;
    }
    TextInk { advance: pen, left, right, top, bottom }
}

fn place_text(
    font: &Font,
    role: TextRole,
    text: String,
    px: f32,
    k: f32,
    center_x: f32,
    baseline: f32,
    color: (u8, u8, u8),
    alpha: u8,
    bold: bool,
) -> Option<PlacedText> {
    // Measure at the real raster size, then express the ink box in design units.
    let ink = text_ink(font, &text, px * k, bold);
    let ink = TextInk {
        advance: ink.advance / k,
        left: ink.left / k,
        right: ink.right / k,
        top: ink.top / k,
        bottom: ink.bottom / k,
    };
    if !ink.left.is_finite() || ink.right <= ink.left || ink.bottom <= ink.top {
        return None;
    }
    let rect = Rect::new(
        center_x - ink.advance / 2.0 + ink.left,
        baseline + ink.top,
        ink.right - ink.left,
        ink.bottom - ink.top,
    );
    Some(PlacedText { role, text, px, center_x, baseline, color, alpha, bold, rect })
}

fn countdown_text(snapshot: &WeekSnapshot) -> String {
    match (snapshot.demo.boundary, snapshot.demo.remaining_minutes) {
        (Some(DemoBoundary::Start), Some(minutes)) => {
            format!("До начала: {} ч {:02} мин", minutes / 60, minutes % 60)
        }
        (Some(DemoBoundary::End), Some(minutes)) => {
            format!("До конца: {} ч {:02} мин", minutes / 60, minutes % 60)
        }
        _ => String::from("До границы: —"),
    }
}

impl RingOverlay {
    // START_CONTRACT: RingOverlay::outer_diameter_logical_px
    //   PURPOSE: Measure the complete symmetrical frame side for a base dial diameter and visible rings with the default PaperOptions (gap 2, weekdays inside).
    //   INPUTS: { self: &RingOverlay - visible rings top-first, optional caption; base_diameter_logical_px: f32 - base dial diameter >= 400 }
    //   OUTPUTS: { Result<f32, RenderError> - complete logical frame side for the default options }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: RingOverlay::outer_diameter_logical_px
    /// Logical side of the full square frame with the default options:
    /// `640 + 2 * (sum of thicknesses + (N - 1) * gap)` design units scaled by
    /// `base / 640`; an empty frame stays at the base diameter.
    pub fn outer_diameter_logical_px(&self, base_diameter_logical_px: f32) -> Result<f32, RenderError> {
        self.outer_diameter_logical_px_with(base_diameter_logical_px, &PaperOptions::default())
    }

    // START_CONTRACT: RingOverlay::outer_diameter_logical_px_with
    //   PURPOSE: Measure the complete symmetrical frame side for a base diameter, visible rings and explicit view settings.
    //   INPUTS: { self: &RingOverlay - visible rings top-first; base_diameter_logical_px: f32 - base dial diameter >= 400; options: &PaperOptions - gap 0..=8 and weekday placement }
    //   OUTPUTS: { Result<f32, RenderError> - complete logical frame side, including the 64-unit outside field; checked arithmetic only }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: RingOverlay::outer_diameter_logical_px_with
    pub fn outer_diameter_logical_px_with(
        &self,
        base_diameter_logical_px: f32,
        options: &PaperOptions,
    ) -> Result<f32, RenderError> {
        measure_frame_side(base_diameter_logical_px, &self.rings, options)
            .map(|measured| measured.diameter_logical_px)
    }
}

fn validate_ring_layer(ring: &RingLayer, index: usize) -> Result<(), RenderError> {
    if !(1..=16).contains(&ring.thickness) {
        return Err(RenderError::InvalidRing {
            index,
            reason: "thickness must be 1..=16 at diameter 640",
        });
    }
    for &(start, end) in &ring.active_ranges {
        if start >= end {
            return Err(RenderError::InvalidRing {
                index,
                reason: "active range must satisfy start < end",
            });
        }
        if end > MINUTES_PER_WEEK {
            return Err(RenderError::InvalidRing {
                index,
                reason: "active range endpoint must be at most 10080",
            });
        }
    }
    Ok(())
}

/// The validated frame arithmetic in 640-unit design space, before any pixel
/// buffer is requested. Empty (invisible on the week) layers add no thickness
/// and no gap; the gap is placed only between two effective neighbours.
struct MeasuredSide {
    frame_design_side: f64,
    diameter_logical_px: f32,
}

/// START_CONTRACT: measure_frame_side
///   PURPOSE: The one frame-size calculation shared by measurement, drawing and hit geometry: fixed start 268, gap only between non-empty neighbours, scale at the end.
///   INPUTS: { base_diameter_logical_px: f32 - base dial diameter; rings: &[RingLayer] - visible layers top-first; options: &PaperOptions - gap and weekday placement }
///   OUTPUTS: { Result<MeasuredSide, RenderError> - design frame side and the one logical diameter; checked arithmetic, no allocation }
///   SIDE_EFFECTS: none
/// END_CONTRACT: measure_frame_side
fn measure_frame_side(
    base_diameter_logical_px: f32,
    rings: &[RingLayer],
    options: &PaperOptions,
) -> Result<MeasuredSide, RenderError> {
    if !base_diameter_logical_px.is_finite()
        || base_diameter_logical_px < MIN_DIAMETER_LOGICAL_PX
    {
        return Err(RenderError::InvalidDiameter(base_diameter_logical_px));
    }
    if options.gap > RING_GAP_MAX {
        return Err(RenderError::InvalidGap(options.gap));
    }
    for (index, ring) in rings.iter().enumerate() {
        validate_ring_layer(ring, index)?;
    }
    let mut count: u64 = 0;
    let mut thickness_sum: u64 = 0;
    for ring in rings {
        if ring.active_ranges.is_empty() {
            continue;
        }
        count = count
            .checked_add(1)
            .ok_or(RenderError::LayoutOverflow("ring stack is too tall to measure"))?;
        thickness_sum = thickness_sum
            .checked_add(u64::from(ring.thickness))
            .ok_or(RenderError::LayoutOverflow("ring stack is too tall to measure"))?;
    }
    let gaps = count
        .saturating_sub(1)
        .checked_mul(u64::from(options.gap))
        .ok_or(RenderError::LayoutOverflow("ring stack is too tall to measure"))?;
    let growth = thickness_sum
        .checked_add(gaps)
        .ok_or(RenderError::LayoutOverflow("ring stack is too tall to measure"))?;
    let outside_field = match options.weekdays {
        WeekdayPlacement::Inside => 0.0_f64,
        WeekdayPlacement::Outside => 2.0 * f64::from(OUTSIDE_WEEKDAY_FIELD),
    };
    let frame_design_side = f64::from(DESIGN) + 2.0 * growth as f64 + outside_field;
    let side = frame_design_side * f64::from(base_diameter_logical_px) / f64::from(DESIGN);
    if !side.is_finite() || side <= 0.0 || side > f32::MAX as f64 {
        return Err(RenderError::LayoutOverflow("frame side is not drawable"));
    }
    Ok(MeasuredSide {
        frame_design_side,
        diameter_logical_px: side as f32,
    })
}

/// One visible band in 640-unit design space. `layer_index` keeps the identity
/// of the caller's layer even though empty layers are dropped.
struct BandPlan {
    layer_index: usize,
    color: [u8; 3],
    centerline_radius: f32,
    thickness: f32,
    drawn_thickness: f32,
    active_ranges: Vec<(u16, u16)>,
}

/// All geometry the renderer needs: the single calculation the drawing pass
/// and the reported hit geometry both consume.
struct FramePlan {
    width_px: u32,
    diameter_logical_px: f32,
    frame_design_side: f32,
    offset_design: f32,
    paper_radius: f32,
    pointer_tip_radius: f32,
    bands: Vec<BandPlan>,
}

fn plan_frame(
    base_diameter_logical_px: f32,
    dpi: u32,
    rings: &[RingLayer],
    options: &PaperOptions,
) -> Result<FramePlan, RenderError> {
    if dpi == 0 {
        return Err(RenderError::InvalidDpi(dpi));
    }
    let measured = measure_frame_side(base_diameter_logical_px, rings, options)?;
    let width_px = physical_side_px(measured.diameter_logical_px, dpi);
    if width_px == 0 || width_px > MAX_FRAME_SIDE_PX {
        return Err(RenderError::LayoutOverflow("frame side is not drawable"));
    }
    let frame_design_side = measured.frame_design_side as f32;
    let k = width_px as f32 / frame_design_side;
    let count = rings.iter().filter(|ring| !ring.active_ranges.is_empty()).count();
    let mut bands: Vec<BandPlan> = Vec::with_capacity(count);
    let mut cursor = RING_START_DESIGN;
    let mut remaining = count;
    for (layer_index, ring) in rings.iter().enumerate().rev() {
        if ring.active_ranges.is_empty() {
            continue;
        }
        let thickness = f32::from(ring.thickness);
        let centerline_radius = cursor + thickness / 2.0;
        let drawn_thickness = (thickness * k).max(1.0) / k;
        bands.push(BandPlan {
            layer_index,
            color: ring.color,
            centerline_radius,
            thickness,
            drawn_thickness,
            active_ranges: normalised_active_ranges(&ring.active_ranges),
        });
        cursor += thickness;
        remaining -= 1;
        if remaining > 0 {
            cursor += f32::from(options.gap);
        }
    }
    bands.reverse();
    // Empty stack: the original 313 disc (and 306 tip) for the base dial and
    // demo. Any non-empty stack: cursor is the outermost band edge and the
    // paper follows it at +14, whatever the layer count or thickness sum.
    let paper_radius = if count == 0 { PAPER_BASE_RADIUS } else { cursor + PAPER_TAIL_DESIGN };
    Ok(FramePlan {
        width_px,
        diameter_logical_px: measured.diameter_logical_px,
        frame_design_side,
        offset_design: (frame_design_side - DESIGN) / 2.0,
        paper_radius,
        pointer_tip_radius: paper_radius - POINTER_TIP_GAP,
        bands,
    })
}

/// Sort and merge half-open ranges so touching/overlapping active intervals are
/// painted once and the measured list is deterministic.
fn normalised_active_ranges(ranges: &[(u16, u16)]) -> Vec<(u16, u16)> {
    let mut sorted = ranges.to_vec();
    sorted.sort_unstable();
    let mut merged: Vec<(u16, u16)> = Vec::with_capacity(sorted.len());
    for (start, end) in sorted {
        match merged.last_mut() {
            Some(last) if start <= last.1 => {
                if end > last.1 {
                    last.1 = end;
                }
            }
            _ => merged.push((start, end)),
        }
    }
    merged
}

/// Copy only a bounded, sanitised prefix of a possibly megabyte-long name.
/// Control characters become spaces; whitespace is collapsed; Cyrillic and
/// other letters are upper-cased through Unicode scalar values, never bytes.
fn ring_name_prefix(name: &str) -> String {
    let mut bounded = String::with_capacity(RING_NAME_SOURCE_CHARS * 2);
    for ch in name.chars().take(RING_NAME_SOURCE_CHARS) {
        bounded.push(if ch.is_control() { ' ' } else { ch });
    }
    let collapsed = bounded.split_whitespace().collect::<Vec<_>>().join(" ");
    let upper = collapsed.to_uppercase();
    let capped: String = upper.chars().take(RING_NAME_SOURCE_CHARS).collect();
    if capped.trim().is_empty() {
        String::from("—")
    } else {
        capped
    }
}

/// Shorten the already-bounded name to `max_width_design` with an ellipsis.
/// Binary search over at most 48 characters: linear in the input prefix and
/// logarithmic in the candidate count, so a 1 MiB name costs the same.
fn shorten_ring_name(font: &Font, name: &str, px_design: f32, k: f32, max_width_design: f32) -> String {
    let prefix = ring_name_prefix(name);
    let px = px_design * k;
    let max_px = max_width_design * k;
    if text_advance(font, &prefix, px) <= max_px {
        return prefix;
    }
    let chars: Vec<char> = prefix.chars().collect();
    let mut lo = 0usize;
    let mut hi = chars.len();
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        let mut candidate: String = chars[..mid].iter().collect();
        candidate.push('…');
        if text_advance(font, &candidate, px) <= max_px {
            lo = mid;
        } else {
            hi = mid - 1;
        }
    }
    let mut shortened: String = chars[..lo].iter().collect();
    while shortened.ends_with(' ') {
        shortened.pop();
    }
    if shortened.is_empty() {
        String::from("…")
    } else {
        shortened.push('…');
        shortened
    }
}

fn ring_state_text(state: &str) -> String {
    let cleaned: String = state
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        String::from("Отсчёт недоступен")
    } else {
        trimmed.to_string()
    }
}

/// One measured line of the caption-mode centre stack, top to bottom.
struct CenterLine<'a> {
    role: TextRole,
    text: &'a str,
    px: f32,
    color: (u8, u8, u8),
    bold: bool,
    gap_before: f32,
}

/// Lay the centre block out from its measured ink boxes. The block is centred
/// on the dial centre, so adding the ring caption never overlaps the day/time
/// readings and both small and large DPI keep the same logical geometry.
fn place_center_stack(
    font: &Font,
    k: f32,
    lines: &[CenterLine<'_>],
) -> Result<Vec<PlacedText>, RenderError> {
    let mut extents: Vec<(f32, f32)> = Vec::with_capacity(lines.len());
    let mut total = 0.0_f32;
    for (index, line) in lines.iter().enumerate() {
        let ink = text_ink(font, line.text, line.px * k, line.bold);
        if !(ink.bottom > ink.top) || !ink.top.is_finite() || !ink.bottom.is_finite() {
            return Err(RenderError::LayoutOverflow("centre caption line has no ink"));
        }
        let top = ink.top / k;
        let bottom = ink.bottom / k;
        if index > 0 {
            total += line.gap_before;
        }
        total += bottom - top;
        extents.push((top, bottom));
    }
    let mut y = CENTER - total / 2.0;
    let mut placed = Vec::with_capacity(lines.len());
    for (index, line) in lines.iter().enumerate() {
        if index > 0 {
            y += line.gap_before;
        }
        let (top, bottom) = extents[index];
        let baseline = y + (bottom - top) / 2.0 - (top + bottom) / 2.0;
        let item = place_text(
            font,
            line.role,
            line.text.to_string(),
            line.px,
            k,
            CENTER,
            baseline,
            line.color,
            255,
            line.bold,
        )
        .ok_or(RenderError::LayoutOverflow("centre caption line has no ink"))?;
        placed.push(item);
        y += bottom - top;
    }
    Ok(placed)
}

fn one_decimal(value: f32) -> String {
    format!("{value:.1}").replace('.', ",")
}

fn point_at(angle_deg: f32, radius: f32) -> Point {
    Point::from_polar(Point::new(CENTER, CENTER), radius, angle_deg)
}

fn rect_corners(r: &Rect) -> [Point; 4] {
    [
        Point::new(r.x, r.y),
        Point::new(r.right(), r.y),
        Point::new(r.x, r.bottom()),
        Point::new(r.right(), r.bottom()),
    ]
}

fn arc_steps(radius: f32, span_deg: f32) -> usize {
    let length = span_deg.abs().to_radians() * radius;
    ((length / 1.5).ceil() as usize).max(2)
}

/// Append an arc as short straight pieces. When `start_new` is true the first
/// point starts a fresh subpath; otherwise it continues the current one.
fn add_arc(pb: &mut PathBuilder, radius: f32, a0: f32, a1: f32, start_new: bool) {
    let steps = arc_steps(radius, a1 - a0);
    for i in 0..=steps {
        let a = a0 + (a1 - a0) * (i as f32 / steps as f32);
        let p = point_at(a, radius);
        if i == 0 && start_new {
            pb.move_to(p.x, p.y);
        } else {
            pb.line_to(p.x, p.y);
        }
    }
}

fn arc_path(radius: f32, a0: f32, a1: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    add_arc(&mut pb, radius, a0, a1, true);
    pb.finish()
}

fn band_path(a0: f32, a1: f32) -> Option<Path> {
    let mut pb = PathBuilder::new();
    add_arc(&mut pb, BAND_OUTER_RADIUS, a0, a1, true);
    add_arc(&mut pb, BAND_INNER_RADIUS, a1, a0, false);
    pb.close();
    pb.finish()
}

fn line_path(segment: &Segment) -> Option<Path> {
    let mut pb = PathBuilder::new();
    pb.move_to(segment.start.x, segment.start.y);
    pb.line_to(segment.end.x, segment.end.y);
    pb.finish()
}

/// Blend one glyph coverage sample into the premultiplied RGBA pixmap.
fn blend_pixel(
    data: &mut [u8],
    width: i32,
    height: i32,
    x: i32,
    y: i32,
    color: (u8, u8, u8),
    coverage: u8,
    alpha: u8,
) {
    if x < 0 || y < 0 || x >= width || y >= height || coverage == 0 || alpha == 0 {
        return;
    }
    let i = (y as usize * width as usize + x as usize) * 4;
    let sa = (coverage as u32 * alpha as u32 + 127) / 255;
    if sa == 0 {
        return;
    }
    let inv = 255 - sa;
    let channels = [color.0, color.1, color.2];
    for c in 0..3 {
        let src = (channels[c] as u32 * sa + 127) / 255;
        data[i + c] = (src + data[i + c] as u32 * inv / 255).min(255) as u8;
    }
    let da = data[i + 3] as u32;
    data[i + 3] = (sa + da * inv / 255).min(255) as u8;
}

fn draw_text(
    pixmap: &mut Pixmap,
    font: &Font,
    text: &str,
    px_design: f32,
    center_x: f32,
    baseline: f32,
    color: (u8, u8, u8),
    alpha: u8,
    bold: bool,
    k: f32,
    tx: f32,
    offset_x: f32,
    offset_y: f32,
) {
    let px = px_design * k;
    let cx = center_x * k + tx + offset_x;
    let base = baseline * k + tx + offset_y;
    let advance = text_advance(font, text, px);
    let mut pen = cx - advance / 2.0;
    let width = pixmap.width() as i32;
    let height = pixmap.height() as i32;
    let shift = if bold { (px_design * BOLD_OFFSET_EM * k).max(1.0).round() as i32 } else { 0 };
    let data = pixmap.data_mut();
    let mut prev: Option<char> = None;
    for ch in text.chars() {
        if let Some(p) = prev {
            if let Some(kern) = font.horizontal_kern(p, ch, px) {
                pen += kern;
            }
        }
        let (m, bitmap) = font.rasterize(ch, px);
        let gx = (pen + m.xmin as f32).round() as i32;
        let gy = (base - (m.ymin as f32 + m.height as f32)).round() as i32;
        for row in 0..m.height {
            for col in 0..m.width {
                let coverage = bitmap[row * m.width + col];
                if coverage == 0 {
                    continue;
                }
                blend_pixel(data, width, height, gx + col as i32, gy + row as i32, color, coverage, alpha);
                if shift > 0 {
                    blend_pixel(
                        data,
                        width,
                        height,
                        gx + shift + col as i32,
                        gy + row as i32,
                        color,
                        coverage,
                        alpha,
                    );
                }
            }
        }
        pen += m.advance_width;
        prev = Some(ch);
    }
}

struct Canvas<'a> {
    pix: &'a mut Pixmap,
    k: f32,
    tx: f32,
}

impl Canvas<'_> {
    fn transform(&self) -> Transform {
        Transform::from_row(self.k, 0.0, 0.0, self.k, self.tx, self.tx)
    }

    fn fill(&mut self, path: &Path, color: (u8, u8, u8), alpha: u8) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color_rgba8(color.0, color.1, color.2, alpha);
        self.pix.fill_path(
            path,
            &paint,
            FillRule::Winding,
            self.transform(),
            None,
        );
    }

    fn stroke(&mut self, path: &Path, color: (u8, u8, u8), alpha: u8, width: f32, cap: LineCap) {
        let mut paint = Paint::default();
        paint.anti_alias = true;
        paint.set_color_rgba8(color.0, color.1, color.2, alpha);
        let stroke = Stroke { width, line_cap: cap, line_join: LineJoin::Round, ..Stroke::default() };
        self.pix.stroke_path(path, &paint, &stroke, self.transform(), None);
    }

    fn circle(&mut self, radius: f32, color: (u8, u8, u8), alpha: u8) {
        if let Some(path) = PathBuilder::from_circle(CENTER, CENTER, radius) {
            self.fill(&path, color, alpha);
        }
    }

    fn circle_stroke(&mut self, radius: f32, color: (u8, u8, u8), alpha: u8, width: f32) {
        if let Some(path) = PathBuilder::from_circle(CENTER, CENTER, radius) {
            self.stroke(&path, color, alpha, width, LineCap::Round);
        }
    }

    fn dot(&mut self, at: Point, radius: f32, color: (u8, u8, u8), alpha: u8) {
        if let Some(path) = PathBuilder::from_circle(at.x, at.y, radius) {
            self.fill(&path, color, alpha);
        }
    }
}

/// Allocate the transparent square pixel buffer fallibly. `Pixmap::new` uses
/// `vec![0; len]`, which aborts the process on allocation failure; here the
/// checked length is reserved with `try_reserve_exact`, zero-filled without a
/// second allocation, and handed to `Pixmap::from_vec` without copying.
fn new_transparent_pixmap(width_px: u32) -> Result<Pixmap, RenderError> {
    let side = usize::try_from(width_px)
        .map_err(|_| RenderError::LayoutOverflow("frame side is not drawable"))?;
    let len = side
        .checked_mul(side)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or(RenderError::LayoutOverflow("frame pixel count overflows usize"))?;
    let size = IntSize::from_wh(width_px, width_px)
        .ok_or(RenderError::LayoutOverflow("frame side is not drawable"))?;
    let mut data: Vec<u8> = Vec::new();
    data.try_reserve_exact(len)
        .map_err(|_| RenderError::LayoutOverflow("live pixel buffer could not be allocated"))?;
    data.resize(len, 0);
    Pixmap::from_vec(data, size)
        .ok_or(RenderError::LayoutOverflow("live pixel buffer length does not match the frame"))
}

impl Renderer {
    // START_CONTRACT: Renderer::new
    //   PURPOSE: Create a reusable renderer from caller-loaded font bytes and the current physical DPI.
    //   INPUTS: { font_data: Vec<u8> - system TTF/OTF bytes read by the caller, never embedded; dpi: u32 - Windows DPI, 96 = 100% }
    //   OUTPUTS: { Result<Renderer, RenderError> - renderer bound to this DPI }
    //   SIDE_EFFECTS: none (no font discovery, filesystem, clock or OS calls)
    // END_CONTRACT: Renderer::new
    pub fn new(font_data: Vec<u8>, dpi: u32) -> Result<Self, RenderError> {
        if dpi == 0 {
            return Err(RenderError::InvalidDpi(dpi));
        }
        let font = Font::from_bytes(font_data, FontSettings::default())
            .map_err(|reason| RenderError::InvalidFont(reason.to_string()))?;
        for ch in GLYPH_PROBE.chars() {
            if !ch.is_whitespace() && !font.has_glyph(ch) {
                return Err(RenderError::InvalidFont(format!(
                    "the font has no glyph for {ch:?}"
                )));
            }
        }
        Ok(Self { dpi, font })
    }

    // START_CONTRACT: Renderer::dpi
    //   PURPOSE: Report the physical DPI this renderer was created with.
    //   INPUTS: { self: &Renderer }
    //   OUTPUTS: { u32 - 96 = 100% }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Renderer::dpi
    /// DPI this renderer was created with (96 = 100%).
    pub fn dpi(&self) -> u32 {
        self.dpi
    }

    // START_CONTRACT: Renderer::render
    //   PURPOSE: Rasterize the Paper skin for a snapshot at a logical diameter and report measured layout.
    //   INPUTS: { snapshot: &WeekSnapshot - finished reading; diameter_logical_px: f32 - 96-DPI diameter, >= MIN_DIAMETER_LOGICAL_PX }
    //   OUTPUTS: { Result<RenderFrame, RenderError> - premultiplied RGBA frame at round(diameter*dpi/96) px per side plus logical layout }
    //   SIDE_EFFECTS: none
    // END_CONTRACT: Renderer::render
    /// Render the original dial: no visible rings and no countdown caption.
    pub fn render(
        &self,
        snapshot: &WeekSnapshot,
        diameter_logical_px: f32,
    ) -> Result<RenderFrame, RenderError> {
        self.render_with_rings(snapshot, diameter_logical_px, &RingOverlay::default())
    }

    // START_CONTRACT: Renderer::render_with_rings
    //   PURPOSE: Rasterize the Paper skin with visible inner rings and an optional centre countdown caption, reporting measured layout.
    //   INPUTS: { self: &Renderer; snapshot: &WeekSnapshot - finished reading; diameter_logical_px: f32 - base dial diameter >= 400; overlay: &RingOverlay - visible rings top-first, plain colour/thickness/week-minute ranges and optional caption }
    //   OUTPUTS: { Result<RenderFrame, RenderError> - premultiplied RGBA frame sized by the shared stack formula (default gap 2, weekdays inside), plus logical layout }
    //   SIDE_EFFECTS: none; an error leaves the overlay untouched
    // END_CONTRACT: Renderer::render_with_rings
    pub fn render_with_rings(
        &self,
        snapshot: &WeekSnapshot,
        diameter_logical_px: f32,
        overlay: &RingOverlay,
    ) -> Result<RenderFrame, RenderError> {
        self.render_with_rings_and_week_arc(snapshot, diameter_logical_px, overlay, true)
    }

    // START_CONTRACT: Renderer::render_with_rings_and_week_arc
    //   PURPOSE: Rasterize the Paper skin with visible inner rings, an optional centre countdown caption and an explicit red elapsed-week arc toggle, using the default PaperOptions (gap 2, weekdays inside), reporting measured layout.
    //   INPUTS: { self: &Renderer; snapshot: &WeekSnapshot - finished reading; diameter_logical_px: f32 - base dial diameter >= 400; overlay: &RingOverlay - visible rings top-first, plain colour/thickness/week-minute ranges and optional caption; show_week_arc: bool - false hides only the red elapsed-week arc, leaving size and pointer unchanged }
    //   OUTPUTS: { Result<RenderFrame, RenderError> - premultiplied RGBA frame and logical layout }
    //   SIDE_EFFECTS: none; an error leaves the overlay untouched
    // END_CONTRACT: Renderer::render_with_rings_and_week_arc
    /// Render the Paper dial with visible inner rings. `show_week_arc == false`
    /// hides only the red elapsed-week arc; size, layout and pointer are equal.
    /// The default view is gap 2 design units and weekdays inside.
    pub fn render_with_rings_and_week_arc(
        &self,
        snapshot: &WeekSnapshot,
        diameter_logical_px: f32,
        overlay: &RingOverlay,
        show_week_arc: bool,
    ) -> Result<RenderFrame, RenderError> {
        self.render_with_options(
            snapshot,
            diameter_logical_px,
            overlay,
            show_week_arc,
            &PaperOptions::default(),
        )
    }

    // START_CONTRACT: Renderer::render_with_options
    //   PURPOSE: Rasterize the Paper skin with explicit shared view settings: ring gap 0..=8 and weekday placement inside or outside.
    //   INPUTS: { self: &Renderer; snapshot: &WeekSnapshot; diameter_logical_px: f32 - base dial diameter >= 400; overlay: &RingOverlay - visible rings top-first (empty layers occupy no space); show_week_arc: bool; options: &PaperOptions - gap and weekdays }
    //   OUTPUTS: { Result<RenderFrame, RenderError> - RGBA frame sized by the one shared geometry and its logical layout with band hit geometry }
    //   SIDE_EFFECTS: none; an error leaves the overlay untouched and allocates no pixel buffer
    // END_CONTRACT: Renderer::render_with_options
    /// Rasterize with explicit view settings. The frame follows
    /// `640 + 2 * (sum of thicknesses + (N - 1) * gap)`; outside weekdays add
    /// 64 design units per side. The stack starts at fixed 268; every value is
    /// scaled once by `base / 640` and only the physical side is rounded.
    pub fn render_with_options(
        &self,
        snapshot: &WeekSnapshot,
        diameter_logical_px: f32,
        overlay: &RingOverlay,
        show_week_arc: bool,
        options: &PaperOptions,
    ) -> Result<RenderFrame, RenderError> {
        if snapshot.day_index > 6 {
            return Err(RenderError::LayoutOverflow("day_index must be 0..=6"));
        }
        if !snapshot.angle_deg.is_finite() {
            return Err(RenderError::LayoutOverflow("angle_deg must be finite"));
        }
        // The one geometry calculation: validates the diameter, gap, rings and
        // the complete frame size before any pixel buffer is allocated.
        let plan = plan_frame(diameter_logical_px, self.dpi, &overlay.rings, options)?;
        let width_px = plan.width_px;
        let frame_diameter_logical_px = plan.diameter_logical_px;
        let mut pixmap = new_transparent_pixmap(width_px)?;

        let s = diameter_logical_px / DESIGN;
        let frame_design_side = plan.frame_design_side;
        let k = width_px as f32 / frame_design_side;
        let offset_design = plan.offset_design;
        let shift = offset_design * s;
        let tx = offset_design * k;
        let paper_radius = plan.paper_radius;
        let pointer_tip_radius = plan.pointer_tip_radius;
        // Inside keeps the original 199-unit caption ring. Outside captions sit
        // in their own transparent 64-unit field around the complete frame.
        let outside_days = options.weekdays == WeekdayPlacement::Outside;
        let weekday_anchor_radius = match options.weekdays {
            WeekdayPlacement::Inside => LABEL_RADIUS,
            WeekdayPlacement::Outside => {
                frame_design_side / 2.0 - OUTSIDE_WEEKDAY_FIELD / 2.0
            }
        };

        let day_index = snapshot.day_index as usize;
        let minute_of_day = snapshot.minute_of_day.min(1439) as u32;
        let hour = (minute_of_day / 60) as u32;
        let minute = minute_of_day % 60;
        let time_text = format!("{hour:02}:{minute:02}");
        let percent_text = format!("Прошло {}% суток", one_decimal(snapshot.day_percent));
        let with_demo = snapshot.demo.enabled;

        let mut placed: Vec<PlacedText> = Vec::new();

        for i in 0..7u8 {
            let mid_angle = (i as f32 + 0.5) * 360.0 / 7.0;
            let anchor = Point::from_polar(Point::new(CENTER, CENTER), weekday_anchor_radius, mid_angle);
            let ink = text_ink(&self.font, WEEKDAYS[i as usize], SIZE_WEEKDAY * k, true);
            let baseline = anchor.y - (ink.top + ink.bottom) / (2.0 * k);
            let color = if i as usize == day_index { RED } else { INK };
            let item = place_text(
                &self.font,
                TextRole::Weekday(i),
                WEEKDAYS[i as usize].to_string(),
                SIZE_WEEKDAY,
                k,
                anchor.x,
                baseline,
                color,
                255,
                true,
            )
            .ok_or(RenderError::LayoutOverflow("weekday caption has no ink"))?;
            placed.push(item);
        }

        let caption_data = overlay.caption.as_ref().map(|caption| {
            (
                shorten_ring_name(&self.font, &caption.name, RING_NAME_PX, k, RING_NAME_MAX_WIDTH),
                ring_state_text(&caption.state),
            )
        });

        if let Some((name_text, state_text)) = &caption_data {
            let demo_countdown = countdown_text(snapshot);
            let mut lines: Vec<CenterLine<'_>> = vec![
                CenterLine {
                    role: TextRole::CenterDay,
                    text: WEEKDAYS[day_index],
                    px: SIZE_CENTER_DAY,
                    color: INK,
                    bold: true,
                    gap_before: 0.0,
                },
                CenterLine {
                    role: TextRole::CenterTime,
                    text: &time_text,
                    px: SIZE_CENTER_TIME,
                    color: INK,
                    bold: true,
                    gap_before: 4.0,
                },
                CenterLine {
                    role: TextRole::DayPercent,
                    text: &percent_text,
                    px: SIZE_DAY_PERCENT,
                    color: MUTED,
                    bold: false,
                    gap_before: 4.0,
                },
                CenterLine {
                    role: TextRole::RingName,
                    text: name_text,
                    px: RING_NAME_PX,
                    color: RING_NAME_INK,
                    bold: true,
                    gap_before: 8.0,
                },
                CenterLine {
                    role: TextRole::RingCountdown,
                    text: state_text,
                    px: RING_STATE_PX,
                    color: GREEN,
                    bold: true,
                    gap_before: 2.0,
                },
            ];
            if with_demo {
                let demo_state = if snapshot.demo.active {
                    "Демо: в интервале"
                } else {
                    "Демо: вне интервала"
                };
                lines.push(CenterLine {
                    role: TextRole::DemoState,
                    text: demo_state,
                    px: SIZE_DEMO_STATE,
                    color: GREEN,
                    bold: false,
                    gap_before: 6.0,
                });
                lines.push(CenterLine {
                    role: TextRole::DemoCountdown,
                    text: &demo_countdown,
                    px: SIZE_DEMO_COUNTDOWN,
                    color: GREEN,
                    bold: true,
                    gap_before: 3.0,
                });
            }
            placed.extend(place_center_stack(&self.font, k, &lines)?);
        } else {
            let (day_y, time_y, percent_y, state_y, countdown_y) = if with_demo {
                (CENTER - 70.0, CENTER - 14.0, CENTER + 22.0, CENTER + 47.0, CENTER + 72.0)
            } else {
                (CENTER - 53.0, CENTER + 5.0, CENTER + 48.0, 0.0, 0.0)
            };
    
            placed.push(
                place_text(
                    &self.font,
                    TextRole::CenterDay,
                    WEEKDAYS[day_index].to_string(),
                    SIZE_CENTER_DAY,
                    k,
                    CENTER,
                    day_y,
                    INK,
                    255,
                    true,
                )
                .ok_or(RenderError::LayoutOverflow("centre day has no ink"))?,
            );
            placed.push(
                place_text(
                    &self.font,
                    TextRole::CenterTime,
                    time_text,
                    SIZE_CENTER_TIME,
                    k,
                    CENTER,
                    time_y,
                    INK,
                    255,
                    true,
                )
                .ok_or(RenderError::LayoutOverflow("centre time has no ink"))?,
            );
            placed.push(
                place_text(
                    &self.font,
                    TextRole::DayPercent,
                    percent_text,
                    SIZE_DAY_PERCENT,
                    k,
                    CENTER,
                    percent_y,
                    MUTED,
                    255,
                    false,
                )
                .ok_or(RenderError::LayoutOverflow("day percent has no ink"))?,
            );
    
            if with_demo {
                let state = if snapshot.demo.active {
                    "Демо: в интервале"
                } else {
                    "Демо: вне интервала"
                };
                placed.push(
                    place_text(
                        &self.font,
                        TextRole::DemoState,
                        state.to_string(),
                        SIZE_DEMO_STATE,
                        k,
                        CENTER,
                        state_y,
                        GREEN,
                        255,
                        false,
                    )
                    .ok_or(RenderError::LayoutOverflow("demo state has no ink"))?,
                );
                placed.push(
                    place_text(
                        &self.font,
                        TextRole::DemoCountdown,
                        countdown_text(snapshot),
                        SIZE_DEMO_COUNTDOWN,
                        k,
                        CENTER,
                        countdown_y,
                        GREEN,
                        255,
                        true,
                    )
                    .ok_or(RenderError::LayoutOverflow("demo countdown has no ink"))?,
                );
            }
    
        }
        // The pointer starts only after the complete centre reading block. Its
        // measured radius keeps the gap honest for every language string.
        let mut center_zone_radius = 0.0_f32;
        for t in &placed {
            if matches!(t.role, TextRole::Weekday(_)) {
                continue;
            }
            for corner in rect_corners(&t.rect) {
                let d = ((corner.x - CENTER).powi(2) + (corner.y - CENTER).powi(2)).sqrt();
                if d > center_zone_radius {
                    center_zone_radius = d;
                }
            }
        }
        center_zone_radius += 5.0;
        if center_zone_radius >= POINTER_GAP_INNER - 3.0 {
            return Err(RenderError::LayoutOverflow("centre text zone reaches the pointer gap"));
        }

        // Band radii, drawn widths and merged ranges all come from the one
        // `plan_frame` calculation; drawing below and hit geometry in
        // LayoutReport read exactly these numbers.

        let mut hour_ticks: Vec<HourTick> = Vec::with_capacity(168);
        for i in 0..168u16 {
            let angle = i as f32 * 360.0 / 168.0;
            let day_boundary = i % 24 == 0;
            let inner = if day_boundary {
                TICK_DAY_INNER
            } else if i % 6 == 0 {
                TICK_MAJOR_INNER
            } else {
                TICK_MINOR_INNER
            };
            hour_ticks.push(HourTick {
                hour_index: i,
                angle_deg: angle,
                segment: Segment::new(point_at(angle, inner), point_at(angle, TICK_OUTER)),
                day_boundary,
            });
        }

        let current_caption = placed
            .iter()
            .find(|t| t.role == TextRole::Weekday(snapshot.day_index))
            .ok_or(RenderError::LayoutOverflow("current weekday caption is missing"))?;
        let underline_y = current_caption.rect.bottom() + 3.0;
        let underline = Segment::new(
            Point::new(current_caption.rect.x + 1.0, underline_y),
            Point::new(current_caption.rect.right() - 1.0, underline_y),
        );

        let mut weekend_hatch: Vec<Segment> = Vec::new();
        let mut hatch_angle = WEEKEND_START_DEG + 1.5;
        while hatch_angle < 359.0 {
            weekend_hatch.push(Segment::new(
                point_at(hatch_angle, BAND_INNER_RADIUS + 12.0),
                point_at(hatch_angle, BAND_OUTER_RADIUS - 10.0),
            ));
            hatch_angle += 2.4;
        }

        let angle = snapshot.angle_deg;
        let pointer_inner = Segment::new(
            point_at(angle, center_zone_radius),
            point_at(angle, POINTER_GAP_INNER),
        );
        let pointer_outer = Segment::new(
            point_at(angle, POINTER_GAP_OUTER),
            point_at(angle, pointer_tip_radius),
        );
        let tip = point_at(angle, pointer_tip_radius);

        let mut demo_arcs: Vec<DemoArc> = Vec::new();
        let mut progress_draw: Option<(f32, f32)> = None;

        {
            let mut canvas = Canvas { pix: &mut pixmap, k, tx };
            canvas.circle(paper_radius, PAPER, 255);
            canvas.circle_stroke(paper_radius - 2.0, OUTLINE, 255, 1.6);

            if let Some(path) = band_path(WEEKEND_START_DEG, 360.0) {
                canvas.fill(&path, WEEKEND_BAND, 255);
            }
            let day_start = day_index as f32 * 360.0 / 7.0;
            if let Some(path) = band_path(day_start, day_start + 360.0 / 7.0) {
                canvas.fill(&path, CURRENT_BAND, 255);
            }

            let mut hatch = PathBuilder::new();
            for seg in &weekend_hatch {
                hatch.move_to(seg.start.x, seg.start.y);
                hatch.line_to(seg.end.x, seg.end.y);
            }
            if let Some(path) = hatch.finish() {
                canvas.stroke(&path, HATCH, 255, 1.1, LineCap::Butt);
            }

            let progress_angle = angle.rem_euclid(360.0);
            if show_week_arc && progress_angle > 0.05 {
                if let Some(path) = arc_path(PROGRESS_RADIUS, 0.0, progress_angle) {
                    canvas.stroke(&path, RED, 190, PROGRESS_WIDTH, LineCap::Round);
                    progress_draw = Some((0.0, progress_angle));
                }
            }

            if with_demo {
                let arc_color = if snapshot.demo.active { GREEN } else { GREEN_SOFT };
                let arc_alpha = if snapshot.demo.active { 255 } else { 210 };
                for (a0, a1) in [(DEMO_START_DEG, 360.0_f32), (0.0_f32, DEMO_END_DEG)] {
                    if let Some(path) = arc_path(DEMO_ARC_RADIUS, a0, a1) {
                        canvas.stroke(&path, arc_color, arc_alpha, DEMO_ARC_WIDTH, LineCap::Round);
                    }
                    demo_arcs.push(DemoArc {
                        radius: DEMO_ARC_RADIUS * s,
                        start_angle_deg: a0,
                        end_angle_deg: a1,
                        width: DEMO_ARC_WIDTH * s,
                    });
                }
            }

            for tick in &hour_ticks {
                let mut pb = PathBuilder::new();
                pb.move_to(tick.segment.start.x, tick.segment.start.y);
                pb.line_to(tick.segment.end.x, tick.segment.end.y);
                if let Some(path) = pb.finish() {
                    let (color, width) = if tick.day_boundary {
                        (TICK_ACCENT, 2.2)
                    } else if tick.hour_index % 6 == 0 {
                        (TICK_ACCENT, 2.0)
                    } else {
                        (TICK, 1.3)
                    };
                    canvas.stroke(&path, color, 255, width, LineCap::Butt);
                }
            }

            if let Some(path) = line_path(&underline) {
                if outside_days {
                    // Light rim under the red underline, outside weekdays only.
                    canvas.stroke(&path, OUTSIDE_HALO, 255, UNDERLINE_HALO_WIDTH, LineCap::Round);
                }
                canvas.stroke(&path, RED, 255, 2.2, LineCap::Round);
            }

            // Each effective ring has a faint full-week track and opaque
            // active arcs. Plan order is top (outermost) first.
            for band in &plan.bands {
                let color = (band.color[0], band.color[1], band.color[2]);
                let width = band.drawn_thickness;
                canvas.circle_stroke(band.centerline_radius, color, 61, width);
                for &(start, end) in &band.active_ranges {
                    if end - start >= MINUTES_PER_WEEK {
                        canvas.circle_stroke(band.centerline_radius, color, 255, width);
                    } else {
                        let a0 = start as f32 * 360.0 / MINUTES_PER_WEEK as f32;
                        let a1 = end as f32 * 360.0 / MINUTES_PER_WEEK as f32;
                        if let Some(path) = arc_path(band.centerline_radius, a0, a1) {
                            canvas.stroke(&path, color, 255, width, LineCap::Butt);
                        }
                    }
                }
            }

            // The pointer is drawn after the rings: its outer stroke runs over
            // the bands up to the paper edge minus the 7-unit tip gap. The two
            // strokes stay separated by the measured label/tick annulus.
            canvas.dot(tip, 12.0, (255, 160, 90), 70);
            canvas.dot(tip, 6.2, RED, 255);
            for seg in [pointer_inner, pointer_outer] {
                if let Some(path) = line_path(&seg) {
                    canvas.stroke(&path, RED, 255, POINTER_WIDTH, LineCap::Round);
                }
            }
        }

        for t in &placed {
            if outside_days && matches!(t.role, TextRole::Weekday(_)) {
                // A thin light outline under the outside captions only; the
                // dark glyph is painted on top of its own halo.
                for (dx, dy) in OUTSIDE_HALO_OFFSETS {
                    draw_text(
                        &mut pixmap,
                        &self.font,
                        &t.text,
                        t.px,
                        t.center_x,
                        t.baseline,
                        OUTSIDE_HALO,
                        255,
                        t.bold,
                        k,
                        tx,
                        dx * k,
                        dy * k,
                    );
                }
            }
            draw_text(
                &mut pixmap,
                &self.font,
                &t.text,
                t.px,
                t.center_x,
                t.baseline,
                t.color,
                t.alpha,
                t.bold,
                k,
                tx,
                0.0,
                0.0,
            );
        }

        let _ = progress_draw;

        // Layout is reported in the complete frame's logical coordinates: the
        // unchanged base dial is translated by the symmetric ring margin.
        let frame_point = |point: Point| Point::new(point.x * s + shift, point.y * s + shift);
        let frame_rect = |rect: Rect| {
            Rect::new(rect.x * s + shift, rect.y * s + shift, rect.width * s, rect.height * s)
        };
        let frame_segment =
            |segment: Segment| Segment::new(frame_point(segment.start), frame_point(segment.end));

        let layout = LayoutReport {
            texts: placed
                .iter()
                .map(|t| TextLayout { role: t.role, text: t.text.clone(), rect: frame_rect(t.rect) })
                .collect(),
            hour_ticks: hour_ticks
                .iter()
                .map(|t| HourTick {
                    hour_index: t.hour_index,
                    angle_deg: t.angle_deg,
                    segment: frame_segment(t.segment),
                    day_boundary: t.day_boundary,
                })
                .collect(),
            pointer: PointerLayout {
                angle_deg: angle,
                segments: vec![frame_segment(pointer_inner), frame_segment(pointer_outer)],
                tip: frame_point(tip),
            },
            demo_arcs,
            rings: plan
                .bands
                .iter()
                .map(|band| RingLayout {
                    layer_index: band.layer_index,
                    color: band.color,
                    thickness: band.thickness * s,
                    drawn_thickness: band.drawn_thickness * s,
                    centerline_radius: band.centerline_radius * s,
                    inner_radius: (band.centerline_radius - band.drawn_thickness / 2.0) * s,
                    outer_radius: (band.centerline_radius + band.drawn_thickness / 2.0) * s,
                    active_ranges: band.active_ranges.clone(),
                })
                .collect(),
            center: Point::new(frame_diameter_logical_px / 2.0, frame_diameter_logical_px / 2.0),
            scale: s,
            gap: options.gap,
            weekdays: options.weekdays,
            paper_radius: paper_radius * s,
            pointer_tip_radius: pointer_tip_radius * s,
            current_day_underline: Some(frame_segment(underline)),
            weekend_hatch: weekend_hatch.iter().map(|seg| frame_segment(*seg)).collect(),
        };

        Ok(RenderFrame {
            logical_diameter_px: diameter_logical_px,
            outer_diameter_logical_px: frame_diameter_logical_px,
            dpi: self.dpi,
            width_px,
            height_px: width_px,
            pixels: pixmap.take(),
            layout,
        })
    }
}

#[cfg(test)]
mod allocation_tests {
    use super::*;

    #[test]
    fn oversized_pixel_count_is_rejected_before_any_allocation() {
        assert!(matches!(
            new_transparent_pixmap(u32::MAX),
            Err(RenderError::LayoutOverflow(_))
        ));
        assert!(matches!(
            new_transparent_pixmap(1_073_741_824),
            Err(RenderError::LayoutOverflow(_))
        ));
    }

    #[test]
    fn pixmap_buffer_is_zero_filled_and_moved_without_copying() {
        let pixmap = new_transparent_pixmap(16).unwrap();
        let ptr = pixmap.data().as_ptr();
        let data = pixmap.take();
        assert_eq!(data.as_ptr(), ptr, "take() must move the same allocation");
        assert_eq!(data.len(), 16 * 16 * 4);
        assert!(data.iter().all(|&byte| byte == 0));
    }
}
