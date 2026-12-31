use std::{
    collections::HashSet,
    error::Error,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use futures_util::StreamExt;
use image::{DynamicImage, imageops::FilterType};
use object_store::{ObjectStoreExt, path::Path as StorePath};
use ort::{
    session::{Session, builder::GraphOptimizationLevel},
    value::Tensor,
};
use sha2::{Digest, Sha256};
use sqlx::PgPool;
use tokio::{io::AsyncWriteExt, time::timeout};
use uuid::Uuid;

use crate::{AppState, error::ApiError};

const MODEL: &str = "ViT-B-16-SigLIP2__webli";
const MODEL_URL: &str = "https://huggingface.co/immich-app/ViT-B-16-SigLIP2__webli/resolve/5f3fc29104ebcf51e9d893af57604badd51a3ea6/visual/model.onnx";
const MODEL_SHA256: &str = "fee10c729875dd203d94f396ac3d664e301d39c977ef6d92e7f467a2a716f0b0";
const INPUT_SIZE: u32 = 224;

const BATCH: i64 = 32;
const RETRY_DELAY: Duration = Duration::from_secs(60);
const UNLOAD_AFTER: Duration = Duration::from_secs(300);

type BoxError = Box<dyn Error + Send + Sync>;
type Model = Arc<Mutex<Session>>;

/// Embeds every image that has no vector from the current model, then waits for uploads.
pub fn spawn_worker(state: AppState, model_dir: PathBuf) {
    tokio::spawn(async move {
        let mut model = None;
        let mut unreadable = HashSet::new();
        loop {
            if let Err(err) = embed_pending(&state, &model_dir, &mut model, &mut unreadable).await {
                tracing::warn!("embedding images failed, retrying soon: {err}");
                tokio::time::sleep(RETRY_DELAY).await;
                continue;
            }

            if timeout(UNLOAD_AFTER, state.embed_wake.notified())
                .await
                .is_err()
            {
                model = None;
                state.embed_wake.notified().await;
            }
        }
    });
}

async fn embed_pending(
    state: &AppState,
    model_dir: &Path,
    model: &mut Option<Model>,
    unreadable: &mut HashSet<Uuid>,
) -> Result<(), BoxError> {
    let started = Instant::now();
    let mut count = 0;
    loop {
        let skip: Vec<Uuid> = unreadable.iter().copied().collect();
        let pending: Vec<(Uuid, String)> = sqlx::query_as(
            "SELECT id, thumbnail_key FROM images
             WHERE NOT EXISTS (SELECT 1 FROM image_embeddings
                               WHERE image_id = images.id AND model = $1)
               AND id <> ALL($2)
             ORDER BY created_at DESC LIMIT $3",
        )
        .bind(MODEL)
        .bind(skip)
        .bind(BATCH)
        .fetch_all(&state.pool)
        .await?;

        if pending.is_empty() {
            if count > 0 {
                tracing::info!("embedded {count} images in {:.1?}", started.elapsed());
            }

            return Ok(());
        }

        let loaded = match model {
            Some(loaded) => loaded.clone(),
            None => model.insert(load_model(model_dir).await?).clone(),
        };

        for (id, thumbnail_key) in pending {
            let thumbnail = match state.store.get(&StorePath::from(thumbnail_key)).await {
                Ok(found) => found.bytes().await?,
                Err(object_store::Error::NotFound { path, .. }) => {
                    tracing::warn!("can't embed image {id}: {path} is missing");
                    unreadable.insert(id);
                    continue;
                }
                Err(err) => return Err(err.into()),
            };

            let session = loaded.clone();
            let embedded = tokio::task::spawn_blocking(move || {
                let img = image::load_from_memory(&thumbnail)?;
                let mut session = session.lock().map_err(|e| e.to_string())?;
                embed(&mut session, &img)
            })
            .await?;

            match embedded {
                Ok(embedding) => {
                    save(&state.pool, id, &embedding).await?;
                    count += 1;
                }
                Err(err) => {
                    tracing::warn!("can't embed image {id}: {err}");
                    unreadable.insert(id);
                }
            }
        }
    }
}

/// Selects from `images` so an image deleted in the meantime is ignored.
async fn save(pool: &PgPool, image_id: Uuid, embedding: &[f32]) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO image_embeddings (image_id, model, embedding)
         SELECT id, $2, $3 FROM images WHERE id = $1
         ON CONFLICT (image_id) DO UPDATE
         SET model = EXCLUDED.model, embedding = EXCLUDED.embedding, created_at = now()",
    )
    .bind(image_id)
    .bind(MODEL)
    .bind(embedding)
    .execute(pool)
    .await?;
    Ok(())
}

async fn load_model(dir: &Path) -> Result<Model, BoxError> {
    let path = dir.join(format!("{MODEL}.onnx"));
    if !tokio::fs::try_exists(&path).await? {
        download_model(dir, &path).await?;
    }

    let session = tokio::task::spawn_blocking(move || open_session(&path)).await??;
    Ok(Arc::new(Mutex::new(session)))
}

async fn download_model(dir: &Path, path: &Path) -> Result<(), BoxError> {
    tracing::info!("downloading {MODEL}");
    tokio::fs::create_dir_all(dir).await?;
    let partial = path.with_extension("partial");
    let mut file = tokio::fs::File::create(&partial).await?;
    let mut hasher = Sha256::new();
    let mut body = reqwest::get(MODEL_URL)
        .await?
        .error_for_status()?
        .bytes_stream();
    while let Some(chunk) = body.next().await {
        let chunk = chunk?;
        hasher.update(&chunk);
        file.write_all(&chunk).await?;
    }

    file.sync_all().await?;
    drop(file);

    let sha256 = hex::encode(hasher.finalize());
    if sha256 != MODEL_SHA256 {
        return Err(format!("downloaded model has unexpected sha256 {sha256}").into());
    }

    tokio::fs::rename(&partial, path).await?;
    Ok(())
}

/// Uses half the cores so a backfill doesn't starve requests.
fn open_session(path: &Path) -> Result<Session, BoxError> {
    let threads = std::thread::available_parallelism().map_or(1, |n| n.get().div_ceil(2));
    let environment = ort::init().with_telemetry(false).build()?;
    let mut builder = Session::builder(&environment)
        .map_err(|e| e.to_string())?
        .with_optimization_level(GraphOptimizationLevel::Level3)
        .map_err(|e| e.to_string())?
        .with_intra_threads(threads)
        .map_err(|e| e.to_string())?;
    Ok(builder.commit_from_file(path).map_err(|e| e.to_string())?)
}

fn embed(session: &mut Session, img: &DynamicImage) -> Result<Vec<f32>, BoxError> {
    let size = INPUT_SIZE as usize;
    let input = Tensor::from_array(([1, 3, size, size], pixels(img)))?;
    let outputs = session.run(ort::inputs![input])?;
    let (_, embedding) = outputs[0].try_extract_tensor::<f32>()?;
    Ok(normalize(embedding))
}

/// SigLIP2's input: squashed to a square, scaled to -1..1, one colour plane after another.
fn pixels(img: &DynamicImage) -> Vec<f32> {
    let rgb = img
        .resize_exact(INPUT_SIZE, INPUT_SIZE, FilterType::CatmullRom)
        .to_rgb8();
    (0..3)
        .flat_map(|channel| {
            rgb.pixels()
                .map(move |p| f32::from(p[channel]) / 127.5 - 1.0)
        })
        .collect()
}

fn normalize(vector: &[f32]) -> Vec<f32> {
    let length = dot(vector, vector).sqrt();
    vector.iter().map(|x| x / length).collect()
}

/// Cosine similarity, since stored vectors have length 1.
fn dot(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// The profile's images closest to `image_id`, best first. None if it has no embedding yet.
pub async fn nearest(
    pool: &PgPool,
    profile_id: Uuid,
    image_id: Uuid,
    limit: usize,
) -> Result<Option<Vec<(Uuid, f32)>>, ApiError> {
    let mut embeddings: Vec<(Uuid, Vec<f32>)> = sqlx::query_as(
        "SELECT e.image_id, e.embedding
         FROM image_embeddings e JOIN images i ON i.id = e.image_id
         WHERE i.profile_id = $1 AND e.model = $2",
    )
    .bind(profile_id)
    .bind(MODEL)
    .fetch_all(pool)
    .await?;

    let Some(index) = embeddings.iter().position(|(id, _)| *id == image_id) else {
        return Ok(None);
    };
    let (_, target) = embeddings.swap_remove(index);
    Ok(Some(rank(&target, &embeddings, limit)))
}

fn rank(target: &[f32], embeddings: &[(Uuid, Vec<f32>)], limit: usize) -> Vec<(Uuid, f32)> {
    let mut scored: Vec<(Uuid, f32)> = embeddings
        .iter()
        .map(|(id, embedding)| (*id, dot(target, embedding)))
        .collect();
    scored.sort_by(|a, b| b.1.total_cmp(&a.1));
    scored.truncate(limit);
    scored
}

#[cfg(test)]
mod tests {
    use image::{DynamicImage, Rgb, RgbImage};
    use uuid::Uuid;

    use super::{INPUT_SIZE, normalize, pixels, rank};

    #[test]
    fn pixels_are_planar_and_scaled() {
        let img = DynamicImage::from(RgbImage::from_pixel(40, 20, Rgb([255, 0, 255])));
        let pixels = pixels(&img);
        let plane = (INPUT_SIZE * INPUT_SIZE) as usize;
        assert_eq!(pixels.len(), plane * 3);
        assert!(pixels[..plane].iter().all(|&x| x == 1.0));
        assert!(pixels[plane..plane * 2].iter().all(|&x| x == -1.0));
        assert!(pixels[plane * 2..].iter().all(|&x| x == 1.0));
    }

    #[test]
    fn ranks_by_direction_not_length() {
        let near = (Uuid::from_u128(1), normalize(&[10.0, 1.0]));
        let far = (Uuid::from_u128(2), normalize(&[0.0, 1.0]));
        let opposite = (Uuid::from_u128(3), normalize(&[-1.0, 0.0]));
        let ranked = rank(&[1.0, 0.0], &[opposite, far.clone(), near.clone()], 2);
        let ids: Vec<Uuid> = ranked.into_iter().map(|(id, _)| id).collect();
        assert_eq!(ids, [near.0, far.0]);
    }
}
