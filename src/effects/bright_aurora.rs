//! Aurora's curtain and fold waves over a cheerful palette, never dark. The waves
//! pick a position along the palette instead of mixing fixed channels, so
//! neighbouring LEDs always show colours that sit next to each other in it.

use super::{sin_q16, strip_position16};
use crate::{EffectRuntime, NORMAL_EFFECT_VARIATION, blend_rgb, half_sin16, scale_rgb, scale8};
use smart_leds::RGB8;

const CURTAIN_MS: u32 = 12_000;
const FOLD_MS: u32 = 20_750;
/// Dimmest raw level between curtains, so every LED stays clearly lit.
const MIN_LEVEL: u8 = 185;

const fn rgb(r: u8, g: u8, b: u8) -> RGB8 {
    RGB8 { r, g, b }
}

/// Cyclic and in hue order, so only related hues ever blend into each other.
const SPECTRUM: [RGB8; 10] = [
    rgb(0, 210, 170),  // turquoise
    rgb(30, 230, 80),  // spring green
    rgb(140, 235, 0),  // lime
    rgb(255, 215, 0),  // yellow
    rgb(255, 130, 0),  // orange
    rgb(255, 70, 70),  // coral
    rgb(255, 30, 140), // pink
    rgb(210, 20, 230), // magenta
    rgb(130, 50, 255), // violet
    rgb(20, 120, 255), // azure
];

#[derive(Clone, Copy)]
pub(super) enum Variant {
    /// About a third of the spectrum at once, drifting round it.
    Spectrum,
    /// Two or three neighbouring colours at once, drifting faster round the spectrum.
    Drift,
}

pub(super) fn render<const N: usize>(runtime: &mut EffectRuntime<N>, variant: Variant) {
    let phase_a = runtime.phase(CURTAIN_MS);
    let phase_b = runtime.phase(FOLD_MS);
    // Palette span covered by the waves at normal variation, and the period of
    // the drift round it. Variation scales the span from one colour at 0 to
    // twice the normal spread at 255.
    let (normal_span, drift_ms) = match variant {
        Variant::Spectrum => (24_000, 120_000),
        Variant::Drift => (13_000, 75_000),
    };
    let span =
        normal_span * i64::from(runtime.params.variation) / i64::from(NORMAL_EFFECT_VARIATION);
    let drift = runtime.phase(drift_ms);

    for (index, pixel) in runtime.frame.iter_mut().enumerate() {
        let pos = strip_position16::<N>(index);
        let curtain = half_sin16(pos.wrapping_add(phase_a));
        let fold = half_sin16(pos.wrapping_mul(3).wrapping_sub(phase_b));

        let wave = (sin_q16(pos.wrapping_add(phase_a)) * 3
            + sin_q16(pos.wrapping_mul(3).wrapping_sub(phase_b)) * 2)
            / 5;
        let offset = (i64::from(wave) * span / (2 * 65_536)) as u16;
        let color = cyclic(&SPECTRUM, drift.wrapping_add(offset));
        let level = MIN_LEVEL + scale8(curtain.max(fold), 255 - MIN_LEVEL);
        *pixel = scale_rgb(color, level);
    }
}

/// `stops` spread evenly round a loop, `place` 0..=u16::MAX once round it.
fn cyclic(stops: &[RGB8], place: u16) -> RGB8 {
    let scaled = u32::from(place) * stops.len() as u32;
    let segment = (scaled >> 16) as usize;
    let weight = (scaled >> 8) as u8;
    blend_rgb(stops[segment], stops[(segment + 1) % stops.len()], weight)
}
