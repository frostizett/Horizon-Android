//! Geometry in the launcher's logical coordinates, after Android DPI and UI scale.
pub(super) struct Layout {
    pub height: f32,
    pub version: [f32; 4],
    pub actions: [[f32; 4]; 2],
}

pub(super) fn layout(x: f32, y: f32, width: f32, available: f32) -> Layout {
    let stacked = width < 320.0;
    let (pad, gap) = if width < 430.0 {
        (8.0, 6.0)
    } else {
        (14.0, 10.0)
    };
    let height = if stacked {
        150.0
    } else {
        (available * 0.44).clamp(96.0, 126.0)
    };
    let h = if stacked {
        44.0
    } else {
        (height - 50.0).clamp(44.0, 60.0)
    };
    let inner = width - 2.0 * pad;
    let picker = if stacked {
        inner
    } else {
        (inner - 2.0 * gap) * 0.40
    };
    let left = x + pad;
    let top = y + 10.0;
    let (dx, dy) = if stacked {
        (0.0, h + gap)
    } else {
        (picker + gap, 0.0)
    };
    let button = (inner - dx - gap) / 2.0;
    Layout {
        height,
        version: [left, top, picker, h],
        actions: [
            [left + dx, top + dy, button, h],
            [left + dx + button + gap, top + dy, button, h],
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use horizon_client::{
        hud::{HudAtlas, HudBatch},
        ui_theme::{self, Face, Ui},
    };

    #[test]
    fn download_and_play_fit_in_both_orientations() {
        let atlas = HudAtlas::boot();
        ui_theme::reset_atlas();
        for window in [[2460, 1080], [1080, 2460], [720, 1280], [1280, 720]] {
            let mut batch = HudBatch::new(window);
            let ui = Ui::mobile(&atlas, &mut batch, (0.0, 0.0));
            let x = if ui.w < 560.0 { 160.0 } else { 208.0 };
            // Include the extremes of the launcher's permitted logical widths.
            for width in [
                160.0,
                220.0,
                319.0,
                320.0,
                430.0,
                (ui.w - x - 24.0).max(160.0),
            ] {
                let panel = layout(x, 58.0, width, ui.h - 104.0);
                let [download, play] = panel.actions;
                for [left, top, w, h] in [panel.version, download, play] {
                    assert!(left >= x && left + w <= x + width + 0.01 && top >= 58.0);
                    assert!(top + h <= 58.0 + panel.height - 32.0);
                    assert!(w >= 48.0 && h >= 44.0);
                }
                let [px, py, pw, ph] = panel.version;
                assert!(py + ph < download[1] || px + pw < download[0]);
                assert!(download[0] + download[2] < play[0]);
                assert!(ui.measure(Face::Medium, 10.0, "Скачать") <= download[2] - 8.0);
                assert!(ui.measure(Face::Medium, 10.0, "Играть") <= play[2] - 8.0);
            }
        }
        ui_theme::reset_atlas();
    }
}
