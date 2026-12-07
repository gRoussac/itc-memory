use std::collections::BTreeMap;

use anyhow::{Context, ensure};
use clap::{Args, ValueEnum};
use itc_memory_db::personal;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use super::{
    Kind, Status, Verification, embedding::semantic_rank, name, record::valid_date, valid_text,
};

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
    /// Select the latest revision valid on this date (YYYY-MM-DD).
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
    /// Select revisions valid on this date (YYYY-MM-DD); otherwise show current context.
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
        rows = semantic_rank(pool, text, rows).await?;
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
    let page_size = args.limit + 1;
    let mut query = personal::Filter {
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
        limit: Some(page_size),
        offset: 0,
    };
    let limit = usize::try_from(args.limit)?;
    let max_bytes = usize::try_from(args.max_bytes)?;
    let mut overview = Overview {
        groups: BTreeMap::new(),
        returned: 0,
        truncated: false,
    };
    'pages: loop {
        let rows = personal::search(pool, &query).await?;
        let found = i64::try_from(rows.len())?;
        for row in rows {
            if overview.returned == limit {
                overview.truncated = true;
                break 'pages;
            }
            overview.try_add(row, max_bytes)?;
        }
        if found < page_size {
            break;
        }
        query.offset = query.offset.saturating_add(found);
    }
    Ok(serde_json::to_value(overview)?)
}

impl Overview {
    fn try_add(&mut self, row: Value, max_bytes: usize) -> anyhow::Result<()> {
        let kind = row["kind"]
            .as_str()
            .context("missing record kind")?
            .to_owned();
        self.groups.entry(kind.clone()).or_default().push(row);
        self.returned += 1;
        if serde_json::to_vec_pretty(self)?.len() > max_bytes {
            let group = self
                .groups
                .get_mut(&kind)
                .context("missing context group")?;
            group.pop();
            if group.is_empty() {
                self.groups.remove(&kind);
            }
            self.returned -= 1;
            self.truncated = true;
        }
        Ok(())
    }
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
