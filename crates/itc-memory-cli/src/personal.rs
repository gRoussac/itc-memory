//! Commands for maintaining structured memory records.

mod embedding;
mod record;
mod retrieval;

use std::io::{self, Write};

use anyhow::ensure;
use clap::{Subcommand, ValueEnum};
use itc_memory_db::personal;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgPool;
use uuid::Uuid;

use self::retrieval::{ContextArgs, Filter};

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Create a record from a JSON object on stdin.
    Create { kind: Kind },
    /// Revise selected fields from a JSON object on stdin.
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
    /// Search current versions by text, meaning, type, status, tag, or link.
    Search(Filter),
    /// Return a grouped overview of active, non-restricted memory.
    Context(ContextArgs),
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

pub async fn run(pool: &PgPool, command: Command) -> anyhow::Result<()> {
    let result = match command {
        Command::Create { kind } => {
            let input = record::read_object()?;
            let id = personal::create(pool, &name(&kind), &record::revision(input)?).await?;
            json!({"id": id, "version": 1})
        }
        Command::Revise { id, version } => {
            let patch = record::read_object()?;
            let current = personal::show(pool, id).await?;
            ensure!(current["version"] == version, personal::Error::Conflict);
            let revision = record::merge_revision(current, patch)?;
            let next = personal::revise(pool, id, version, &revision).await?;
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
        Command::Search(filter) => retrieval::search(pool, filter, false).await?,
        Command::FollowUps(filter) => retrieval::search(pool, filter, true).await?,
        Command::Context(args) => retrieval::context(pool, args).await?,
    };
    let mut output = io::stdout().lock();
    serde_json::to_writer_pretty(&mut output, &result)?;
    writeln!(output)?;
    Ok(())
}

fn name(value: &impl ValueEnum) -> String {
    value
        .to_possible_value()
        .expect("used enum value has a CLI name")
        .get_name()
        .to_owned()
}

fn valid_text(value: &str, max_bytes: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max_bytes && !value.contains('\0')
}
