use std::{env, time::Duration};

use anyhow::{Context, ensure};
use itc_memory_db::personal::{self, RevisionKey};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

const MODEL: &str = "nomic-embed-text:latest";

struct Ollama {
    client: reqwest::Client,
    origin: String,
}

#[derive(Deserialize)]
struct Models {
    models: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    name: String,
    digest: String,
}

#[derive(Deserialize)]
struct Embeddings {
    embeddings: Vec<Vec<f64>>,
}

impl Ollama {
    fn new() -> anyhow::Result<Self> {
        let port = env::var("ITC_MEMORY_EMBEDDING_PORT")
            .unwrap_or_else(|_| "11434".to_owned())
            .parse::<u16>()
            .context("invalid local embedding port")?;
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(2))
            .timeout(Duration::from_secs(60))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
            .build()?;
        Ok(Self {
            client,
            origin: format!("http://127.0.0.1:{port}"),
        })
    }

    async fn cache_key(&self) -> anyhow::Result<String> {
        let models: Models = self
            .client
            .get(format!("{}/api/tags", self.origin))
            .send()
            .await
            .context("connect to local Ollama for semantic search")?
            .error_for_status()
            .context("list local Ollama models")?
            .json()
            .await
            .context("decode local Ollama model list")?;
        let model = models
            .models
            .into_iter()
            .find(|model| model.name == MODEL)
            .context("install nomic-embed-text locally to use semantic search")?;
        ensure!(
            !model.digest.is_empty(),
            "local embedding model has no digest"
        );
        Ok(format!("search-document-v1:{MODEL}:{}", model.digest))
    }

    async fn embed(&self, texts: &[String]) -> anyhow::Result<Vec<Vec<f64>>> {
        let response: Embeddings = self
            .client
            .post(format!("{}/api/embed", self.origin))
            .json(&json!({"model": MODEL, "input": texts}))
            .send()
            .await
            .context("connect to local Ollama for semantic search")?
            .error_for_status()
            .context("local Ollama rejected the embedding request")?
            .json()
            .await
            .context("decode local embedding response")?;
        ensure!(
            response.embeddings.len() == texts.len(),
            "embedding service returned the wrong number of vectors"
        );
        Ok(response.embeddings)
    }
}

fn revision_key(row: &Value) -> anyhow::Result<RevisionKey> {
    let id = Uuid::parse_str(row["id"].as_str().context("missing record ID")?)?;
    let version = i32::try_from(
        row["version"]
            .as_i64()
            .context("missing revision version")?,
    )?;
    Ok((id, version))
}

pub async fn semantic_rank(
    pool: &PgPool,
    query: &str,
    rows: Vec<Value>,
) -> anyhow::Result<Vec<Value>> {
    if rows.is_empty() {
        return Ok(rows);
    }
    let ollama = Ollama::new()?;
    let model_key = ollama.cache_key().await?;
    let query_vectors = ollama.embed(&[format!("search_query: {query}")]).await?;
    let query_vector = &query_vectors[0];
    let keys = rows
        .iter()
        .map(revision_key)
        .collect::<anyhow::Result<Vec<_>>>()?;
    let mut vectors = personal::cached_embeddings(pool, &keys, &model_key).await?;
    let missing: Vec<_> = keys
        .iter()
        .copied()
        .zip(&rows)
        .filter(|(key, _)| {
            vectors
                .get(key)
                .is_none_or(|vector| cosine(query_vector, vector).is_err())
        })
        .collect();
    let mut fresh = Vec::with_capacity(missing.len());
    for batch in missing.chunks(16) {
        let texts: Vec<_> = batch
            .iter()
            .map(|(_, row)| {
                format!(
                    "search_document: {}\n{}",
                    row["title"].as_str().unwrap_or_default(),
                    row["body"].as_str().unwrap_or_default()
                )
            })
            .collect();
        let embeddings = ollama.embed(&texts).await?;
        for ((key, _), embedding) in batch.iter().zip(embeddings) {
            cosine(query_vector, &embedding)?;
            fresh.push((*key, embedding));
        }
    }
    ensure!(
        ollama.cache_key().await? == model_key,
        "local embedding model changed during search; rerun the query"
    );
    for (key, vector) in fresh {
        personal::cache_embedding(pool, key, &model_key, &vector).await?;
        vectors.insert(key, vector);
    }
    let mut ranked = Vec::with_capacity(rows.len());
    for (key, mut row) in keys.into_iter().zip(rows) {
        let vector = vectors
            .get(&key)
            .context("missing embedding for a ranked revision")?;
        let score = cosine(query_vector, vector)?;
        row["similarity"] = json!(score);
        ranked.push((score, row));
    }
    ranked.sort_by(|(left, _), (right, _)| right.total_cmp(left));
    Ok(ranked.into_iter().map(|(_, row)| row).collect())
}

fn cosine(left: &[f64], right: &[f64]) -> anyhow::Result<f64> {
    ensure!(
        !left.is_empty() && left.len() == right.len(),
        "embedding dimensions do not match"
    );
    let (mut dot, mut left_squared, mut right_squared) = (0., 0., 0.);
    for (&a, &b) in left.iter().zip(right) {
        dot = a.mul_add(b, dot);
        left_squared = a.mul_add(a, left_squared);
        right_squared = b.mul_add(b, right_squared);
    }
    let score = dot / (left_squared.sqrt() * right_squared.sqrt());
    ensure!(
        score.is_finite(),
        "embedding service returned an invalid vector"
    );
    Ok(score.clamp(-1., 1.))
}
