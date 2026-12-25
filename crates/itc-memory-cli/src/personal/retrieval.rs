use std::{
    collections::{BTreeMap, HashMap},
    time::{SystemTime, UNIX_EPOCH},
};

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

const RRF_K: f64 = 60.0;
const SECONDS_PER_DAY: f64 = 86_400.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, ValueEnum)]
enum SearchMode {
    #[default]
    Hybrid,
    Lexical,
    Semantic,
}

#[derive(Args, Debug)]
pub struct Filter {
    /// Search query. Optional in hybrid/lexical mode.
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
    let (page_limit, offset) = (filter.limit, filter.offset);
    let limit = usize::try_from(page_limit)?;
    let skip = usize::try_from(offset)?;
    let effective_mode = match filter.mode {
        SearchMode::Hybrid if filter.query.is_none() => SearchMode::Lexical,
        other => other,
    };
    ensure!(
        effective_mode != SearchMode::Semantic || filter.query.is_some(),
        "semantic search requires a query"
    );

    let base = personal::Filter {
        query: None,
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
        limit: None,
        offset: 0,
    };

    let (mut rows, mode_used) = match effective_mode {
        SearchMode::Lexical => {
            let db_filter = personal::Filter {
                query: filter.query,
                limit: Some(page_limit + 1),
                offset,
                ..base
            };
            (personal::search(pool, &db_filter).await?, "lexical")
        }
        SearchMode::Semantic => {
            let text = filter
                .query
                .as_deref()
                .context("semantic search requires a query")?;
            let candidates = personal::search(pool, &base).await?;
            let ranked = semantic_rank(pool, text, candidates).await?;
            (
                ranked.into_iter().skip(skip).take(limit + 1).collect(),
                "semantic",
            )
        }
        SearchMode::Hybrid => {
            let text = filter
                .query
                .as_deref()
                .context("hybrid search requires a query")?;
            let lexical_filter = personal::Filter {
                query: Some(text.to_owned()),
                kind: base.kind.clone(),
                status: base.status.clone(),
                tag: base.tag.clone(),
                verification: base.verification.clone(),
                relation: base.relation.clone(),
                as_of: base.as_of.clone(),
                ..base
            };
            let lexical_rows = personal::search(pool, &lexical_filter).await?;
            let candidates = personal::search(pool, &base).await?;
            let now_days = current_unix_days();
            let (fused, mode) = match semantic_rank(pool, text, candidates).await {
                Ok(semantic_rows) => (rank_hybrid(lexical_rows, semantic_rows, now_days), "hybrid"),
                Err(_) => (
                    rank_hybrid(lexical_rows, Vec::new(), now_days),
                    "lexical_fallback",
                ),
            };
            (fused.into_iter().skip(skip).take(limit + 1).collect(), mode)
        }
    };

    let next_offset = (rows.len() > limit).then_some(offset.saturating_add(page_limit));
    rows.truncate(limit);
    Ok(json!({
        "records": rows,
        "next_offset": next_offset,
        "mode_used": mode_used
    }))
}

fn rank_hybrid(lexical: Vec<Value>, semantic: Vec<Value>, now_days: f64) -> Vec<Value> {
    struct Entry {
        row: Value,
        lexical_rank: Option<usize>,
        semantic_rank: Option<usize>,
    }

    let mut entries: HashMap<String, Entry> = HashMap::new();
    for (idx, row) in lexical.into_iter().enumerate() {
        let Some(id) = row["id"].as_str().map(str::to_owned) else {
            continue;
        };
        entries.insert(
            id,
            Entry {
                row,
                lexical_rank: Some(idx + 1),
                semantic_rank: None,
            },
        );
    }
    for (idx, row) in semantic.into_iter().enumerate() {
        let Some(id) = row["id"].as_str().map(str::to_owned) else {
            continue;
        };
        match entries.get_mut(&id) {
            Some(entry) => {
                entry.semantic_rank = Some(idx + 1);
                if let Some(sim) = row.get("similarity") {
                    entry.row["similarity"] = sim.clone();
                }
            }
            None => {
                entries.insert(
                    id,
                    Entry {
                        row,
                        lexical_rank: None,
                        semantic_rank: Some(idx + 1),
                    },
                );
            }
        }
    }

    let mut scored: Vec<(f64, String, Value)> = entries
        .into_iter()
        .map(|(id, mut entry)| {
            let mut rrf = 0.0;
            if let Some(rank) = entry.lexical_rank {
                rrf += 1.0 / (RRF_K + f64::from(u32::try_from(rank).unwrap_or(u32::MAX)));
            }
            if let Some(rank) = entry.semantic_rank {
                rrf += 1.0 / (RRF_K + f64::from(u32::try_from(rank).unwrap_or(u32::MAX)));
            }
            let kind = entry.row["kind"].as_str().unwrap_or_default();
            let recorded = entry.row["recorded_at"].as_str().unwrap_or_default();
            let age_days = age_days_from_rfc3339(recorded, now_days).unwrap_or(0.0);
            let decay = kind_time_decay(kind, age_days);
            let boost = priority_verification_boost(&entry.row);
            let score = rrf * decay * boost;
            entry.row["score"] = json!(score);
            if let Some(rank) = entry.lexical_rank {
                entry.row["lexical_rank"] = json!(rank);
            }
            if let Some(rank) = entry.semantic_rank {
                entry.row["semantic_rank"] = json!(rank);
            }
            (score, id, entry.row)
        })
        .collect();

    scored.sort_by(|(sa, ia, _), (sb, ib, _)| sb.total_cmp(sa).then_with(|| ia.cmp(ib)));
    scored.into_iter().map(|(_, _, row)| row).collect()
}

fn kind_time_decay(kind: &str, age_days: f64) -> f64 {
    let half_life = match kind {
        "event" | "circumstance" => Some(30.0),
        "task" | "objective" | "observation" => Some(90.0),
        "decision" | "project" | "inference" => Some(180.0),
        _ => None,
    };
    let Some(half_life) = half_life else {
        return 1.0;
    };
    let age = age_days.max(0.0);
    0.5_f64.mul_add(0.5_f64.powf(age / half_life), 0.5)
}

fn priority_verification_boost(row: &Value) -> f64 {
    let priority =
        f64::from(u8::try_from(row["priority"].as_u64().unwrap_or(0).min(5)).unwrap_or(0));
    let priority_factor = 0.04_f64.mul_add(priority, 1.0);
    let verification_factor = match row["verification"].as_str() {
        Some("verified") => 1.08,
        Some("inferred") => 0.92,
        _ => 1.0,
    };
    priority_factor * verification_factor
}

fn current_unix_days() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64() / SECONDS_PER_DAY)
}

fn age_days_from_rfc3339(timestamp: &str, now_days: f64) -> Option<f64> {
    let date = timestamp.get(..10)?;
    if !valid_date(date) {
        return None;
    }
    let year: i64 = date[..4].parse().ok()?;
    let month: i64 = date[5..7].parse().ok()?;
    let day: i64 = date[8..10].parse().ok()?;
    let rec_days = f64::from(i32::try_from(days_from_civil(year, month, day)).ok()?);
    Some((now_days - rec_days).max(0.0))
}

/// Howard Hinnant's civil-to-days conversion (days since 1970-01-01).
fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = month + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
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

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, kind: &str, recorded_at: &str, priority: u64, verification: &str) -> Value {
        json!({
            "id": id,
            "kind": kind,
            "recorded_at": recorded_at,
            "priority": priority,
            "verification": verification
        })
    }

    #[test]
    fn rrf_fusion_boosts_items_present_in_both_lists() {
        let now = f64::from(i32::try_from(days_from_civil(2026, 12, 25)).unwrap());
        let both = row("a", "fact", "2026-12-25T00:00:00Z", 0, "unverified");
        let lex_only = row("b", "fact", "2026-12-25T00:00:00Z", 0, "unverified");
        let sem_only = row("c", "fact", "2026-12-25T00:00:00Z", 0, "unverified");

        let ranked = rank_hybrid(vec![lex_only, both.clone()], vec![sem_only, both], now);
        assert_eq!(ranked[0]["id"], "a");
        assert_eq!(ranked[0]["lexical_rank"], 2);
        assert_eq!(ranked[0]["semantic_rank"], 2);
    }

    #[test]
    fn kind_time_decay_decays_events_faster_than_facts() {
        assert!((kind_time_decay("fact", 365.0) - 1.0).abs() < f64::EPSILON);
        assert!((kind_time_decay("preference", 365.0) - 1.0).abs() < f64::EPSILON);
        assert!(kind_time_decay("event", 30.0) < kind_time_decay("task", 30.0));
        assert!(kind_time_decay("task", 30.0) < kind_time_decay("decision", 30.0));
        assert!(kind_time_decay("event", 10_000.0) >= 0.5);
    }

    #[test]
    fn priority_and_verification_boost_are_bounded() {
        let high = row("h", "fact", "2026-12-25T00:00:00Z", 5, "verified");
        let low = row("l", "fact", "2026-12-25T00:00:00Z", 0, "inferred");
        assert!(priority_verification_boost(&high) > priority_verification_boost(&low));
        assert!(priority_verification_boost(&high) <= 1.3);
        assert!(priority_verification_boost(&low) >= 0.9);
    }

    #[test]
    fn days_from_civil_matches_epoch() {
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        let now = f64::from(i32::try_from(days_from_civil(2026, 12, 25)).unwrap());
        assert_eq!(
            age_days_from_rfc3339("2026-12-20T12:00:00Z", now),
            Some(5.0)
        );
        assert_eq!(age_days_from_rfc3339("invalid", now), None);
    }
}
