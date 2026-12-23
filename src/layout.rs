//! Where everything floats. Pure maths in screen pixels; z grows away from the viewer.
//! A card at z = 0 with no yaw covers exactly the pixels of the real window.

#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Pose { pub x: f32, pub y: f32, pub z: f32, pub w: f32, pub h: f32, pub yaw: f32, pub alpha: f32 }

/// Pose of a real window rectangle (left, top, right, bottom).
pub fn home(r: [f32; 4]) -> Pose {
    Pose { x: (r[0] + r[2]) / 2.0, y: (r[1] + r[3]) / 2.0, w: r[2] - r[0], h: r[3] - r[1], alpha: 1.0, ..Default::default() }
}

/// Lays windows out on a gently curved wall, in reading order. `sizes` are real (w, h).
/// Uses the number of rows that leaves the pictures largest.
pub fn gallery(sizes: &[(f32, f32)], res: [f32; 2]) -> Vec<Pose> {
    let n = sizes.len();
    if n == 0 { return vec![]; }
    let u = res[1] / 1200.0;
    let (gap_x, gap_y) = (44.0 * u, 66.0 * u);
    let (wide, tall) = (res[0] * 0.84, res[1] * 0.68);
    let aspect = |s: (f32, f32)| (s.0 / s.1.max(1.0)).clamp(0.62, 2.1);
    let row = |rows: usize, r: usize| &sizes[(n * r).div_ceil(rows)..(n * (r + 1)).div_ceil(rows)];
    let heights = |rows: usize| -> Vec<f32> {
        let max_h = ((tall - gap_y * (rows - 1) as f32) / rows as f32).min(res[1] * 0.50);
        let fit: Vec<f32> = (0..rows).map(|r| {
            let sum: f32 = row(rows, r).iter().map(|&s| aspect(s)).sum();
            max_h.min((wide - gap_x * (row(rows, r).len() as f32 - 1.0)) / sum)
        }).collect();
        let least = fit.iter().copied().fold(f32::MAX, f32::min);
        fit.iter().map(|h| h.min(least * 1.15)).collect()
    };
    let area = |rows: usize| -> f32 {
        heights(rows).iter().enumerate().map(|(r, h)| h * h * row(rows, r).iter().map(|&s| aspect(s)).sum::<f32>()).sum()
    };
    let rows = (1..=n.min(4)).max_by(|&a, &b| area(a).total_cmp(&area(b))).unwrap_or(1);
    let row_h = heights(rows);
    let mut out = Vec::with_capacity(n);
    let mut y = res[1] * 0.525 - (row_h.iter().sum::<f32>() + gap_y * (rows - 1) as f32) / 2.0;
    for (r, &h) in row_h.iter().enumerate() {
        let width: f32 = row(rows, r).iter().map(|&s| aspect(s) * h).sum::<f32>() + gap_x * (row(rows, r).len() as f32 - 1.0);
        let mut x = (res[0] - width) / 2.0;
        for &s in row(rows, r) {
            let w = aspect(s) * h;
            let cx = x + w / 2.0;
            let side = (cx - res[0] / 2.0) / (res[0] / 2.0);
            out.push(Pose { x: cx, y: y + h / 2.0, z: -150.0 * u * side * side, w, h, yaw: 0.34 * side, alpha: 1.0 });
            x += w + gap_x;
        }
        y += h + gap_y;
    }
    out
}

/// Where a card goes when it does not match the search: back and out of focus.
pub fn sunk(p: Pose, res: [f32; 2]) -> Pose {
    Pose { x: res[0] / 2.0 + (p.x - res[0] / 2.0) * 1.25, z: 1500.0 * res[1] / 1200.0, alpha: 0.0, ..p }
}

/// Critically damped spring towards `to`; frame-rate independent.
#[derive(Clone, Copy, Default)]
pub struct Spring { pub now: Pose, vel: [f32; 7] }

impl Spring {
    pub fn at(p: Pose) -> Self { Spring { now: p, vel: [0.0; 7] } }
    pub fn step(&mut self, to: Pose, speed: f32, dt: f32) {
        let e = (-speed * dt).exp();
        let n = &mut self.now;
        let pairs = [(&mut n.x, to.x), (&mut n.y, to.y), (&mut n.z, to.z), (&mut n.w, to.w), (&mut n.h, to.h), (&mut n.yaw, to.yaw), (&mut n.alpha, to.alpha)];
        for ((v, target), vel) in pairs.into_iter().zip(&mut self.vel) {
            let d = *v - target;
            let k = (*vel + speed * d) * dt;
            *v = target + (d + k) * e;
            *vel = (*vel - speed * k) * e;
        }
    }
}

/// Camera shared with scene.hlsl: eye distance in px, and the small turn that follows the mouse.
pub const EYE: f32 = 2100.0;

/// Screen position and scale of a world point. Must mirror `project` in scene.hlsl.
pub fn project(p: [f32; 3], look: [f32; 2], res: [f32; 2]) -> ([f32; 2], f32) {
    let (x, y) = (p[0] - res[0] / 2.0, p[1] - res[1] / 2.0);
    let (sy, cy) = look[0].sin_cos();
    let (sp, cp) = look[1].sin_cos();
    let (x, z) = (x * cy + p[2] * sy, p[2] * cy - x * sy);
    let (y, z) = (y * cp + z * sp, z * cp - y * sp);
    let eye = EYE * res[1] / 1200.0;
    let s = eye / (eye + z).max(1.0);
    ([res[0] / 2.0 + x * s, res[1] / 2.0 + y * s], s)
}

/// Is this screen point on the card? Uses the projected corners.
pub fn hit(p: &Pose, at: [f32; 2], look: [f32; 2], res: [f32; 2]) -> bool {
    let (s, c) = p.yaw.sin_cos();
    let corner = |a: f32, b: f32| project([p.x + a * p.w / 2.0 * c, p.y + b * p.h / 2.0, p.z + a * p.w / 2.0 * s], look, res).0;
    let q = [corner(-1.0, -1.0), corner(1.0, -1.0), corner(1.0, 1.0), corner(-1.0, 1.0)];
    (0..4).all(|i| {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        (b[0] - a[0]) * (at[1] - a[1]) - (b[1] - a[1]) * (at[0] - a[0]) >= 0.0
    })
}

fn fold(s: &str) -> Vec<char> {
    s.chars().flat_map(char::to_lowercase).map(|c| match c {
        'á' | 'à' | 'ä' | 'â' => 'a', 'é' | 'è' | 'ë' | 'ê' => 'e', 'í' | 'ì' | 'ï' | 'î' => 'i',
        'ó' | 'ò' | 'ö' | 'ô' => 'o', 'ú' | 'ù' | 'ü' | 'û' => 'u', 'ñ' => 'n', 'ç' => 'c', c => c,
    }).collect()
}

/// How well `text` answers `query`: None = no match, higher is better. Accents and case do not matter.
pub fn score(query: &str, text: &str) -> Option<i32> {
    let (q, t) = (fold(query.trim()), fold(text));
    if q.is_empty() { return Some(0); }
    if let Some(i) = t.windows(q.len()).position(|w| w == q) {
        let word = i == 0 || !t[i - 1].is_alphanumeric();
        return Some(if i == 0 { 1000 } else if word { 800 } else { 400 } - (t.len().min(200) as i32));
    }
    // Initials, as in "vsc" for Visual Studio Code.
    let initials: Vec<char> = t.iter().enumerate().filter(|(i, c)| c.is_alphanumeric() && (*i == 0 || !t[i - 1].is_alphanumeric())).map(|(_, c)| *c).collect();
    (q.len() > 1 && initials.starts_with(&q)).then_some(600)
}

#[cfg(test)]
mod tests {
    use super::*;
    const RES: [f32; 2] = [1920.0, 1200.0];

    #[test]
    fn a_window_at_home_is_pixel_exact() {
        let p = home([100.0, 50.0, 900.0, 650.0]);
        assert_eq!(project([100.0, 50.0, 0.0], [0.0; 2], RES).0, [100.0, 50.0]);
        assert!(hit(&p, [101.0, 51.0], [0.0; 2], RES) && !hit(&p, [99.0, 51.0], [0.0; 2], RES));
    }
    #[test]
    fn gallery_stays_on_screen_without_overlaps() {
        for n in 1..=24 {
            let sizes: Vec<_> = (0..n).map(|i| [(1920.0, 1140.0), (700.0, 1100.0), (1200.0, 300.0), (900.0, 700.0)][i % 4]).collect();
            let g = gallery(&sizes, RES);
            assert_eq!(g.len(), n);
            let boxes: Vec<_> = g.iter().map(|p| {
                let x = |a: f32| project([p.x + a * p.w / 2.0 * p.yaw.cos(), p.y, p.z + a * p.w / 2.0 * p.yaw.sin()], [0.0; 2], RES).0[0];
                (x(-1.0), x(1.0), p.y - p.h / 2.0, p.y + p.h / 2.0)
            }).collect();
            for (i, a) in boxes.iter().enumerate() {
                assert!(a.0 > 0.0 && a.1 < RES[0] && a.2 > 150.0 && a.3 < 1060.0, "n={n} i={i} {a:?}");
                for b in &boxes[i + 1..] { assert!(a.1 <= b.0 || b.1 <= a.0 || a.3 <= b.2 || b.3 <= a.2, "overlap n={n}"); }
            }
        }
    }
    #[test]
    fn spring_arrives_and_never_explodes() {
        for dt in [0.001, 0.016, 0.2] {
            let (to, mut s) = (home([0.0, 0.0, 500.0, 400.0]), Spring::at(home([900.0, 900.0, 1000.0, 1000.0])));
            for _ in 0..(3.0 / dt) as i32 { s.step(to, 14.0, dt); assert!(s.now.x.abs() < 2000.0); }
            assert!((s.now.x - to.x).abs() < 0.6 && (s.now.w - to.w).abs() < 0.6);
        }
    }
    #[test]
    fn search_understands_people() {
        assert!(score("musica", "Mi Música - Explorador").is_some());
        assert!(score("vsc", "Visual Studio Code").is_some());
        assert!(score("chrome", "Chrome") > score("chrome", "Notes - Google Chrome"));
        assert!(score("xyz", "Spotify").is_none());
    }
}
