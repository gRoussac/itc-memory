use std::{collections::BTreeMap, env, time::Duration};

use anyhow::{Context, ensure};
use clap::{Args, ValueEnum};
use itc_memory_db::personal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{Kind, Status, Verification, name, record::valid_date, valid_text};

#[derive(Clone, Copy, Debug, Default, PartialEq, ValueEnum)]
enum SearchMode {
    #[default]
    Lexical,
    Semantic,
}

#[derive(Args, Debug)]
pub struct Filter {
    /// Search query. Optional in lexical mode.
    query: Option<String>,
    #[arg(long, value_enum, default_value_t)]
    mode: SearchMode,
    #[arg(long)]
    kind: Option<Kind>,
    #[arg(long)]
    status: Option<Status>,
    #[arg(long)]
    verification: Option<Verification>,
    #[arg(long)]
    tag: Option<String>,
    /// Find records with a link to or from this ID.
    #[arg(long)]
    related_to: Option<Uuid>,
    /// Filter the relation of that link, for example `contradicts`.
    #[arg(long, requires = "related_to")]
    relation: Option<String>,
    /// Explicitly include restricted records.
    #[arg(long)]
    include_restricted: bool,
    /// Keep records valid on this date (YYYY-MM-DD).
    #[arg(long)]
    as_of: Option<String>,
    #[arg(long, default_value_t = 20, value_parser = clap::value_parser!(i64).range(1..=200))]
    limit: i64,
    /// Use the previous page's `next_offset` to continue.
    #[arg(long, default_value_t = 0, value_parser = clap::value_parser!(i64).range(0..))]
    offset: i64,
}

#[derive(Args, Debug)]
pub struct ContextArgs {
    /// Optionally narrow the overview with a full-text query.
    query: Option<String>,
    #[arg(long)]
    kind: Option<Kind>,
    /// Show records valid on this date (YYYY-MM-DD); defaults to today.
    #[arg(long)]
    as_of: Option<String>,
    #[arg(long, default_value_t = 25, value_parser = clap::value_parser!(i64).range(1..=500))]
    limit: i64,
    /// Maximum JSON output size in bytes, excluding the final newline.
    #[arg(long, default_value_t = 32_000, value_parser = clap::value_parser!(u32).range(512..=1_000_000))]
    max_bytes: u32,
}

#[derive(Serialize)]
struct Overview {
    groups: BTreeMap<String, Vec<Value>>,
    returned: usize,
    truncated: bool,
}

pub async fn search(pool: &PgPool, filter: Filter, follow_ups: bool) -> anyhow::Result<Value> {
    validate_filters(filter.query.as_deref(), filter.as_of.as_deref())?;
    let semantic = filter.mode == SearchMode::Semantic;
    ensure!(
        !semantic || filter.query.is_some(),
        "semantic search requires a query"
    );
    let (page_limit, offset) = (filter.limit, filter.offset);
    let limit = usize::try_from(page_limit)?;
    let query = personal::Filter {
        query: if semantic { None } else { filter.query.clone() },
        kind: filter.kind.as_ref().map(name),
        status: filter.status.as_ref().map(name),
        tag: filter.tag,
        include_restricted: filter.include_restricted,
        follow_ups,
        related_to: filter.related_to,
        relation: filter.relation,
        verification: filter.verification.as_ref().map(name),
        context: false,
        as_of: filter.as_of,
        limit: (!semantic).then_some(page_limit + 1),
        offset: if semantic { 0 } else { offset },
    };
    let mut rows = personal::search(pool, &query).await?;
    if let Some(text) = filter.query.as_deref().filter(|_| semantic) {
        rows = semantic_rank(text, rows).await?;
        rows = rows
            .into_iter()
            .skip(usize::try_from(offset)?)
            .take(limit + 1)
            .collect();
    }
    let next_offset = (rows.len() > limit).then_some(offset.saturating_add(page_limit));
    rows.truncate(limit);
    Ok(json!({"records": rows, "next_offset": next_offset}))
}

pub async fn context(pool: &PgPool, args: ContextArgs) -> anyhow::Result<Value> {
    validate_filters(args.query.as_deref(), args.as_of.as_deref())?;
    let rows = personal::search(
        pool,
        &personal::Filter {
            query: args.query,
            kind: args.kind.as_ref().map(name),
            status: Some(name(&Status::Active)),
            tag: None,
            include_restricted: false,
            follow_ups: false,
            related_to: None,
            relation: None,
            verification: None,
            context: true,
            as_of: args.as_of,
            limit: Some(args.limit + 1),
            offset: 0,
        },
    )
    .await?;
    let limit = usize::try_from(args.limit)?;
    let has_more = rows.len() > limit;
    let mut overview = Overview {
        groups: BTreeMap::new(),
        returned: 0,
        truncated: false,
    };
    let mut dropped = false;
    for row in rows.into_iter().take(limit) {
        let kind = row["kind"]
            .as_str()
            .context("missing record kind")?
            .to_owned();
        overview.groups.entry(kind.clone()).or_default().push(row);
        overview.returned += 1;
        if serde_json::to_vec_pretty(&overview)?.len() > usize::try_from(args.max_bytes)? {
            let group = overview
                .groups
                .get_mut(&kind)
                .context("missing context group")?;
            group.pop();
            if group.is_empty() {
                overview.groups.remove(&kind);
            }
            overview.returned -= 1;
            dropped = true;
        }
    }
    overview.truncated = dropped || has_more;
    Ok(serde_json::to_value(overview)?)
}

fn validate_filters(query: Option<&str>, as_of: Option<&str>) -> anyhow::Result<()> {
    ensure!(
        query.is_none_or(|value| valid_text(value, 1024)),
        "query must be nonblank and at most 1024 bytes"
    );
    ensure!(
        as_of.is_none_or(valid_date),
        "--as-of must be a valid YYYY-MM-DD date"
    );
    Ok(())
}

#[derive(Deserialize)]
struct Embeddings {
    embeddings: Vec<Vec<f64>>,
}

async fn semantic_rank(query: &str, rows: Vec<Value>) -> anyhow::Result<Vec<Value>> {
    if rows.is_empty() {
        return Ok(rows);
    }
    let port = env::var("ITC_MEMORY_EMBEDDING_PORT")
        .unwrap_or_else(|_| "11434".to_owned())
        .parse::<u16>()
        .context("invalid local embedding port")?;
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(60))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()?;
    let url = format!("http://127.0.0.1:{port}/api/embed");
    let query_vectors = embed(&client, &url, &[format!("search_query: {query}")]).await?;
    let mut ranked = Vec::with_capacity(rows.len());
    for batch in rows.chunks(16) {
        let texts: Vec<String> = batch
            .iter()
            .map(|row| {
                format!(
                    "search_document: {}\n{}",
                    row["title"].as_str().unwrap_or_default(),
                    row["body"].as_str().unwrap_or_default()
                )
            })
            .collect();
        let embeddings = embed(&client, &url, &texts).await?;
        for (row, embedding) in batch.iter().zip(embeddings) {
            ranked.push((cosine(&query_vectors[0], &embedding)?, row));
        }
    }
    ranked.sort_by(|(left, _), (right, _)| right.total_cmp(left));
    Ok(ranked
        .into_iter()
        .map(|(score, row)| {
            let mut row = row.clone();
            row["similarity"] = json!(score);
            row
        })
        .collect())
}

async fn embed(
    client: &reqwest::Client,
    url: &str,
    texts: &[String],
) -> anyhow::Result<Vec<Vec<f64>>> {
    let response: Embeddings = client
        .post(url)
        .json(&json!({"model": "nomic-embed-text", "input": texts}))
        .send()
        .await
        .context("connect to local Ollama for semantic search")?
        .error_for_status()
        .context(
            "local Ollama rejected the embedding request; check that nomic-embed-text is installed",
        )?
        .json()
        .await
        .context("decode local embedding response")?;
    ensure!(
        response.embeddings.len() == texts.len(),
        "embedding service returned the wrong number of vectors"
    );
    Ok(response.embeddings)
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
