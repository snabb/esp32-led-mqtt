use super::hash;
use crate::{EffectRuntime, blend_rgb, hsv_rainbow16};

// Space drops to fit the longest rebound sequence within eight slots.
const SLOT_MS: u64 = 520;
const SLOTS_PER_CYCLE: u64 = 8;
const FALL_FROM_REST_MS: u64 = 1_250;
const FASTEST_FALL_MS: u64 = 360;
const EXIT_MS: u64 = 275;
const RADIUS: f32 = 2.25;

// Total flight time is convex in the fall duration before rounding down,
// so the fastest and slowest drops bound the slot history needed.
const _: () = {
    assert!(lifetime(FASTEST_FALL_MS, rebounds(FASTEST_FALL_MS)) <= SLOT_MS * SLOTS_PER_CYCLE);
    assert!(lifetime(FALL_FROM_REST_MS, rebounds(FALL_FROM_REST_MS)) <= SLOT_MS * SLOTS_PER_CYCLE);
};

const fn rebounds(fall: u64) -> [u64; 3] {
    // With common gravity, rebound flight time is proportional to impact
    // speed. The first rebound retains 85% of that speed.
    let first = (fall + FALL_FROM_REST_MS * FALL_FROM_REST_MS / fall) * 17 / 40;
    [first, first / 2, first / 4]
}

const fn lifetime(fall: u64, bounces: [u64; 3]) -> u64 {
    fall + bounces[0] + bounces[1] + bounces[2] + EXIT_MS
}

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
        if slot % SLOTS_PER_CYCLE != 0 && u64::from(random >> 16) >= threshold {
            continue;
        }

        let fall = FASTEST_FALL_MS
            + u64::from(random & 0xffff) * (FALL_FROM_REST_MS - FASTEST_FALL_MS) / 0xffff;
        let bounces = rebounds(fall);
        let lifetime = lifetime(fall, bounces);
        if age >= lifetime {
            continue;
        }

        let center = ball_position(age, top, fall, bounces);
        let exit_fade = ((lifetime - age) as f32 / EXIT_MS as f32).min(1.0);
        let color = hsv_rainbow16((slot as u16).wrapping_mul(40_503), 255, 255);
        let first = (center - RADIUS) as usize;
        let end = ((center + RADIUS) as usize + 1).min(N);
        for (index, pixel) in runtime.frame.iter_mut().enumerate().take(end).skip(first) {
            let coverage = 1.0 - (index as f32 - center).abs() / RADIUS;
            let weight = (coverage * exit_fade * 255.0) as u8;
            *pixel = blend_rgb(*pixel, color, weight);
        }
    }
}

fn ball_position(mut age: u64, top: f32, fall: u64, bounces: [u64; 3]) -> f32 {
    let gravity_half = top / (FALL_FROM_REST_MS * FALL_FROM_REST_MS) as f32;
    if age < fall {
        let remaining = (fall - age) as f32;
        let impact_speed = top / fall as f32 + gravity_half * fall as f32;
        return remaining * (impact_speed - gravity_half * remaining);
    }
    age -= fall;

    // Each rebound uses the same gravity. Shorter flights reduce both the
    // launch speed and the height.
    for duration in bounces {
        if age < duration {
            let elapsed = age as f32;
            return gravity_half * elapsed * (duration as f32 - elapsed);
        }
        age -= duration;
    }

    // Continue along the final downward trajectory through the bottom edge.
    let elapsed = age as f32;
    -gravity_half * elapsed * (bounces[2] as f32 + elapsed)
}
