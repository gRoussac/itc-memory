//! Commands for maintaining structured memory records.

use std::{
    collections::HashSet,
    io::{self, Read, Write},
};

use anyhow::{Context, ensure};
use clap::{Args, Subcommand, ValueEnum};
use itc_memory_db::personal::{self, Link, Revision};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a record from a JSON object on stdin.
    Create { kind: Kind },
    /// Replace a record from JSON on stdin, preserving the previous version.
    Revise {
        id: Uuid,
        /// Version shown by `show`. A stale version is rejected.
        #[arg(long)]
        version: i32,
    },
    /// Show one current record by ID, including restricted records.
    Show { id: Uuid },
    /// Show all revisions for one ID, including restricted records.
    History { id: Uuid },
    /// Search current versions by text, type, status, tag, or link.
    Search(Filter),
    /// Return short, active, non-restricted context matching a query.
    Context { query: String },
    /// Return active tasks with a due date or a follow-up flag.
    FollowUps(Filter),
    /// Export every revision, including restricted records.
    Export {
        #[arg(long)]
        include_restricted: bool,
    },
    /// Permanently delete a record, its revisions and its incoming links.
    Delete {
        id: Uuid,
        #[arg(long)]
        confirm: bool,
    },
}

#[derive(Clone, Copy, Debug, ValueEnum)]
pub enum Kind {
    Fact,
    Preference,
    Circumstance,
    Event,
    Decision,
    Objective,
    Task,
    Observation,
    Inference,
    Person,
    Relationship,
    Project,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    #[default]
    Active,
    Completed,
    Outdated,
    Superseded,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, ValueEnum, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Verification {
    #[default]
    Unverified,
    Verified,
    Inferred,
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Sensitivity {
    #[default]
    Private,
    Restricted,
}

#[derive(Args, Debug, Default)]
pub struct Filter {
    /// Full-text query (PostgreSQL web search syntax).
    query: Option<String>,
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
    #[arg(long, default_value_t = 12, value_parser = clap::value_parser!(i64).range(1..=50))]
    limit: i64,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    title: String,
    body: String,
    source: String,
    #[serde(default)]
    verification: Verification,
    #[serde(default)]
    sensitivity: Sensitivity,
    #[serde(default)]
    status: Status,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    priority: u8,
    #[serde(default)]
    follow_up: bool,
    #[serde(default, skip_serializing)]
    event_on: Option<String>,
    #[serde(default, skip_serializing)]
    due_on: Option<String>,
    #[serde(default, skip_serializing)]
    links: Vec<Link>,
}

impl Record {
    fn read() -> anyhow::Result<Self> {
        const MAX_BYTES: u64 = 65_536;
        let mut bytes = Vec::new();
        io::stdin()
            .lock()
            .take(MAX_BYTES + 1)
            .read_to_end(&mut bytes)?;
        ensure!(
            bytes.len() as u64 <= MAX_BYTES,
            "record JSON exceeds 64 KiB"
        );
        let record: Self = serde_json::from_slice(&bytes).context("invalid record JSON")?;
        ensure!(
            valid_text(&record.title, 200)
                && valid_text(&record.body, 16_000)
                && valid_text(&record.source, 1_000),
            "title, body and source are required and must fit their field limits"
        );
        ensure!(record.priority <= 5, "priority must be between 0 and 5");
        ensure!(
            record.tags.len() <= 24 && record.tags.iter().all(|tag| valid_text(tag, 64)),
            "expected at most 24 nonblank tags, each at most 64 bytes"
        );
        let mut unique = HashSet::new();
        ensure!(
            record.links.len() <= 32
                && record
                    .links
                    .iter()
                    .all(|link| valid_text(&link.relation, 64)
                        && unique.insert((link.target, &link.relation))),
            "expected at most 32 distinct links with valid relation names"
        );
        for date in [&record.event_on, &record.due_on].into_iter().flatten() {
            ensure!(
                date.len() == 10
                    && date.bytes().enumerate().all(|(index, ch)| {
                        if matches!(index, 4 | 7) {
                            ch == b'-'
                        } else {
                            ch.is_ascii_digit()
                        }
                    }),
                "dates must use YYYY-MM-DD"
            );
        }
        Ok(record)
    }
}

fn valid_text(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max_bytes && !value.contains('\0')
}

pub async fn run(pool: &PgPool, command: Command) -> anyhow::Result<()> {
    let result = match command {
        Command::Create { kind } => {
            let id = personal::create(pool, &name(&kind), &revision()?).await?;
            json!({"id": id, "version": 1})
        }
        Command::Revise { id, version } => {
            let next = personal::revise(pool, id, version, &revision()?).await?;
            json!({"id": id, "version": next})
        }
        Command::Show { id } => personal::show(pool, id).await?,
        Command::History { id } => Value::Array(personal::history(pool, id).await?),
        Command::Export { include_restricted } => {
            ensure!(include_restricted, "export requires --include-restricted");
            Value::Array(personal::export(pool).await?)
        }
        Command::Delete { id, confirm } => {
            ensure!(confirm, "delete requires --confirm");
            personal::delete(pool, id).await?;
            json!({"deleted": id})
        }
        Command::Search(filter) => search(pool, filter, false, false).await?,
        Command::FollowUps(filter) => search(pool, filter, true, false).await?,
        Command::Context { query } => {
            search(
                pool,
                Filter {
                    query: Some(query),
                    status: Some(Status::Active),
                    limit: 6,
                    ..Filter::default()
                },
                false,
                true,
            )
            .await?
        }
    };
    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, &result)?;
    writeln!(output)?;
    Ok(())
}

fn revision() -> anyhow::Result<Revision> {
    let record = Record::read()?;
    Ok(Revision {
        data: serde_json::to_value(&record)?,
        event_on: record.event_on,
        due_on: record.due_on,
        links: record.links,
    })
}

fn name(value: &impl ValueEnum) -> String {
    value
        .to_possible_value()
        .expect("used enum value has a CLI name")
        .get_name()
        .to_owned()
}

async fn search(
    pool: &PgPool,
    filter: Filter,
    follow_ups: bool,
    context: bool,
) -> anyhow::Result<Value> {
    ensure!(
        filter
            .query
            .as_deref()
            .is_none_or(|value| valid_text(value, 1024)),
        "query must be nonblank and at most 1024 bytes"
    );
    let rows = personal::search(
        pool,
        &personal::Filter {
            query: filter.query,
            kind: filter.kind.as_ref().map(name),
            status: filter.status.as_ref().map(name),
            tag: filter.tag,
            include_restricted: filter.include_restricted,
            follow_ups,
            related_to: filter.related_to,
            relation: filter.relation,
            verification: filter.verification.as_ref().map(name),
            context,
            limit: filter.limit,
        },
    )
    .await?;
    Ok(Value::Array(rows))
}
