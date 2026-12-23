//! Scroll metrics of the transcript from remembered row heights.
//!
//! The list view lays out only the visible rows and assumes the others have
//! their average height, so one long tool output distorts the whole scrollbar.

use super::{AppWindow, TranscriptModel, TranscriptScroll};
use slint::ComponentHandle as _;
use std::cell::Cell;
use std::rc::Rc;

/// Feeds the rows' reports into the scrollbar's metrics.
pub(super) fn attach(ui: &AppWindow, transcript: Rc<TranscriptModel>) {
    let top = Rc::new(Cell::new((0_usize, 0.0_f32)));
    let publish = {
        let weak = ui.as_weak();
        let transcript = transcript.clone();
        let top = top.clone();
        Rc::new(move || {
            let Some(ui) = weak.upgrade() else {
                return;
            };
            let heights = transcript.row_heights();
            let (row, inner) = top.get();
            let before = heights.iter().take(row).sum::<f32>() + inner;
            let metrics = ui.global::<TranscriptScroll>();
            metrics.set_total(heights.iter().sum());
            metrics.set_before(before);
        })
    };
    let metrics = ui.global::<TranscriptScroll>();
    {
        let (transcript, publish) = (transcript.clone(), publish.clone());
        metrics.on_measured(move |row, height| {
            transcript.set_row_height(row.max(0) as usize, height);
            publish();
        });
    }
    metrics.on_top(move |row, inner| {
        top.set((row.max(0) as usize, inner));
        publish();
    });
    let weak = ui.as_weak();
    metrics.on_seek(move |offset| {
        if let Some(ui) = weak.upgrade() {
            let (row, _) = locate(&transcript.row_heights(), offset);
            ui.global::<TranscriptScroll>().set_target_row(row as i32);
        }
    });
}

/// Height assumed while no row has been measured.
const DEFAULT_ROW: f32 = 80.0;

/// Heights of every row in order: the measured ones, and the median of those
/// for rows that were never on screen. A median ignores a few very tall rows.
pub(super) fn filled(heights: impl Iterator<Item = Option<f32>>) -> Vec<f32> {
    let heights = heights.collect::<Vec<_>>();
    let mut known = heights.iter().copied().flatten().collect::<Vec<_>>();
    let middle = known.len() / 2;
    let estimate = if known.is_empty() {
        DEFAULT_ROW
    } else {
        *known.select_nth_unstable_by(middle, f32::total_cmp).1
    };
    heights
        .into_iter()
        .map(|height| height.unwrap_or(estimate))
        .collect()
}

/// The row under `offset` pixels from the start, and the distance into it.
pub(super) fn locate(heights: &[f32], offset: f32) -> (usize, f32) {
    let mut rest = offset.max(0.0);
    for (row, height) in heights.iter().enumerate() {
        if rest < *height || row + 1 == heights.len() {
            return (row, rest.min(*height));
        }
        rest -= height;
    }
    (0, 0.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tall_row_does_not_inflate_unmeasured_rows() {
        let heights = filled([Some(40.0), Some(5000.0), None, Some(60.0), None].into_iter());
        assert_eq!(heights, [40.0, 5000.0, 60.0, 60.0, 60.0]);
    }

    #[test]
    fn locate_finds_the_row_and_the_distance_into_it() {
        let heights = [40.0, 5000.0, 60.0];
        assert_eq!(locate(&heights, 0.0), (0, 0.0));
        assert_eq!(locate(&heights, 1040.0), (1, 1000.0));
        assert_eq!(locate(&heights, 9000.0), (2, 60.0));
    }
}
