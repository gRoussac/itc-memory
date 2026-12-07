//! PostgreSQL operations for structured memory records and their revisions.

use std::collections::HashMap;

use serde::Deserialize;
use serde_json::Value;
use sqlx::{PgPool, Postgres, Transaction, types::Json};
use thiserror::Error;
use uuid::Uuid;

/// A link from a revision to an existing record.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Link {
    /// The linked record.
    pub target: Uuid,
    /// The relationship between the records.
    pub relation: String,
}

/// The payload and links of a new revision.
pub struct Revision {
    /// The structured record data.
    pub data: Value,
    /// Optional event date in YYYY-MM-DD format.
    pub event_on: Option<String>,
    /// Optional due date in YYYY-MM-DD format.
    pub due_on: Option<String>,
    /// The full set of links for this revision.
    pub links: Vec<Link>,
}

/// Filters over current revisions or revisions valid on a specific date.
pub struct Filter {
    /// PostgreSQL web search query.
    pub query: Option<String>,
    /// Record type.
    pub kind: Option<String>,
    /// Record status.
    pub status: Option<String>,
    /// Exact tag.
    pub tag: Option<String>,
    /// Whether to include restricted records.
    pub include_restricted: bool,
    /// Whether to return only outstanding follow-ups.
    pub follow_ups: bool,
    /// Match a link to or from this ID.
    pub related_to: Option<Uuid>,
    /// Match a particular link relation.
    pub relation: Option<String>,
    /// Record verification status.
    pub verification: Option<String>,
    /// Whether to omit inferences in context retrieval.
    pub context: bool,
    /// Validity date in YYYY-MM-DD format.
    pub as_of: Option<String>,
    /// Page size, or no limit when ranking semantic candidates.
    pub limit: Option<i64>,
    /// Number of matching rows to skip.
    pub offset: i64,
}

/// Errors raised by memory operations.
#[derive(Debug, Error)]
pub enum Error {
    /// Record was not found.
    #[error("record not found")]
    NotFound,
    /// The current revision differs from the requested revision.
    #[error("record has changed; read its current version before revising")]
    Conflict,
    /// The revision failed validation.
    #[error("{0}")]
    Invalid(&'static str),
    /// The database could not complete the operation.
    #[error(transparent)]
    Database(#[from] sqlx::Error),
}

/// Creates a new record with its initial revision.
///
/// # Errors
/// Returns an error if the record cannot be stored.
pub async fn create(pool: &PgPool, kind: &str, record: &Revision) -> Result<Uuid, Error> {
    let mut tx = pool.begin().await?;
    let id = Uuid::new_v4();
    sqlx::query(query_sql!("personal/create.sql"))
        .bind(id)
        .bind(kind)
        .execute(&mut *tx)
        .await?;
    insert(&mut tx, id, 1, kind, record).await?;
    tx.commit().await?;
    Ok(id)
}

/// Saves a revision using the caller's expected version of the record.
///
/// # Errors
/// Returns an error if the record is missing, the version is stale, or the write fails.
pub async fn revise(
    pool: &PgPool,
    id: Uuid,
    version: i32,
    record: &Revision,
) -> Result<i32, Error> {
    let mut tx = pool.begin().await?;
    let kind: String = sqlx::query_scalar(query_sql!("personal/lock.sql"))
        .bind(id)
        .fetch_optional(&mut *tx)
        .await?
        .ok_or(Error::NotFound)?;
    let updated = sqlx::query(query_sql!("personal/close_revision.sql"))
        .bind(id)
        .bind(version)
        .execute(&mut *tx)
        .await?
        .rows_affected();
    if updated != 1 {
        return Err(Error::Conflict);
    }
    let next = version
        .checked_add(1)
        .ok_or(Error::Invalid("revision limit reached"))?;
    insert(&mut tx, id, next, &kind, record).await?;
    tx.commit().await?;
    Ok(next)
}

/// Fetches the current revision of an individual record.
///
/// # Errors
/// Returns an error if the record is missing or the query fails.
pub async fn show(pool: &PgPool, id: Uuid) -> Result<Value, Error> {
    let row: Json<Value> = sqlx::query_scalar(query_sql!("personal/show.sql"))
        .bind(id)
        .fetch_optional(pool)
        .await?
        .ok_or(Error::NotFound)?;
    Ok(row.0)
}

/// Fetches all revisions of an individual record.
///
/// # Errors
/// Returns an error if the record is missing or the query fails.
pub async fn history(pool: &PgPool, id: Uuid) -> Result<Vec<Value>, Error> {
    let rows = sqlx::query_scalar(query_sql!("personal/history.sql"))
        .bind(id)
        .fetch_all(pool)
        .await?;
    if rows.is_empty() {
        return Err(Error::NotFound);
    }
    Ok(unwrap_rows(rows))
}

/// Fetches all records and history, including restricted revisions.
///
/// # Errors
/// Returns an error if the query fails.
pub async fn export(pool: &PgPool) -> Result<Vec<Value>, Error> {
    let rows = sqlx::query_scalar(query_sql!("personal/export.sql"))
        .fetch_all(pool)
        .await?;
    Ok(unwrap_rows(rows))
}

/// Deletes a record, its history, and links to it.
///
/// # Errors
/// Returns an error if the record is missing or the delete fails.
pub async fn delete(pool: &PgPool, id: Uuid) -> Result<(), Error> {
    let rows = sqlx::query(query_sql!("personal/delete.sql"))
        .bind(id)
        .execute(pool)
        .await?
        .rows_affected();
    if rows == 0 {
        return Err(Error::NotFound);
    }
    Ok(())
}

/// Returns matching revisions with their record bodies.
///
/// # Errors
/// Returns an error if the search query fails.
pub async fn search(pool: &PgPool, filter: &Filter) -> Result<Vec<Value>, Error> {
    let rows = sqlx::query_scalar(query_sql!("personal/search.sql"))
        .bind(&filter.query)
        .bind(&filter.kind)
        .bind(&filter.status)
        .bind(&filter.tag)
        .bind(filter.include_restricted)
        .bind(filter.follow_ups)
        .bind(filter.related_to)
        .bind(&filter.relation)
        .bind(&filter.verification)
        .bind(filter.context)
        .bind(filter.limit)
        .bind(filter.offset)
        .bind(&filter.as_of)
        .fetch_all(pool)
        .await?;
    Ok(unwrap_rows(rows))
}

/// Identifier of a particular record revision.
pub type RevisionKey = (Uuid, i32);

/// Loads cached embeddings for the given revisions and model identity.
///
/// # Errors
/// Returns an error if the database query fails.
pub async fn cached_embeddings(
    pool: &PgPool,
    revisions: &[RevisionKey],
    model_key: &str,
) -> Result<HashMap<RevisionKey, Vec<f64>>, Error> {
    let (ids, versions): (Vec<_>, Vec<_>) = revisions.iter().copied().unzip();
    let rows: Vec<(Uuid, i32, Json<Vec<f64>>)> =
        sqlx::query_as(query_sql!("personal/cached_embeddings.sql"))
            .bind(ids)
            .bind(versions)
            .bind(model_key)
            .fetch_all(pool)
            .await?;
    Ok(rows
        .into_iter()
        .map(|(id, version, vector)| ((id, version), vector.0))
        .collect())
}

/// Stores a derived embedding without changing the revision's content or timestamps.
///
/// # Errors
/// Returns an error if the database update fails.
pub async fn cache_embedding(
    pool: &PgPool,
    (id, version): RevisionKey,
    model_key: &str,
    vector: &[f64],
) -> Result<(), Error> {
    sqlx::query(query_sql!("personal/cache_embedding.sql"))
        .bind(id)
        .bind(version)
        .bind(model_key)
        .bind(Json(vector))
        .execute(pool)
        .await?;
    Ok(())
}

fn unwrap_rows(rows: Vec<Json<Value>>) -> Vec<Value> {
    rows.into_iter().map(|row| row.0).collect()
}

async fn insert(
    tx: &mut Transaction<'_, Postgres>,
    id: Uuid,
    version: i32,
    kind: &str,
    record: &Revision,
) -> Result<(), Error> {
    if kind == "inference" && record.data["verification"] != "inferred" {
        return Err(Error::Invalid(
            "inference records require inferred verification",
        ));
    }
    if record.links.iter().any(|link| link.target == id) {
        return Err(Error::Invalid("a record cannot link to itself"));
    }
    sqlx::query(query_sql!("personal/insert_revision.sql"))
        .bind(id)
        .bind(version)
        .bind(Json(&record.data))
        .bind(&record.event_on)
        .bind(&record.due_on)
        .execute(&mut **tx)
        .await?;
    for link in &record.links {
        sqlx::query(query_sql!("personal/insert_link.sql"))
            .bind(id)
            .bind(version)
            .bind(link.target)
            .bind(&link.relation)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}
