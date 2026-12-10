//! Collaborative vector whiteboard state sync per room (draw / undo / clear / snapshot).

const MAX_STROKES_PER_ROOM: usize = 2_000;

/// One vector stroke drawn by a participant.
#[derive(Debug, Clone, PartialEq)]
pub struct Stroke {
    pub id: u64,
    pub author: String,
    pub color: String,
    pub width: f32,
    /// Normalized `(x, y)` coordinates in `[0.0, 1.0]`.
    pub points: Vec<(f32, f32)>,
}

/// Room-scoped whiteboard state supporting incremental sync, undo, and clear.
#[derive(Debug, Default)]
pub struct WhiteboardState {
    next_id: u64,
    strokes: Vec<Stroke>,
}

impl WhiteboardState {
    pub fn add_stroke(
        &mut self,
        author: impl Into<String>,
        color: impl Into<String>,
        width: f32,
        points: Vec<(f32, f32)>,
    ) -> Stroke {
        self.next_id += 1;
        let stroke = Stroke {
            id: self.next_id,
            author: author.into(),
            color: color.into(),
            width,
            points,
        };
        if self.strokes.len() >= MAX_STROKES_PER_ROOM {
            self.strokes.remove(0);
        }
        self.strokes.push(stroke.clone());
        stroke
    }

    /// Undo the most recent stroke by `author` (or a specific `stroke_id`).
    pub fn undo(&mut self, stroke_id: u64) -> bool {
        let before = self.strokes.len();
        self.strokes.retain(|s| s.id != stroke_id);
        self.strokes.len() != before
    }

    /// Clear all strokes on the board (host action).
    pub fn clear(&mut self) {
        self.strokes.clear();
    }

    /// Full snapshot for late-joining or reconnecting participants.
    pub fn snapshot(&self) -> &[Stroke] {
        &self.strokes
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whiteboard_draw_undo_and_clear() {
        let mut wb = WhiteboardState::default();
        let s1 = wb.add_stroke("alice", "#34d399", 3.0, vec![(0.1, 0.1), (0.5, 0.5)]);
        let _s2 = wb.add_stroke("bob", "#38bdf8", 2.0, vec![(0.2, 0.8), (0.9, 0.2)]);
        assert_eq!(wb.snapshot().len(), 2);

        assert!(wb.undo(s1.id));
        assert_eq!(wb.snapshot().len(), 1);
        assert_eq!(wb.snapshot()[0].author, "bob");

        wb.clear();
        assert!(wb.snapshot().is_empty());
    }
}
