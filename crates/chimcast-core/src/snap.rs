//! Smart guides: while a source is dragged, its edges and centre snap to the
//! canvas edges and centre and to the edges and centres of other sources.

use crate::Rect;

/// A guide line to draw, in canvas pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Guide {
    /// Vertical line at this x.
    X(f32),
    /// Horizontal line at this y.
    Y(f32),
}

/// Candidate lines along one axis: (start, centre, end) of the canvas and of
/// every other rect.
fn targets(canvas: f32, others: &[Rect], horizontal: bool) -> Vec<f32> {
    let mut t = vec![0.0, canvas / 2.0, canvas];
    for r in others {
        let (a, len) = if horizontal { (r.x, r.w) } else { (r.y, r.h) };
        t.extend([a, a + len / 2.0, a + len]);
    }
    t
}

/// Best shift (smallest distance within `threshold`) that lines up one of
/// `edges` with one of `targets`. Returns (shift, line).
fn best(edges: [f32; 3], targets: &[f32], threshold: f32) -> Option<(f32, f32)> {
    let mut best: Option<(f32, f32)> = None;
    for &e in &edges {
        for &t in targets {
            let d = t - e;
            if d.abs() <= threshold && best.is_none_or(|(b, _)| d.abs() < b.abs()) {
                best = Some((d, t));
            }
        }
    }
    best
}

/// Snaps a moved rect. Returns the adjusted rect and the guides that matched.
pub fn snap_move(
    rect: Rect,
    others: &[Rect],
    canvas: (f32, f32),
    threshold: f32,
) -> (Rect, Vec<Guide>) {
    let mut out = rect;
    let mut guides = Vec::new();
    let xs = targets(canvas.0, others, true);
    if let Some((d, line)) = best(
        [rect.x, rect.x + rect.w / 2.0, rect.x + rect.w],
        &xs,
        threshold,
    ) {
        out.x += d;
        guides.push(Guide::X(line));
    }
    let ys = targets(canvas.1, others, false);
    if let Some((d, line)) = best(
        [rect.y, rect.y + rect.h / 2.0, rect.y + rect.h],
        &ys,
        threshold,
    ) {
        out.y += d;
        guides.push(Guide::Y(line));
    }
    (out, guides)
}

/// Snaps the bottom-right corner of a resized rect (only its right edge and
/// bottom edge move). With `keep_aspect` only the width snaps and the height
/// follows it.
pub fn snap_resize(
    rect: Rect,
    others: &[Rect],
    canvas: (f32, f32),
    threshold: f32,
    keep_aspect: bool,
) -> (Rect, Vec<Guide>) {
    let mut out = rect;
    let mut guides = Vec::new();
    let aspect = rect.w / rect.h.max(1.0);
    let right = rect.x + rect.w;
    let xs = targets(canvas.0, others, true);
    if let Some((d, line)) = best([right; 3], &xs, threshold) {
        out.w = (out.w + d).max(16.0);
        guides.push(Guide::X(line));
    }
    if keep_aspect {
        out.h = out.w / aspect;
    } else {
        let ys = targets(canvas.1, others, false);
        if let Some((d, line)) = best([rect.y + rect.h; 3], &ys, threshold) {
            out.h = (out.h + d).max(16.0);
            guides.push(Guide::Y(line));
        }
    }
    (out, guides)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snaps_to_canvas_edge_and_centre() {
        let (r, g) = snap_move(
            Rect::new(5.0, 530.0, 100.0, 20.0),
            &[],
            (1920.0, 1080.0),
            8.0,
        );
        assert_eq!((r.x, r.y), (0.0, 530.0));
        assert_eq!(g, vec![Guide::X(0.0), Guide::Y(540.0)]);
    }

    #[test]
    fn snaps_to_other_source_and_ignores_far_ones() {
        let frame = Rect::new(48.0, 648.0, 444.0, 250.0);
        let (r, g) = snap_move(
            Rect::new(52.0, 300.0, 100.0, 100.0),
            &[frame],
            (1920.0, 1080.0),
            6.0,
        );
        assert_eq!(r.x, 48.0);
        assert_eq!(g, vec![Guide::X(48.0)]);
        let (r, g) = snap_move(
            Rect::new(800.0, 300.0, 100.0, 100.0),
            &[frame],
            (1920.0, 1080.0),
            6.0,
        );
        assert_eq!((r.x, r.y), (800.0, 300.0));
        assert!(g.is_empty());
    }

    #[test]
    fn resize_keeps_aspect() {
        let (r, _) = snap_resize(
            Rect::new(0.0, 0.0, 1916.0, 1077.75),
            &[],
            (1920.0, 1080.0),
            8.0,
            true,
        );
        assert_eq!(r.w, 1920.0);
        assert!((r.h - 1080.0).abs() < 0.5);
    }
}
