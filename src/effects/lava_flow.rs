//! Molten colours ooze down from the top (the last LED) in irregular surges,
//! each new flow running over the last, so the strip is always covered. A
//! glowing head leads each flow and a slow crust texture creeps down behind it.

use super::{hash, sin_q16, value_noise};
use crate::{EffectRuntime, blend_rgb, hsv_rainbow16};

/// Flow `k` sets off at a random time in `k * SPAWN_US + 0..SPAWN_JITTER_US`.
const SPAWN_US: u64 = 7_000_000;
const SPAWN_JITTER_US: u64 = 5_000_000;
/// Crossing time of a flow, randomised per flow so fronts don't move in step.
const MIN_FLOW_US: u64 = 9_000_000;
const FLOW_SPAN_US: u64 = 8_000_000;
/// Flows that may still be moving, plus one that already covers beneath them.
const HISTORY: u64 = (MIN_FLOW_US + FLOW_SPAN_US + SPAWN_JITTER_US).div_ceil(SPAWN_US) + 1;
const EDGE_Q8: i64 = 2 * 256;
const MIN_HEAD_Q8: i64 = 5 * 256;
const HEAD_SPAN_Q8: u32 = 6 * 256;
const MAX_HEAD_Q8: i64 = MIN_HEAD_Q8 + HEAD_SPAN_Q8 as i64;
/// Golden-ratio hue step, so consecutive flows always differ widely, plus a
/// random offset so the sequence doesn't look regular.
const HUE_STEP: u16 = 40_503;
const HUE_JITTER: u32 = 12_000;
const CRUST_US_PER_LED: u64 = 1_200_000;
const CRUST_LEDS_PER_CELL: u32 = 3;
const MIN_VALUE: u8 = 150;

#[derive(Clone, Copy, Default)]
struct Flow {
    front_q8: i64,
    head_q8: i64,
    hue: u16,
}

pub(super) fn render<const N: usize>(runtime: &mut EffectRuntime<N>) {
    // Start with flows already under way rather than on a bare strip.
    let t = runtime.clock_us + HISTORY * SPAWN_US;
    let newest = t / SPAWN_US;
    let mut flows = [Flow::default(); HISTORY as usize + 1];
    for (flow, k) in flows.iter_mut().zip(newest - HISTORY..=newest) {
        *flow = Flow::new::<N>(k, t);
    }
    let crust = (t * 256 / CRUST_US_PER_LED) as u32;

    for (index, pixel) in runtime.frame.iter_mut().enumerate() {
        let position = index as i64 * 256 + 128;
        let texture = value_noise(0x1a7a, (index as u32 * 256 + crust) / CRUST_LEDS_PER_CELL);
        let value = MIN_VALUE + ((u16::from(texture) * u16::from(255 - MIN_VALUE)) >> 8) as u8;
        // The oldest flow covers the whole strip, so its front never shows.
        let mut color = hsv_rainbow16(flows[0].hue, 255, value);
        for flow in &flows[1..] {
            let behind = position - flow.front_q8;
            let coverage = (behind * 255 / EDGE_Q8).clamp(0, 255) as u8;
            if coverage == 0 {
                continue;
            }
            let heat = ((flow.head_q8 - behind) * 255 / flow.head_q8).clamp(0, 255) as u8;
            let molten = hsv_rainbow16(flow.hue, 255 - heat / 2, value.saturating_add(heat));
            color = blend_rgb(color, molten, coverage);
        }
        *pixel = color;
    }
}

impl Flow {
    /// Flow `k` at effect time `t`. Its front is in 1/256 LED.
    fn new<const N: usize>(k: u64, t: u64) -> Self {
        let [a, b] = [hash(k as u32), hash(k as u32 ^ 0x5bd1_e995)];
        let start_us = k * SPAWN_US + u64::from(a) % SPAWN_JITTER_US;
        let flow_us = MIN_FLOW_US + u64::from(b) % FLOW_SPAN_US;
        let progress = (t.saturating_sub(start_us).min(flow_us) << 16) / flow_us;
        // A slow and a fast surge with random counts and phases. Each term
        // starts and ends at zero, and their amplitudes sum below the mean
        // speed, so the front always reaches the end and never backs up.
        let surge = |amplitude: i64, count: i64, offset: u16| {
            let phase = ((progress as i64 * count) as u16).wrapping_add(offset);
            i64::from(sin_q16(phase) - sin_q16(offset)) * amplitude / (count << 16)
        };
        // Amplitudes 0.55 and 0.3 of the mean speed, divided by 2π, in Q16.
        let eased = progress as i64
            - surge(5_737, 1 + i64::from(a >> 24) % 3, (b >> 16) as u16)
            - surge(3_129, 4 + i64::from(b >> 24) % 4, a as u16);
        let (top, bottom) = (N as i64 * 256 + EDGE_Q8, -MAX_HEAD_Q8 - EDGE_Q8);
        let random_hue = (((a >> 8) & 0xffff) * HUE_JITTER) >> 16;
        Self {
            front_q8: top - (((top - bottom) * eased) >> 16),
            head_q8: MIN_HEAD_Q8 + i64::from((((b >> 8) & 0xffff) * HEAD_SPAN_Q8) >> 16),
            hue: (k as u16)
                .wrapping_mul(HUE_STEP)
                .wrapping_add(random_hue as u16),
        }
    }
}
