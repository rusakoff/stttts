use std::f64::consts::PI;
use std::sync::LazyLock;

pub fn resample(input: &[f32], source: u32, target: u32) -> Vec<f64> {
    let step = f64::from(source) / f64::from(target);
    let frames =
        (input.len() as f64 * f64::from(target) / f64::from(source)).round_ties_even() as usize;
    (0..frames)
        .map(|index| {
            let position = (index as f64 * step).min((input.len() - 1) as f64);
            let first = position as usize;
            let left = f64::from(input[first]);
            let right = f64::from(input[(first + 1).min(input.len() - 1)]);
            left + (right - left) * position.fract()
        })
        .collect()
}

// Keep the BS.1770 targets used for the Python Kokoro voice, including the
// inter-sample peak check. Run the K-weighting filters directly in time.
pub fn normalize(samples: &mut [f64], rate: u32) {
    let Some(level) = speech_loudness(samples, rate) else {
        return;
    };
    let gain = 10_f64.powf(((-21.5 - level).min(12.0)) / 20.0);
    for sample in samples.iter_mut() {
        *sample *= gain;
    }
    limit_peaks(samples, rate);
    let true_peak_limit = 10_f64.powf(-1.2 / 20.0);
    let mut peak = samples
        .iter()
        .map(|sample| sample.abs())
        .fold(0.0, f64::max);
    for filter in PEAK_FILTERS.iter() {
        // Full FIR convolution, including the zero-padded ends of the clip.
        for index in 0..samples.len() + filter.len() - 1 {
            let start = (index + 1).saturating_sub(samples.len());
            let end = (index + 1).min(filter.len());
            let value: f64 = (start..end)
                .map(|tap| filter[tap] * samples[index - tap])
                .sum();
            peak = peak.max(value.abs());
        }
    }
    if peak > true_peak_limit {
        let gain = true_peak_limit / peak;
        for sample in samples {
            *sample *= gain;
        }
    }
}

fn speech_loudness(samples: &[f64], rate: u32) -> Option<f64> {
    if samples.is_empty() {
        return None;
    }
    let shelf = 10_f64.powf(3.99984 / 20.0);
    let middle = shelf.powf(0.49966677);
    let mut weighted = samples.to_vec();
    let (k, damping) = coefficients(1681.97445, 0.70717524, rate);
    biquad(
        &mut weighted,
        [
            shelf + middle * damping + k * k,
            2.0 * (k * k - shelf),
            shelf - middle * damping + k * k,
        ],
        k,
        damping,
    );
    let (k, damping) = coefficients(38.13547, 0.50032704, rate);
    biquad(&mut weighted, [1.0, -2.0, 1.0], k, damping);

    let block = samples.len().min(frames(0.4, rate));
    let floor = 10_f64.powf((-70.0 + 0.691) / 10.0);
    let audible: Vec<f64> = weighted
        .windows(block)
        .step_by(frames(0.1, rate))
        .map(|window| window.iter().map(|sample| sample * sample).sum::<f64>() / block as f64)
        .filter(|&power| power >= floor)
        .collect();
    if audible.is_empty() {
        return None;
    }
    let gate = audible.iter().sum::<f64>() / audible.len() as f64 / 10.0;
    let (sum, count) = audible
        .into_iter()
        .filter(|&power| power >= gate)
        .fold((0.0, 0), |(sum, count), power| (sum + power, count + 1));
    Some(-0.691 + 10.0 * (sum / f64::from(count)).log10())
}

fn coefficients(frequency: f64, q: f64, rate: u32) -> (f64, f64) {
    let k = (PI * frequency / f64::from(rate)).tan();
    (k, k / q)
}

fn biquad(samples: &mut [f64], numerator: [f64; 3], k: f64, damping: f64) {
    let scale = 1.0 + damping + k * k;
    let [b0, b1, b2] = numerator.map(|value| value / scale);
    let a1 = 2.0 * (k * k - 1.0) / scale;
    let a2 = (1.0 - damping + k * k) / scale;
    let (mut delay1, mut delay2) = (0.0, 0.0);
    for sample in samples {
        let input = *sample;
        let output = b0 * input + delay1;
        delay1 = b1 * input - a1 * output + delay2;
        delay2 = b2 * input - a2 * output;
        *sample = output;
    }
}

fn limit_peaks(samples: &mut [f64], rate: u32) {
    let limit = 10_f64.powf(-2.0 / 20.0);
    let block = frames(0.005, rate);
    let block_gains: Vec<f64> = samples
        .chunks(block)
        .map(|window| limit / window.iter().map(|value| value.abs()).fold(limit, f64::max))
        .collect();
    if block_gains.iter().all(|&gain| gain == 1.0) {
        return;
    }
    let release = (-(block as f64) / (f64::from(rate) * 0.06)).exp();
    let mut gains = Vec::with_capacity(block_gains.len() + 1);
    let mut previous: f64 = 1.0;
    for index in 0..=block_gains.len() {
        let current = block_gains[index.min(block_gains.len() - 1)];
        let preceding = block_gains[index.saturating_sub(1)];
        let gain = current.min(preceding).min(1.0 - (1.0 - previous) * release);
        gains.push(gain);
        previous = gain;
    }
    for (index, window) in samples.chunks_mut(block).enumerate() {
        let start = gains[index];
        let step = (gains[index + 1] - start) / window.len() as f64;
        for (frame, sample) in window.iter_mut().enumerate() {
            *sample *= start + step * frame as f64;
        }
    }
}

fn frames(seconds: f64, rate: u32) -> usize {
    (seconds * f64::from(rate)).round_ties_even() as usize
}

static PEAK_FILTERS: LazyLock<[[f64; 33]; 3]> = LazyLock::new(|| {
    [0.25, 0.5, 0.75].map(|phase| {
        let weights = std::array::from_fn(|index| {
            let x = PI * (index as f64 - 16.0 - phase);
            let hann = 0.5 - 0.5 * (2.0 * PI * index as f64 / 32.0).cos();
            x.sin() / x * hann
        });
        let sum: f64 = weights.iter().sum();
        weights.map(|weight| weight / sum)
    })
});
