use std::{
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

use ort::{session::Session, value::Tensor};
use tokenizers::{EncodeOptions, Tokenizer};

use crate::{
    error::ApiError,
    models::{self, BoxError, ModelFile, normalize},
};

const MODEL: ModelFile = ModelFile {
    name: "ViT-B-16-SigLIP2__webli-text.onnx",
    remote_path: "textual/model.onnx",
    sha256: "fc9991b415d7d0fac7ed540e875fd08a647c8a1abba99f12542531b004c4b68f",
};
const TOKENIZER: ModelFile = ModelFile {
    name: "ViT-B-16-SigLIP2__webli-tokenizer.json",
    remote_path: "textual/tokenizer.json",
    sha256: "220c63d496e0c14e63eb656c91e0215e926202e4c74b1f089e09f1920d779b04",
};

const TOKENS: usize = 64;
const PAD: i32 = 0;
const EOS: i32 = 1;

const RETRY_DELAY: Duration = Duration::from_secs(60);
const UNLOAD_AFTER: Duration = Duration::from_secs(300);

struct Files {
    model: PathBuf,
    tokenizer: PathBuf,
}

struct Loaded {
    session: Session,
    tokenizer: Tokenizer,
    last_used: Instant,
}

/// Turns text into vectors comparable with the image embeddings.
#[derive(Default)]
pub struct TextEncoder {
    files: OnceLock<Files>,
    loaded: Mutex<Option<Loaded>>,
}

impl TextEncoder {
    /// Downloads the model in the background; it's only in memory while searches are being made.
    pub fn start(model_dir: PathBuf) -> Arc<Self> {
        let encoder = Arc::new(Self::default());
        let worker = encoder.clone();
        tokio::spawn(async move {
            loop {
                match fetch_files(&model_dir).await {
                    Ok(files) => {
                        let _ = worker.files.set(files);
                        break;
                    }
                    Err(err) => {
                        tracing::warn!("fetching the text model failed, retrying soon: {err}");
                        tokio::time::sleep(RETRY_DELAY).await;
                    }
                }
            }

            loop {
                tokio::time::sleep(RETRY_DELAY).await;
                worker.unload_idle();
            }
        });
        encoder
    }

    /// Blocked while a search is running, in which case it isn't idle.
    fn unload_idle(&self) {
        if let Ok(mut loaded) = self.loaded.try_lock() {
            loaded.take_if(|l| l.last_used.elapsed() > UNLOAD_AFTER);
        }
    }

    pub async fn embed(self: Arc<Self>, text: String) -> Result<Vec<f32>, ApiError> {
        if self.files.get().is_none() {
            return Err(ApiError::unavailable(
                "smart search is still downloading its model, try again in a few minutes",
            ));
        }

        tokio::task::spawn_blocking(move || self.embed_blocking(&text))
            .await?
            .map_err(|e| ApiError::Internal(format!("embedding text: {e}")))
    }

    fn embed_blocking(&self, text: &str) -> Result<Vec<f32>, BoxError> {
        let files = self.files.get().ok_or("text model isn't downloaded")?;
        let mut slot = self.loaded.lock().map_err(|e| e.to_string())?;
        let loaded = match &mut *slot {
            Some(loaded) => loaded,
            empty => empty.insert(load(files)?),
        };
        loaded.last_used = Instant::now();

        let input = Tensor::from_array(([1, TOKENS], tokenize(&loaded.tokenizer, text)?))?;
        let outputs = loaded.session.run(ort::inputs![input])?;
        let (_, embedding) = outputs[0].try_extract_tensor::<f32>()?;
        Ok(normalize(embedding))
    }
}

async fn fetch_files(model_dir: &Path) -> Result<Files, BoxError> {
    Ok(Files {
        tokenizer: models::fetch(model_dir, &TOKENIZER).await?,
        model: models::fetch(model_dir, &MODEL).await?,
    })
}

fn load(files: &Files) -> Result<Loaded, BoxError> {
    let started = Instant::now();
    let loaded = Loaded {
        session: models::open_session(&files.model)?,
        tokenizer: tokenizers::from_file(&files.tokenizer).map_err(|e| e.to_string())?,
        last_used: Instant::now(),
    };
    tracing::info!("loaded the text model in {:.1?}", started.elapsed());
    Ok(loaded)
}

fn tokenize(tokenizer: &Tokenizer, text: &str) -> Result<Vec<i32>, BoxError> {
    let encodings = tokenizer
        .encode(text, &EncodeOptions::default())
        .wait()
        .map_err(|e| e.to_string())?;
    let encoding = encodings.first().ok_or("no tokens")?;
    Ok(fit(encoding.ids().iter().map(|&id| id as i32).collect()))
}

/// The model takes exactly `TOKENS` tokens and expects an end marker after the text.
fn fit(mut ids: Vec<i32>) -> Vec<i32> {
    if ids.len() > TOKENS {
        ids.truncate(TOKENS - 1);
        ids.push(EOS);
    }

    ids.resize(TOKENS, PAD);
    ids
}

/// `SigLIP2` was trained on lowercase text without punctuation.
pub fn clean(text: &str) -> String {
    let text = text.replace(|c: char| c.is_ascii_punctuation(), "");
    let words: Vec<&str> = text.split_whitespace().collect();
    words.join(" ").to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::{EOS, PAD, TOKENS, clean, fit};

    #[test]
    fn clean_strips_punctuation_case_and_spacing() {
        assert_eq!(clean("  A Dog's\tball - RED! "), "a dogs ball red");
        assert_eq!(clean("Été à Paris"), "été à paris");
        assert_eq!(clean("?!"), "");
    }

    #[test]
    fn tokens_are_padded_or_cut_to_length() {
        let short = fit(vec![5, 6, EOS]);
        assert_eq!(short.len(), TOKENS);
        assert_eq!(short[..4], [5, 6, EOS, PAD]);

        let long = fit(vec![5; TOKENS + 10]);
        assert_eq!(long.len(), TOKENS);
        assert_eq!(long[TOKENS - 2..], [5, EOS]);
    }
}
