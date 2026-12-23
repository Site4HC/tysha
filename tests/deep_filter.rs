//! Checks the facts about DeepFilterNet3 that the rest of the program relies on.

use df::tract::{DfParams, DfTract, RuntimeParams};
use ndarray::Array2;

#[test]
fn model_matches_documented_contract() {
    let mut model = DfTract::new(DfParams::default(), &RuntimeParams::default_with_ch(1)).unwrap();

    assert_eq!(model.sr, 48_000);
    assert_eq!(model.hop_size, 480);
    let delay = model.fft_size - model.hop_size + model.lookahead * model.hop_size;
    assert_eq!(delay, 1440);

    let mut seed = 1u32;
    let mut enhanced = Array2::<f32>::zeros((1, 480));
    for _ in 0..20 {
        let noisy = Array2::from_shape_simple_fn((1, 480), || {
            // xorshift32, scaled to -0.1..0.1
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            (seed as f32 / u32::MAX as f32 - 0.5) * 0.2
        });
        model.process(noisy.view(), enhanced.view_mut()).unwrap();
        assert!(enhanced.iter().all(|s| s.is_finite()));
    }
}
