use super::hash;
use crate::{EffectRuntime, blend_rgb, hsv_rainbow16};

const SLOT_MS: u64 = 400;
const SLOTS_PER_CYCLE: u64 = 8;
const FALL_MS: u64 = 1_000;
const BOUNCE_MS: [u64; 3] = [900, 540, 324];
const EXIT_MS: u64 = 350;
const LIFETIME_MS: u64 = FALL_MS + BOUNCE_MS[0] + BOUNCE_MS[1] + BOUNCE_MS[2] + EXIT_MS;
const RADIUS: f32 = 2.25;

pub(super) fn render<const N: usize>(runtime: &mut EffectRuntime<N>) {
    runtime.frame.fill(Default::default());
    let now = runtime.clock_us / 1_000;
    let current_slot = now / SLOT_MS;
    let top = N.saturating_sub(1) as f32 + RADIUS;
    let variation = u64::from(runtime.params.variation);
    // Keep one guaranteed drop per cycle. A curved probability keeps the
    // default sparse while letting every slot spawn at maximum variation.
    let threshold = 512 + (65_536 - 512) * variation.pow(5) / 255_u64.pow(5);

    for slot in current_slot.saturating_sub(SLOTS_PER_CYCLE - 1)..=current_slot {
        let age = now - slot * SLOT_MS;
        let random = hash((slot as u32).wrapping_add(1));
        if age >= LIFETIME_MS
            || (slot % SLOTS_PER_CYCLE != 0 && u64::from(random >> 16) >= threshold)
        {
            continue;
        }

        let center = ball_position(age, top);
        let exit_fade = ((LIFETIME_MS - age) as f32 / EXIT_MS as f32).min(1.0);
        let color = hsv_rainbow16((slot as u16).wrapping_mul(40_503), 255, 255);
        let first = (center - RADIUS) as usize;
        let end = ((center + RADIUS) as usize + 1).min(N);
        for index in first..end {
            let coverage = 1.0 - (index as f32 - center).abs() / RADIUS;
            let weight = (coverage * exit_fade * 255.0) as u8;
            runtime.frame[index] = blend_rgb(runtime.frame[index], color, weight);
        }
    }
}

fn ball_position(mut age: u64, top: f32) -> f32 {
    if age < FALL_MS {
        let t = age as f32 / FALL_MS as f32;
        return top * (1.0 - t * t);
    }
    age -= FALL_MS;

    // Each rebound uses the same gravity. Shorter flights reduce both the
    // launch speed and the height.
    for duration in BOUNCE_MS {
        if age < duration {
            let elapsed = age as f32;
            return top * elapsed * (duration as f32 - elapsed) / (FALL_MS * FALL_MS) as f32;
        }
        age -= duration;
    }

    // Continue along the final downward trajectory through the bottom edge.
    let elapsed = age as f32;
    -top * elapsed * (BOUNCE_MS[2] as f32 + elapsed) / (FALL_MS * FALL_MS) as f32
}
