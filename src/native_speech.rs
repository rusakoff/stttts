use crate::{microphone, model_download};
use sherpa_onnx::{
    GenerationConfig, OfflineModelConfig, OfflineNemoEncDecCtcModelConfig, OfflineRecognizer,
    OfflineRecognizerConfig, OfflineTts, OfflineTtsConfig, OfflineTtsKokoroModelConfig,
    OfflineTtsModelConfig,
};
use std::fs::{self, File};
use std::io::Cursor;
use std::path::Path;

mod loudness;

pub const GIGAAM: &str = "models/gigaam";
pub const KOKORO: &str = "models/kokoro-multi-lang-v1_0";
const INPUT_RATE: i32 = microphone::WAV_RATE as i32;
const OUTPUT_RATE: u32 = 22_050;

pub fn kokoro_ready(model: &Path) -> bool {
    const MODEL_BYTES: u64 = 325_560_556;
    if !model
        .join("model.onnx")
        .metadata()
        .is_ok_and(|info| info.is_file() && info.len() == MODEL_BYTES)
    {
        return false;
    }
    [
        "voices.bin",
        "tokens.txt",
        "lexicon-us-en.txt",
        "espeak-ng-data/en_dict",
        "espeak-ng-data/phontab",
        "espeak-ng-data/phondata",
        "espeak-ng-data/phonindex",
    ]
    .iter()
    .all(|file| model.join(file).is_file())
}

pub fn download_kokoro(
    model: &Path,
    progress: impl Fn(&str, Option<u8>),
) -> Result<OfflineTts, String> {
    const ARCHIVE_SIZE: u64 = 349_886_476;
    const ARCHIVE_NAME: &str = "kokoro-multi-lang-v1_0.tar.bz2";
    const ARCHIVE_URL: &str = concat!(
        "https://github.com/k2-fsa/sherpa-onnx/releases/download/tts-models/",
        "kokoro-multi-lang-v1_0.tar.bz2"
    );
    const ARCHIVE_SHA256: &str = "60703707bc05ccd48d60e1eb723f38b07d6e474795a0b6a588d7220400e0f7a4";

    let models = model.parent().expect("models directory");
    fs::create_dir_all(models).map_err(kokoro_error)?;
    let staging = tempfile::tempdir_in(models).map_err(kokoro_error)?;
    let archive = staging.path().join(ARCHIVE_NAME);
    let mut previous = 0;
    progress("kokoro", Some(0));
    model_download::file(
        &model_download::client()?,
        ARCHIVE_URL,
        &archive,
        ARCHIVE_SIZE,
        ARCHIVE_SHA256,
        |received| {
            let percent = (received * 100 / ARCHIVE_SIZE) as u8;
            if percent != previous {
                previous = percent;
                progress("kokoro", Some(percent));
            }
        },
    )?;
    progress("unpack", None);
    let input = File::open(archive).map_err(kokoro_error)?;
    let mut archive = tar::Archive::new(bzip2::read::BzDecoder::new(input));
    archive.set_preserve_permissions(false);
    archive.set_unpack_xattrs(false);
    archive.unpack(staging.path()).map_err(kokoro_error)?;
    let unpacked = staging
        .path()
        .join(model.file_name().expect("Kokoro model name"));
    let backup = staging.path().join("previous-model");
    if model.exists() {
        fs::rename(model, &backup).map_err(kokoro_error)?;
    }

    // eSpeak keeps the dictionary directory open for use during synthesis.
    // Initialize with the installed path so the model can outlive staging.
    let install = || {
        fs::rename(&unpacked, model).map_err(kokoro_error)?;
        progress("kokoro_check", None);
        let tts = load_kokoro(model)?;
        kokoro_audio(&tts, "Hello! We ran 2 tests.")?;
        Ok(tts)
    };
    match install() {
        Ok(tts) => Ok(tts),
        Err(error) => {
            let restore: std::io::Result<()> = (|| {
                if model.exists() {
                    fs::rename(model, &unpacked)?;
                }
                if backup.exists() {
                    fs::rename(&backup, model)?;
                }
                Ok(())
            })();
            if let Err(restore_error) = restore {
                let path = staging.keep();
                return Err(kokoro_error(format!(
                    "{error}. Не удалось восстановить файлы из {} ({restore_error}).",
                    path.display()
                )));
            }
            Err(error)
        }
    }
}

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

pub fn load_kokoro(model: &Path) -> Result<OfflineTts, String> {
    if !kokoro_ready(model) {
        return Err("Проверьте файлы модели Kokoro.".into());
    }
    let config = OfflineTtsConfig {
        model: OfflineTtsModelConfig {
            kokoro: OfflineTtsKokoroModelConfig {
                model: model_path(model, "model.onnx"),
                voices: model_path(model, "voices.bin"),
                tokens: model_path(model, "tokens.txt"),
                data_dir: model_path(model, "espeak-ng-data"),
                lexicon: model_path(model, "lexicon-us-en.txt"),
                ..Default::default()
            },
            num_threads: std::thread::available_parallelism().map_or(1, |n| n.get().min(4)) as i32,
            provider: Some("cpu".into()),
            ..Default::default()
        },
        max_num_sentences: 1,
        silence_scale: 0.2,
        ..Default::default()
    };
    OfflineTts::create(&config).ok_or_else(|| "Проверьте файлы модели Kokoro.".into())
}

pub fn kokoro_audio(tts: &OfflineTts, text: &str) -> Result<Vec<u8>, String> {
    if text.contains('\0') {
        return Err("Проверьте текст для озвучивания.".into());
    }
    let mut samples = Vec::new();
    let config = GenerationConfig {
        sid: 3,
        ..Default::default()
    }; // af_heart
    for chunk in english_chunks(text) {
        let audio = tts
            .generate_with_config::<fn(&[f32], f32) -> bool>(chunk, &config, None)
            .ok_or_else(|| "Kokoro не удалось озвучить текст.".to_owned())?;
        let block = audio.samples();
        if block.is_empty()
            || block.iter().any(|sample| !sample.is_finite())
            || audio.sample_rate() <= 0
        {
            return Err("В ответе нет текста для озвучивания Kokoro.".into());
        }
        let mut resampled = loudness::resample(block, audio.sample_rate() as u32, OUTPUT_RATE);
        loudness::normalize(&mut resampled, OUTPUT_RATE);
        samples.extend(
            resampled
                .iter()
                .map(|value| (value * 32_768.0).round_ties_even() as i16),
        );
    }
    Ok(microphone::pcm_wave_at(&samples, OUTPUT_RATE))
}

fn english_chunks(mut text: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        text = text.trim_start();
        if text.is_empty() {
            return None;
        }
        let Some((limit, _)) = text.char_indices().nth(360) else {
            return Some(std::mem::take(&mut text));
        };
        let cut = if text[limit..].starts_with(char::is_whitespace) {
            limit
        } else {
            text[..limit]
                .rfind(char::is_whitespace)
                .filter(|&cut| cut > 0)
                .unwrap_or(limit)
        };
        let (chunk, rest) = text.split_at(cut);
        text = rest;
        Some(chunk.trim_end())
    })
}

fn model_path(root: &Path, file: &str) -> Option<String> {
    Some(root.join(file).to_string_lossy().into_owned())
}

fn kokoro_error(error: impl std::fmt::Display) -> String {
    format!("Kokoro: {error}")
}
