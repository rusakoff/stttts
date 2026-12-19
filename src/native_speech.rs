use crate::microphone;
use sherpa_onnx::{
    OfflineModelConfig, OfflineNemoEncDecCtcModelConfig, OfflineRecognizer, OfflineRecognizerConfig,
};
use std::io::Cursor;
use std::path::Path;

pub const GIGAAM: &str = "models/gigaam";
const INPUT_RATE: i32 = microphone::WAV_RATE as i32;

pub fn load_gigaam(model: &Path) -> Result<OfflineRecognizer, String> {
    let config = OfflineRecognizerConfig {
        feat_config: sherpa_onnx_sys::FeatureConfig {
            sample_rate: INPUT_RATE,
            feature_dim: 64,
        },
        model_config: OfflineModelConfig {
            nemo_ctc: OfflineNemoEncDecCtcModelConfig {
                model: model_path(model, "model.int8.onnx"),
            },
            tokens: model_path(model, "tokens.txt"),
            num_threads: 3,
            provider: Some("cpu".into()),
            ..Default::default()
        },
        ..Default::default()
    };
    OfflineRecognizer::create(&config).ok_or_else(|| "Проверьте файлы модели GigaAM.".into())
}

pub fn wav_samples(wav: &[u8]) -> Result<Vec<f32>, String> {
    let mut input = hound::WavReader::new(Cursor::new(wav)).map_err(|error| error.to_string())?;
    let spec = input.spec();
    if spec.channels != 1
        || spec.sample_rate != INPUT_RATE as u32
        || spec.bits_per_sample != 16
        || spec.sample_format != hound::SampleFormat::Int
    {
        return Err("Ожидается запись WAV 16 кГц, моно, 16 бит.".into());
    }
    input
        .samples::<i16>()
        .map(|sample| sample.map(|sample| f32::from(sample) / 32_768.0))
        .collect::<Result<_, _>>()
        .map_err(|error| error.to_string())
}

pub fn recognize(recognizer: &OfflineRecognizer, samples: &[f32]) -> Result<String, String> {
    let stream = recognizer.create_stream();
    stream.accept_waveform(INPUT_RATE, samples);
    recognizer.decode(&stream);
    stream
        .get_result()
        .map(|result| result.text.trim().to_owned())
        .ok_or_else(|| "GigaAM не вернула результат распознавания.".into())
}

fn model_path(root: &Path, file: &str) -> Option<String> {
    Some(root.join(file).to_string_lossy().into_owned())
}
