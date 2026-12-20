//! Palette reduction: nearest-entry quantization over the 256-color
//! palette and the 16 named slots, first-seen winning ties.

use ratatui::style::Color;

use super::NAMED_COLORS;

/// The reference RGB values of the 256-color palette entry at an index:
/// the named table, the 6×6×6 cube, then the gray ramp.
pub(super) fn palette256_reference(index: u8) -> (u8, u8, u8) {
    match index {
        0..=15 => NAMED_COLORS[usize::from(index)].2,
        16..=231 => {
            const LEVELS: [u8; 6] = [0, 95, 135, 175, 215, 255];
            let offset = index - 16;
            (
                LEVELS[usize::from(offset / 36)],
                LEVELS[usize::from((offset % 36) / 6)],
                LEVELS[usize::from(offset % 6)],
            )
        },
        _ => {
            let level = 8 + 10 * (index - 232);
            (level, level, level)
        },
    }
}

fn squared_distance(
    (r1, g1, b1): (u8, u8, u8),
    (r2, g2, b2): (u8, u8, u8),
) -> u32 {
    let channel = |left: u8, right: u8| -> u32 {
        let diff = i32::from(left) - i32::from(right);
        (diff * diff) as u32
    };
    channel(r1, r2) + channel(g1, g2) + channel(b1, b2)
}

/// The nearest 256-palette index to a triplet, first-seen winning ties.
pub(super) fn nearest_256(rgb: (u8, u8, u8)) -> u8 {
    let mut best_index = 0u8;
    let mut best_distance = u32::MAX;
    for index in 0..=255u8 {
        let distance = squared_distance(rgb, palette256_reference(index));
        if distance < best_distance {
            best_distance = distance;
            best_index = index;
        }
    }
    best_index
}

/// The nearest named slot to a triplet, first-seen winning ties.
pub(super) fn nearest_named_color(rgb: (u8, u8, u8)) -> Color {
    let mut best = NAMED_COLORS[0].1;
    let mut best_distance = u32::MAX;
    for (_, color, reference) in NAMED_COLORS {
        let distance = squared_distance(rgb, reference);
        if distance < best_distance {
            best_distance = distance;
            best = color;
        }
    }
    best
}
