//! The global layout: every display of every machine placed on one plane,
//! stacked side by side or on top of each other in any arrangement.
//!
//! Units are each machine's own pointer units (physical pixels on Windows,
//! points on macOS), so the pointer moves across a remote screen at the
//! speed that machine's own mouse would.

use crate::proto::{Display, MachineId, Shared};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    pub fn right(&self) -> i32 {
        self.x + self.w
    }
    pub fn bottom(&self) -> i32 {
        self.y + self.h
    }
    fn overlaps(&self, o: &Rect) -> bool {
        self.x < o.right() && o.x < self.right() && self.y < o.bottom() && o.y < self.bottom()
    }
}

/// One display on the global plane.
#[derive(Clone, Debug, PartialEq)]
pub struct Screen {
    pub machine: MachineId,
    pub index: u8,
    /// Where it is in the layout.
    pub g: Rect,
    /// Where it is on its own machine's desktop.
    pub os: Rect,
    pub online: bool,
}

impl Screen {
    pub fn to_os(&self, gx: i32, gy: i32) -> (i32, i32) {
        (gx - self.g.x + self.os.x, gy - self.g.y + self.os.y)
    }
    pub fn to_global(&self, x: i32, y: i32) -> (i32, i32) {
        (x - self.os.x + self.g.x, y - self.os.y + self.g.y)
    }
}

pub fn os_rect(d: &Display) -> Rect {
    Rect { x: d.x, y: d.y, w: d.w as i32, h: d.h as i32 }
}

/// Give every display without a place one: a machine's displays keep
/// their own arrangement and the machine goes to the right of everything
/// placed so far (top-aligned). Returns whether anything changed.
pub fn place_missing(s: &mut Shared) -> bool {
    let mut changed = false;
    for mi in 0..s.machines.len() {
        let m = &s.machines[mi];
        let missing: Vec<u8> = (0..m.displays.len().min(255) as u8).filter(|i| !s.place.contains_key(&(m.id, *i))).collect();
        if missing.is_empty() {
            continue;
        }
        let right = s.place.iter().filter_map(|(&(id, i), &(x, _))| Some(x + s.machine(id)?.displays.get(i as usize)?.w as i32)).max().unwrap_or(0);
        let top = s.place.values().map(|p| p.1).min().unwrap_or(0);
        let (minx, miny) = (m.displays.iter().map(|d| d.x).min().unwrap_or(0), m.displays.iter().map(|d| d.y).min().unwrap_or(0));
        let id = m.id;
        let ds: Vec<(i32, i32)> = m.displays.iter().map(|d| (d.x, d.y)).collect();
        for i in missing {
            let (x, y) = ds[i as usize];
            s.place.insert((id, i), (right + x - minx, top + y - miny));
            changed = true;
        }
    }
    // Forget places of displays that no longer exist.
    let before = s.place.len();
    let machines = &s.machines;
    s.place.retain(|&(id, i), _| machines.iter().any(|m| m.id == id && (i as usize) < m.displays.len()));
    changed || before != s.place.len()
}

pub fn screens(s: &Shared) -> Vec<Screen> {
    let mut out = Vec::new();
    for m in &s.machines {
        for (i, d) in m.displays.iter().enumerate().take(255) {
            if let Some(&(x, y)) = s.place.get(&(m.id, i as u8)) {
                out.push(Screen { machine: m.id, index: i as u8, g: Rect { x, y, w: d.w as i32, h: d.h as i32 }, os: os_rect(d), online: m.online });
            }
        }
    }
    out
}

pub fn at(screens: &[Screen], gx: i32, gy: i32) -> Option<usize> {
    screens.iter().position(|s| s.g.contains(gx, gy))
}

/// Move the pointer from (gx, gy) by (dx, dy) on the plane: it never leaves
/// the screens (offline machines' screens are walls), sliding along an
/// edge when only one axis can move. Steps through long moves so a fast
/// flick cannot jump over a gap or a thin screen.
pub fn step(screens: &[Screen], from: (f64, f64), d: (f64, f64)) -> (f64, f64) {
    let ok = |x: f64, y: f64| screens.iter().any(|s| s.online && s.g.contains(x.floor() as i32, y.floor() as i32));
    let n = (d.0.abs().max(d.1.abs()) / 64.0).ceil().max(1.0);
    let (sx, sy) = (d.0 / n, d.1 / n);
    let (mut x, mut y) = from;
    for _ in 0..n as usize {
        let (nx, ny) = (x + sx, y + sy);
        if ok(nx, ny) {
            (x, y) = (nx, ny);
        } else if ok(nx, y) {
            x = nx;
            y = clamp_into(screens, x, ny, false);
        } else if ok(x, ny) {
            y = ny;
            x = clamp_into(screens, nx, y, true);
        } else {
            // Blocked: go as far as the edge.
            x = clamp_into(screens, nx, y, true);
            y = clamp_into(screens, x, ny, false);
        }
    }
    (x, y)
}

/// The value nearest `v` (x when `horizontal`) that keeps the point on the
/// screen under the other coordinate.
fn clamp_into(screens: &[Screen], x: f64, y: f64, horizontal: bool) -> f64 {
    let (px, py) = (x.floor() as i32, y.floor() as i32);
    let mut best: Option<f64> = None;
    for s in screens.iter().filter(|s| s.online) {
        let g = &s.g;
        let inside_other = if horizontal { py >= g.y && py < g.bottom() } else { px >= g.x && px < g.right() };
        if !inside_other {
            continue;
        }
        let v = if horizontal { x.clamp(g.x as f64, g.right() as f64 - 0.001) } else { y.clamp(g.y as f64, g.bottom() as f64 - 0.001) };
        let cur = if horizontal { x } else { y };
        if best.is_none_or(|b| (v - cur).abs() < (b - cur).abs()) {
            best = Some(v);
        }
    }
    best.unwrap_or(if horizontal { x } else { y })
}

/// The local pointer is at (x, y) on machine `me`'s desktop: when it sits
/// on the edge of one of its screens and the layout has another online
/// machine's screen right past that edge, the point where it lands
/// (screen index into `screens`, global x, y).
pub fn crossing(screens: &[Screen], me: MachineId, x: i32, y: i32, corner: i32) -> Option<(usize, i32, i32)> {
    let local: Vec<&Screen> = screens.iter().filter(|s| s.machine == me).collect();
    // The screen the pointer is on (or just past, if the OS reports it so).
    let s = local.iter().find(|s| s.os.contains(x, y)).or_else(|| {
        local.iter().min_by_key(|s| {
            let dx = (s.os.x - x).max(x - (s.os.right() - 1)).max(0);
            let dy = (s.os.y - y).max(y - (s.os.bottom() - 1)).max(0);
            dx + dy
        })
    })?;
    let (x, y) = (x.clamp(s.os.x, s.os.right() - 1), y.clamp(s.os.y, s.os.bottom() - 1));
    let (gx, gy) = s.to_global(x, y);
    let g = s.g;
    let in_corner_v = gy < g.y + corner || gy >= g.bottom() - corner;
    let in_corner_h = gx < g.x + corner || gx >= g.right() - corner;
    let mut tries = Vec::with_capacity(2);
    if !in_corner_v {
        if gx == g.x {
            tries.push((gx - 1, gy));
        }
        if gx == g.right() - 1 {
            tries.push((gx + 1, gy));
        }
    }
    if !in_corner_h {
        if gy == g.y {
            tries.push((gx, gy - 1));
        }
        if gy == g.bottom() - 1 {
            tries.push((gx, gy + 1));
        }
    }
    for (tx, ty) in tries {
        if let Some(i) = at(screens, tx, ty)
            && screens[i].machine != me
            && screens[i].online
        {
            return Some((i, tx, ty));
        }
    }
    None
}

/// A stretch of an edge of one of `me`'s screens with another online
/// machine's screen right past it: the pointer crosses there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Border {
    /// Left/right edge (a vertical line) or top/bottom.
    pub vertical: bool,
    /// The line on `me`'s own desktop: x (vertical) or y, the first pixel
    /// past a right or bottom edge, the first pixel of a left or top one.
    pub at: i32,
    /// First and last pixel along the line.
    pub from: i32,
    pub to: i32,
}

/// Everywhere [`crossing`] lets the pointer leave `me`'s screens, for
/// platforms that watch edges for us (Wayland's pointer barriers).
/// `corner`: pixels kept clear at each end of a screen's edge.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub fn borders(screens: &[Screen], me: MachineId, corner: i32) -> Vec<Border> {
    let mut out: Vec<Border> = Vec::new();
    for s in screens.iter().filter(|s| s.machine == me) {
        for o in screens.iter().filter(|o| o.machine != me && o.online) {
            let (g, h) = (s.g, o.g);
            let v = (g.y.max(h.y).max(g.y + corner), (g.bottom().min(h.bottom()) - 1).min(g.bottom() - 1 - corner));
            let z = (g.x.max(h.x).max(g.x + corner), (g.right().min(h.right()) - 1).min(g.right() - 1 - corner));
            let (dx, dy) = (s.os.x - g.x, s.os.y - g.y);
            let mut add = |vertical: bool, at: i32, (from, to): (i32, i32), d: i32| {
                if to > from {
                    out.push(Border { vertical, at, from: from + d, to: to + d });
                }
            };
            // A screen under two others' overlap still gets one line each:
            // `crossing` decides where the pointer lands.
            if h.x <= g.right() && g.right() < h.right() {
                add(true, s.os.right(), v, dy);
            }
            if h.x < g.x && g.x <= h.right() {
                add(true, s.os.x, v, dy);
            }
            if h.y <= g.bottom() && g.bottom() < h.bottom() {
                add(false, s.os.bottom(), z, dx);
            }
            if h.y < g.y && g.y <= h.bottom() {
                add(false, s.os.y, z, dx);
            }
        }
    }
    out.dedup();
    out
}

/// Arrange every display in one row (`horizontal`) or one column, in the
/// current order along that axis, top/left aligned.
pub fn stack(s: &mut Shared, horizontal: bool) {
    let mut keys: Vec<((MachineId, u8), (i32, i32), (i32, i32))> = s
        .place
        .iter()
        .filter_map(|(&k, &p)| {
            let d = s.machine(k.0)?.displays.get(k.1 as usize)?;
            Some((k, p, (d.w as i32, d.h as i32)))
        })
        .collect();
    keys.sort_by_key(|&(_, (x, y), _)| if horizontal { (x, y) } else { (y, x) });
    let mut at = 0;
    for (k, _, (w, h)) in keys {
        s.place.insert(k, if horizontal { (at, 0) } else { (0, at) });
        at += if horizontal { w } else { h };
    }
}

/// Snap one display dragged to `x,y` (see [`snap_group`]).
pub fn snap(s: &Shared, key: (MachineId, u8), x: i32, y: i32, tol: i32) -> (i32, i32) {
    snap_group(s, &[key], x, y, tol)
}

/// The displays `keys` (placed as in `s`) dragged together so that their
/// bounding box's top-left is at `x,y`: where to put that corner. Edges
/// within `tol` snap to the other displays' edges, overlaps are pushed out
/// along the shortest way, and a group dropped with a gap is pulled against
/// the nearest display, so the pointer can always cross.
pub fn snap_group(s: &Shared, keys: &[(MachineId, u8)], x: i32, y: i32, tol: i32) -> (i32, i32) {
    let rect_of = |k: &(MachineId, u8)| -> Option<Rect> {
        let (px, py) = *s.place.get(k)?;
        let d = s.machine(k.0)?.displays.get(k.1 as usize)?;
        Some(Rect { x: px, y: py, w: d.w as i32, h: d.h as i32 })
    };
    let mine: Vec<Rect> = keys.iter().filter_map(rect_of).collect();
    let Some(bb) = bound(&mine) else { return (x, y) };
    // Each display relative to the group's corner.
    let rel: Vec<Rect> = mine.iter().map(|r| Rect { x: r.x - bb.x, y: r.y - bb.y, ..*r }).collect();
    let others: Vec<Rect> = s.place.keys().filter(|k| !keys.contains(k)).filter_map(rect_of).collect();
    if others.is_empty() {
        return (x, y);
    }
    let at = |gx: i32, gy: i32| rel.iter().map(move |r| Rect { x: gx + r.x, y: gy + r.y, ..*r });
    let clash = |gx: i32, gy: i32| at(gx, gy).any(|r| others.iter().any(|o| o.overlaps(&r)));
    let touches = |gx: i32, gy: i32| {
        at(gx, gy).any(|r| {
            others.iter().any(|o| {
                let side = (r.x == o.right() || r.right() == o.x) && r.y < o.bottom() && o.y < r.bottom();
                let top = (r.y == o.bottom() || r.bottom() == o.y) && r.x < o.right() && o.x < r.right();
                side || top
            })
        })
    };
    // Corner candidates that put one of the group's edges on another's edge.
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for r in &rel {
        for o in &others {
            xs.extend([o.right() - r.x, o.x - r.w - r.x, o.x - r.x, o.right() - r.w - r.x]);
            ys.extend([o.bottom() - r.y, o.y - r.h - r.y, o.y - r.y, o.bottom() - r.h - r.y]);
        }
    }
    let best = |c: &[i32], v: i32| c.iter().copied().filter(|c| (c - v).abs() <= tol).min_by_key(|c| (c - v).abs());
    let nx = best(&xs, x).unwrap_or(x);
    let ny = best(&ys, y).unwrap_or(y);
    if !clash(nx, ny) && touches(nx, ny) {
        return (nx, ny);
    }
    // Overlapping, or floating free: the nearest spot that touches another
    // display without overlapping any. Candidates: flush against each
    // other display's sides, sliding along that side.
    let mut cands = Vec::new();
    for r in &rel {
        for o in &others {
            let ylo = o.y - r.h + 1 - r.y;
            let yhi = o.bottom() - 1 - r.y;
            let xlo = o.x - r.w + 1 - r.x;
            let xhi = o.right() - 1 - r.x;
            let cy = ny.clamp(ylo, yhi);
            let cx = nx.clamp(xlo, xhi);
            cands.push((o.right() - r.x, cy));
            cands.push((o.x - r.w - r.x, cy));
            cands.push((cx, o.bottom() - r.y));
            cands.push((cx, o.y - r.h - r.y));
        }
    }
    let dist = |&(cx, cy): &(i32, i32)| (cx - nx) as i64 * (cx - nx) as i64 + (cy - ny) as i64 * (cy - ny) as i64;
    cands.sort_by_key(dist);
    cands.into_iter().find(|&(cx, cy)| !clash(cx, cy)).unwrap_or((nx, ny))
}

fn bound(r: &[Rect]) -> Option<Rect> {
    let x = r.iter().map(|r| r.x).min()?;
    let y = r.iter().map(|r| r.y).min()?;
    let right = r.iter().map(|r| r.right()).max()?;
    let bottom = r.iter().map(|r| r.bottom()).max()?;
    Some(Rect { x, y, w: right - x, h: bottom - y })
}

/// Bounding box of every placed screen.
pub fn bounds(screens: &[Screen]) -> Option<Rect> {
    let x0 = screens.iter().map(|s| s.g.x).min()?;
    let y0 = screens.iter().map(|s| s.g.y).min()?;
    let x1 = screens.iter().map(|s| s.g.right()).max()?;
    let y1 = screens.iter().map(|s| s.g.bottom()).max()?;
    Some(Rect { x: x0, y: y0, w: x1 - x0, h: y1 - y0 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proto::{Machine, Os};

    fn disp(x: i32, y: i32, w: u32, h: u32) -> Display {
        Display { x, y, w, h, primary: x == 0 && y == 0, name: String::new() }
    }

    fn two() -> Shared {
        let mut s = Shared::default();
        s.machines.push(Machine { id: 1, name: "main".into(), os: Os::Windows, displays: vec![disp(0, 0, 2560, 1440)], online: true, rtt_us: 0, udp: true });
        s.machines.push(Machine { id: 2, name: "corp".into(), os: Os::Windows, displays: vec![disp(0, 0, 1920, 1080), disp(1920, 0, 1920, 1080)], online: true, rtt_us: 0, udp: true });
        place_missing(&mut s);
        s
    }

    #[test]
    fn group_moves_anywhere_and_always_touches() {
        let s = two();
        let corp = [(2, 0), (2, 1)];
        // Dropped far below with a gap: pulled up flush under main.
        let (x, y) = snap_group(&s, &corp, 300, 3000, 10);
        assert_eq!((x, y), (300, 1440));
        // Dropped to the left, overlapping a bit: pushed flush left.
        let (x, y) = snap_group(&s, &corp, -3800, 200, 10);
        assert_eq!((x, y), (-3840, 200));
        // Above, near the edge: snaps flush.
        let (x, y) = snap_group(&s, &corp, 0, -1075, 10);
        assert_eq!((x, y), (0, -1080));
        // A single display of the group alone.
        let (x, y) = snap(&s, (1, 0), 4480, 1085, 10);
        assert_eq!((x, y), (4480, 1080));
    }

    #[test]
    fn places_to_the_right_keeping_arrangement() {
        let s = two();
        assert_eq!(s.place[&(1, 0)], (0, 0));
        assert_eq!(s.place[&(2, 0)], (2560, 0));
        assert_eq!(s.place[&(2, 1)], (4480, 0));
    }

    #[test]
    fn crosses_right_edge_only_to_other_machine() {
        let s = two();
        let sc = screens(&s);
        let (i, gx, gy) = crossing(&sc, 1, 2559, 500, 0).unwrap();
        assert_eq!((sc[i].machine, sc[i].index, gx, gy), (2, 0, 2560, 500));
        assert!(crossing(&sc, 1, 0, 500, 0).is_none());
        assert!(crossing(&sc, 1, 1000, 500, 0).is_none());
        // Below the corp screens (1080 tall) there is nothing to the right.
        assert!(crossing(&sc, 1, 2559, 1200, 0).is_none());
        // Corner dead zone.
        assert!(crossing(&sc, 1, 2559, 3, 10).is_none());
        // Pointer reported past the edge still counts.
        assert!(crossing(&sc, 1, 2600, 500, 0).is_some());
    }

    /// The borders are exactly where `crossing` crosses.
    #[test]
    fn borders_match_crossing() {
        let mut s = two();
        // main's desktop does not start at 0 and corp hangs lower, to its
        // right; a third machine is above, wider than main.
        s.machines[0].displays[0].x = 100;
        s.place.insert((2, 0), (2560, 700));
        s.machines.push(Machine { id: 3, name: "top".into(), os: Os::Mac, displays: vec![disp(0, 0, 3000, 900)], online: true, rtt_us: 0, udp: true });
        s.place.insert((3, 0), (-200, -900));
        for corner in [0, 12] {
            let sc = screens(&s);
            let b = borders(&sc, 1, corner);
            let hit = |vertical, at, p| b.iter().any(|b| b.vertical == vertical && b.at == at && (b.from..=b.to).contains(&p));
            for y in 1..1439 {
                assert_eq!(hit(true, 2660, y), crossing(&sc, 1, 2659, y, corner).is_some(), "right, y {y}");
                assert_eq!(hit(true, 100, y), crossing(&sc, 1, 100, y, corner).is_some(), "left, y {y}");
            }
            for x in 101..2659 {
                assert_eq!(hit(false, 0, x), crossing(&sc, 1, x, 0, corner).is_some(), "top, x {x}");
                assert_eq!(hit(false, 1440, x), crossing(&sc, 1, x, 1439, corner).is_some(), "bottom, x {x}");
            }
        }
        s.machines[1].online = false;
        assert!(borders(&screens(&s), 1, 0).iter().all(|b| !b.vertical));
    }

    #[test]
    fn steps_slide_along_edges_and_skip_offline() {
        let mut s = two();
        let sc = screens(&s);
        // Down past the corp screen's bottom: slides along it.
        let (x, y) = step(&sc, (3000.0, 1000.0), (10.0, 500.0));
        assert_eq!(x, 3010.0);
        assert!(y < 1080.0 && y > 1079.0);
        // Back left onto the main screen.
        let (x, _) = step(&sc, (2565.0, 500.0), (-10.0, 0.0));
        assert_eq!(x, 2555.0);
        // A fast flick does not leave the plane.
        let (x, _) = step(&sc, (100.0, 100.0), (100000.0, 0.0));
        assert!(x < 6400.0 && x >= 6399.0);
        // Offline machine: wall.
        s.machines[1].online = false;
        let sc = screens(&s);
        let (x, _) = step(&sc, (2550.0, 500.0), (50.0, 0.0));
        assert!(x < 2560.0);
    }

    #[test]
    fn vertical_stack_and_snap() {
        let mut s = two();
        stack(&mut s, false);
        assert_eq!(s.place[&(1, 0)], (0, 0));
        assert_eq!(s.place[&(2, 0)], (0, 1440));
        assert_eq!(s.place[&(2, 1)], (0, 2520));
        let sc = screens(&s);
        let (i, ..) = crossing(&sc, 1, 100, 1439, 0).unwrap();
        assert_eq!(sc[i].machine, 2);
        // Dragging display (2,0) near the main screen's right edge snaps to it.
        assert_eq!(snap(&s, (2, 0), 2570, 15, 40), (2560, 0));
        // Dropping onto another display pushes it out.
        let (x, y) = snap(&s, (2, 0), 100, 100, 0);
        let r = Rect { x, y, w: 1920, h: 1080 };
        assert!(!r.overlaps(&Rect { x: 0, y: 0, w: 2560, h: 1440 }));
    }
}
