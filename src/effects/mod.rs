use crate::{EffectId, EffectRuntime, ease_wave16, scale_rgb};
use bright_aurora::Variant as AuroraVariant;
use color_waves::Variant;
use smart_leds::RGB8;

// To add an effect: create a file in this directory, add it below, dispatch it
// in render(), then add its EffectId variant and EFFECTS entry in lib.rs.
mod ambient;
mod aurora;
mod bouncing_balls;
mod breathe;
mod bright_aurora;
mod christmas;
mod color_sand;
mod color_waves;
mod color_wipe;
mod confetti;
mod crossing_waves;
mod falling_colours;
mod finland;
mod fire2012;
mod fireflies;
mod fireworks;
mod flicker;
mod juggle;
mod lava_flow;
mod lava_lamp;
mod pacifica;
mod paint_mixing;
mod pendulum_wave;
mod plasma_flow;
mod rainbow;
mod reaction_diffusion;
mod ripples;
mod scan;
mod sinelon;
mod static_noise;
mod theater_chase;
mod tunnel;
mod twinkle;

pub(crate) fn render<const N: usize>(runtime: &mut EffectRuntime<N>) {
    match runtime.params.id {
        EffectId::Rainbow => rainbow::render(runtime),
        EffectId::ColorWipe => color_wipe::render(runtime),
        EffectId::Scan => scan::render(runtime),
        EffectId::Twinkle => twinkle::render(runtime, false),
        EffectId::RandomTwinkle => twinkle::render(runtime, true),
        EffectId::Fireworks => fireworks::render(runtime),
        EffectId::Flicker => flicker::render(runtime),
        EffectId::Breathe => breathe::render(runtime),
        EffectId::TheaterChase => theater_chase::render(runtime),
        EffectId::Confetti => confetti::render(runtime),
        EffectId::Sinelon => sinelon::render(runtime, false),
        EffectId::ColourSinelon => sinelon::render(runtime, true),
        EffectId::Juggle => juggle::render(runtime),
        EffectId::Fire2012 => fire2012::render(runtime),
        EffectId::Pacifica => pacifica::render(runtime),
        EffectId::Aurora => aurora::render(runtime),
        EffectId::PlasmaFlow => plasma_flow::render(runtime),
        EffectId::StaticNoise => static_noise::render(runtime),
        EffectId::PendulumWave => pendulum_wave::render(runtime),
        EffectId::Ripples => ripples::render(runtime),
        EffectId::LavaLamp => lava_lamp::render(runtime),
        EffectId::Fireflies => fireflies::render(runtime),
        EffectId::ReactionDiffusion => reaction_diffusion::render(runtime),
        EffectId::CrossingWaves => crossing_waves::render(runtime),
        EffectId::ColorInterference => color_waves::render(runtime, Variant::ColorInterference),
        EffectId::ChromaWaves => color_waves::render(runtime, Variant::ChromaWaves),
        EffectId::RainbowBeats => color_waves::render(runtime, Variant::RainbowBeats),
        EffectId::PaintMixing => paint_mixing::render(runtime),
        EffectId::ColorSand => color_sand::render(runtime),
        EffectId::FallingColours => falling_colours::render(runtime),
        EffectId::CandyCane => christmas::candy_cane(runtime),
        EffectId::ChristmasChase => christmas::christmas_chase(runtime),
        EffectId::ChristmasFlow => christmas::christmas_flow(runtime),
        EffectId::Tinsel => christmas::tinsel(runtime),
        EffectId::TinselWave => christmas::tinsel_wave(runtime),
        EffectId::FinlandSnow => finland::render(runtime, 2),
        EffectId::FinlandBlueWhiteTwinkle => finland::render(runtime, 3),
        EffectId::FinlandSnowfall => finland::render(runtime, 5),
        EffectId::FinlandRibbon => finland::render(runtime, 6),
        EffectId::FinlandFrost => finland::frost::render(runtime),
        EffectId::FinlandSnowflakes => finland::snowflakes::render(runtime),
        EffectId::FinlandRevontulet => finland::revontulet::render(runtime),
        EffectId::FinlandKaamos => finland::kaamos::render(runtime),
        EffectId::StainedGlass => ambient::stained_glass(runtime),
        EffectId::ColorBloom => ambient::color_bloom(runtime),
        EffectId::PrismTunnel => tunnel::render(runtime, &tunnel::PRISM),
        EffectId::SteelTunnel => tunnel::render(runtime, &tunnel::STEEL),
        EffectId::BouncingBalls => bouncing_balls::render(runtime),
        EffectId::LavaFlow => lava_flow::render(runtime),
        EffectId::AuroraSpectrum => bright_aurora::render(runtime, AuroraVariant::Spectrum),
        EffectId::AuroraDrift => bright_aurora::render(runtime, AuroraVariant::Drift),
    }
}

/// Murmur3 finalizer: stateless randomness keeps effects pure functions of the clock.
fn hash(value: u32) -> u32 {
    let mut h = value;
    h ^= h >> 16;
    h = h.wrapping_mul(0x85eb_ca6b);
    h ^= h >> 13;
    h = h.wrapping_mul(0xc2b2_ae35);
    h ^ (h >> 16)
}

/// Smooth 1D noise in `0..=255`; one random value per 256 units of `position`.
fn value_noise(seed: u32, position: u32) -> u8 {
    let sample = |cell: u32| hash(seed.wrapping_add(cell.wrapping_mul(0x9e37_79b1))) as u8;
    let cell = position >> 8;
    let weight = (ease_wave16(((position & 0xff) as u16) << 7) >> 8) as u8;
    let (a, b) = (sample(cell), sample(cell.wrapping_add(1)));
    (i32::from(a) + (i32::from(b) - i32::from(a)) * i32::from(weight) / 255) as u8
}

/// Caps the simulation work of one frame after a stall or at high speed.
const MAX_TICKS_PER_FRAME: u64 = 64;

/// `index` scaled to 0..=u16::MAX across the strip.
fn strip_position16<const N: usize>(index: usize) -> u16 {
    ((index * 65536) / N) as u16
}

/// Position at `step` of a dot bouncing between both strip ends, one LED per step.
fn bounce(step: u32, count: usize) -> usize {
    if count == 1 {
        return 0;
    }

    let span = (count - 1) * 2;
    let step = step as usize % span;
    if step < count { step } else { span - step }
}

fn add_rgb(left: RGB8, right: RGB8) -> RGB8 {
    RGB8 {
        r: left.r.saturating_add(right.r),
        g: left.g.saturating_add(right.g),
        b: left.b.saturating_add(right.b),
    }
}

/// Adds `color` at `wave` (0 = first LED, u16::MAX = last), split between the
/// two nearest LEDs so the dot moves without hopping.
fn add_smooth_dot(frame: &mut [RGB8], wave: u16, color: RGB8) {
    let span = frame.len().saturating_sub(1) as u32;
    let position = u64::from(wave) * u64::from(span) * 256 / u64::from(u16::MAX);
    let index = (position >> 8) as usize;
    let next_weight = position as u8;
    frame[index] = add_rgb(frame[index], scale_rgb(color, 255 - next_weight));
    if let Some(next) = frame.get_mut(index + 1) {
        *next = add_rgb(*next, scale_rgb(color, next_weight));
    }
}

/// Sine of a full-circle phase in Q16, from an odd quintic on the quarter wave with
/// the true slope at zero and no slope jump at the peaks.
fn sin_q16(phase: u16) -> i32 {
    // pi/2 and the two terms that make the curve reach 1 with zero slope, in Q16.
    const A: i64 = 102_944;
    const B: i64 = -42_047;
    const C: i64 = 4_639;
    let signed = i64::from(phase as i16);
    let folded = if signed > 16_384 {
        32_768 - signed
    } else if signed < -16_384 {
        -32_768 - signed
    } else {
        signed
    };
    let x = folded << 2;
    let x2 = (x * x) >> 16;
    let x4 = (x2 * x2) >> 16;
    ((x * (A + ((B * x2 + C * x4) >> 16))) >> 16) as i32
}

#[cfg(test)]
mod tests {
    use super::sin_q16;

    #[test]
    fn sine_is_accurate() {
        for phase in (0..=u16::MAX).step_by(97) {
            let exact = (f64::from(phase) / 65_536.0 * core::f64::consts::TAU).sin();
            let error = (f64::from(sin_q16(phase)) / 65_536.0 - exact).abs();
            assert!(error < 0.001, "phase {phase}: error {error}");
        }
    }
}
