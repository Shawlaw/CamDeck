//! Grid layout model (1 / 4 / 9 / 16 slots) and its persistence shape.
//!
//! The upstream UI switches the grid size according to the number of visible cameras
//! and remembers the assignment per layout. That behaviour is modelled here as pure
//! data so it can be unit-tested without a web view.

use crate::error::CoreError;
use crate::ids::CameraId;
use serde::{Deserialize, Serialize};

/// Supported grid sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum GridSize {
    /// 1x1 layout.
    One,
    /// 2x2 layout.
    Four,
    /// 3x3 layout.
    Nine,
    /// 4x4 layout.
    Sixteen,
}

impl GridSize {
    /// Number of slots in this grid.
    pub const fn capacity(self) -> usize {
        match self {
            GridSize::One => 1,
            GridSize::Four => 4,
            GridSize::Nine => 9,
            GridSize::Sixteen => 16,
        }
    }

    /// Smallest grid that fits `count` cameras (clamped to the maximum of 16).
    pub fn for_count(count: usize) -> Self {
        match count {
            0..=1 => GridSize::One,
            2..=4 => GridSize::Four,
            5..=9 => GridSize::Nine,
            _ => GridSize::Sixteen,
        }
    }

    /// All grid sizes in ascending order.
    pub const ALL: [GridSize; 4] = [
        GridSize::One,
        GridSize::Four,
        GridSize::Nine,
        GridSize::Sixteen,
    ];
}

/// Persistent layout state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Layout {
    /// Current grid size.
    pub grid: GridSize,
    /// Camera assigned to each slot; `None` renders an empty tile.
    pub slots: Vec<Option<CameraId>>,
    /// Index of the slot currently shown full screen, if any.
    pub fullscreen_slot: Option<usize>,
}

impl Layout {
    /// Creates an empty layout for `grid`.
    pub fn new(grid: GridSize) -> Self {
        Self {
            grid,
            slots: vec![None; grid.capacity()],
            fullscreen_slot: None,
        }
    }

    /// Assigns `camera` to `slot`, clearing any previous assignment in that slot.
    pub fn assign(&mut self, slot: usize, camera: CameraId) -> Result<(), CoreError> {
        if slot >= self.slots.len() {
            return Err(CoreError::InvalidInput(format!(
                "slot {slot} out of range for {:?}",
                self.grid
            )));
        }
        self.slots[slot] = Some(camera);
        Ok(())
    }

    /// Removes the camera from `slot` and clears full-screen if it pointed there.
    pub fn clear_slot(&mut self, slot: usize) -> Result<(), CoreError> {
        if slot >= self.slots.len() {
            return Err(CoreError::InvalidInput(format!("slot {slot} out of range")));
        }
        self.slots[slot] = None;
        if self.fullscreen_slot == Some(slot) {
            self.fullscreen_slot = None;
        }
        Ok(())
    }

    /// Removes every occurrence of `camera` (device deleted or hidden).
    pub fn remove_camera(&mut self, camera: &CameraId) {
        for slot in &mut self.slots {
            if slot.as_ref() == Some(camera) {
                *slot = None;
            }
        }
    }

    /// Resizes to `grid`, keeping assignments that fit and re-syncing full-screen.
    pub fn resize(&mut self, grid: GridSize) {
        self.grid = grid;
        self.slots.resize(grid.capacity(), None);
        if let Some(slot) = self.fullscreen_slot
            && (slot >= self.slots.len() || self.slots[slot].is_none())
        {
            self.fullscreen_slot = None;
        }
    }

    /// Drops empty slots at the end by shrinking to the smallest fitting grid.
    pub fn compact(&mut self) {
        let highest = self
            .slots
            .iter()
            .rposition(Option::is_some)
            .map(|idx| idx + 1)
            .unwrap_or(1);
        let grid = GridSize::for_count(highest);
        self.resize(grid);
    }

    /// Number of occupied slots.
    pub fn occupied(&self) -> usize {
        self.slots.iter().filter(|slot| slot.is_some()).count()
    }

    /// Whether full screen is active.
    pub fn is_fullscreen(&self) -> bool {
        self.fullscreen_slot.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cam(raw: &str) -> CameraId {
        CameraId::new(raw).expect("valid id")
    }

    #[test]
    fn grid_capacity_and_auto_selection() {
        assert_eq!(GridSize::One.capacity(), 1);
        assert_eq!(GridSize::Sixteen.capacity(), 16);
        assert_eq!(GridSize::for_count(0), GridSize::One);
        assert_eq!(GridSize::for_count(1), GridSize::One);
        assert_eq!(GridSize::for_count(2), GridSize::Four);
        assert_eq!(GridSize::for_count(4), GridSize::Four);
        assert_eq!(GridSize::for_count(5), GridSize::Nine);
        assert_eq!(GridSize::for_count(9), GridSize::Nine);
        assert_eq!(GridSize::for_count(10), GridSize::Sixteen);
        assert_eq!(GridSize::for_count(64), GridSize::Sixteen);
    }

    #[test]
    fn assign_and_clear() {
        let mut layout = Layout::new(GridSize::Four);
        layout.assign(2, cam("a")).expect("assign");
        assert_eq!(layout.occupied(), 1);
        layout.clear_slot(2).expect("clear");
        assert_eq!(layout.occupied(), 0);
    }

    #[test]
    fn out_of_range_slot_is_rejected() {
        let mut layout = Layout::new(GridSize::One);
        assert!(layout.assign(1, cam("a")).is_err());
        assert!(layout.clear_slot(9).is_err());
    }

    #[test]
    fn resize_drops_overflowing_slots_and_fullscreen() {
        let mut layout = Layout::new(GridSize::Four);
        layout.assign(3, cam("d")).expect("assign");
        layout.fullscreen_slot = Some(3);
        layout.resize(GridSize::One);
        assert_eq!(layout.slots.len(), 1);
        assert!(layout.fullscreen_slot.is_none());
    }

    #[test]
    fn resize_keeps_fullscreen_when_slot_survives() {
        let mut layout = Layout::new(GridSize::Four);
        layout.assign(1, cam("b")).expect("assign");
        layout.fullscreen_slot = Some(1);
        layout.resize(GridSize::Sixteen);
        assert_eq!(layout.fullscreen_slot, Some(1));
    }

    #[test]
    fn remove_camera_clears_all_matching_slots() {
        let mut layout = Layout::new(GridSize::Nine);
        layout.assign(0, cam("dup")).expect("assign");
        layout.assign(5, cam("dup")).expect("assign");
        layout.assign(7, cam("other")).expect("assign");
        layout.remove_camera(&cam("dup"));
        assert_eq!(layout.occupied(), 1);
        assert_eq!(
            layout.slots[7].as_ref().map(CameraId::as_str),
            Some("other")
        );
    }

    #[test]
    fn compact_shrinks_to_fitting_grid() {
        let mut layout = Layout::new(GridSize::Sixteen);
        layout.assign(2, cam("a")).expect("assign");
        layout.compact();
        assert_eq!(layout.grid, GridSize::Four);
        assert_eq!(layout.slots.len(), 4);
    }

    #[test]
    fn serde_roundtrip() {
        let mut layout = Layout::new(GridSize::Four);
        layout.assign(0, cam("x")).expect("assign");
        let json = serde_json::to_string(&layout).expect("serialize");
        let back: Layout = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(layout, back);
    }
}
