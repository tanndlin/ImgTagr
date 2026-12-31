use std::{
    error::Error,
    path::{Path, PathBuf},
    sync::Mutex,
};

use futures_util::StreamExt;
use ort::{
    environment::Environment,
    session::{Session, builder::GraphOptimizationLevel},
};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;

const REPO_URL: &str = "https://huggingface.co/immich-app/ViT-B-16-SigLIP2__webli/resolve/5f3fc29104ebcf51e9d893af57604badd51a3ea6";

pub type BoxError = Box<dyn Error + Send + Sync>;

pub struct ModelFile {
    pub name: &'static str,
    pub remote_path: &'static str,
    pub sha256: &'static str,
}

/// Where the file is in `dir`, downloading it first if it isn't there yet.
pub async fn fetch(dir: &Path, file: &ModelFile) -> Result<PathBuf, BoxError> {
    let path = dir.join(file.name);
    if !tokio::fs::try_exists(&path).await? {
        download(dir, &path, file).await?;
    }

    Ok(path)
}

async fn download(dir: &Path, path: &Path, file: &ModelFile) -> Result<(), BoxError> {
    tracing::info!("downloading {}", file.name);
    tokio::fs::create_dir_all(dir).await?;
    let partial = path.with_extension("partial");
    let mut out = tokio::fs::File::create(&partial).await?;
    let mut hasher = Sha256::new();
    let mut body = reqwest::get(format!("{REPO_URL}/{}", file.remote_path))
        .await?
        .error_for_status()?
        .bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        out.write_all(&chunk).await?;
    }

    out.sync_all().await?;
    drop(out);

    let sha256 = hex::encode(hasher.finalize());
    if sha256 != file.sha256 {
        return Err(format!("{} has unexpected sha256 {sha256}", file.name).into());
    }

    tokio::fs::rename(&partial, path).await?;
    Ok(())
}

/// ONNX Runtime allows one environment per process, so every model shares it.
fn environment() -> Result<Environment, BoxError> {
    static SHARED: Mutex<Option<Environment>> = Mutex::new(None);
    let mut shared = SHARED.lock().map_err(|e| e.to_string())?;
    if let Some(environment) = &*shared {
        return Ok(environment.clone());
    }

    let environment = ort::init().with_telemetry(false).build()?;
    Ok(shared.insert(environment).clone())
}

/// Uses half the cores so models don't starve requests.
pub fn open_session(path: &Path) -> Result<Session, BoxError> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
    let mut builder = Session::builder(&environment()?)
        .map_err(|e| e.to_string())?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| e.to_string())?
        .with_intra_threads(threads)
        .map_err(|e| e.to_string())?;
    Ok(builder.commit_from_file(path).map_err(|e| e.to_string())?)
}

pub fn normalize(vector: &[f32]) -> Vec<f32> {
    let length = dot(vector, vector).sqrt();
    vector.iter().map(|x| x / length).collect()
}

/// Cosine similarity, given vectors from `normalize`.
pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}
