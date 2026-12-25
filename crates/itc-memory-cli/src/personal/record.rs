use std::{
    collections::HashSet,
    io::{self, Read},
};

use anyhow::{Context, ensure};
use itc_memory_db::personal::{Link, Revision};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{Status, Verification, valid_text};

#[derive(Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Sensitivity {
    #[default]
    Private,
    Restricted,
}

#[derive(Clone, Copy, Default, PartialEq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum SourceKind {
    UserStatement,
    #[default]
    Conversation,
    Document,
    Observation,
    AiInference,
    Legacy,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Provenance {
    #[serde(default)]
    kind: SourceKind,
    reference: Option<String>,
    note: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Record {
    title: String,
    body: String,
    #[serde(default)]
    provenance: Provenance,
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
    valid_from: Option<String>,
    valid_until: Option<String>,
    #[serde(default, skip_serializing)]
    event_on: Option<String>,
    #[serde(default, skip_serializing)]
    due_on: Option<String>,
    #[serde(default, skip_serializing)]
    links: Vec<Link>,
}

pub fn read_object() -> anyhow::Result<Map<String, Value>> {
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
    serde_json::from_slice(&bytes).context("expected a record JSON object")
}

pub fn revision(input: Map<String, Value>) -> anyhow::Result<Revision> {
    let record: Record =
        serde_json::from_value(Value::Object(input)).context("invalid record fields")?;
    validate(&record)?;
    Ok(Revision {
        data: serde_json::to_value(&record)?,
        event_on: record.event_on,
        due_on: record.due_on,
        links: record.links,
    })
}

pub fn merge_revision(current: Value, patch: Map<String, Value>) -> anyhow::Result<Revision> {
    let Value::Object(mut fields) = current else {
        anyhow::bail!("expected stored record object");
    };
    let inferred = fields.get("verification").and_then(Value::as_str) == Some("inferred");
    for key in [
        "id",
        "kind",
        "created_at",
        "version",
        "current",
        "changed_at",
        "recorded_at",
    ] {
        fields.remove(key);
    }
    if let Some(source) = fields.remove("source") {
        fields.entry("provenance").or_insert_with(|| {
            let kind = if inferred { "ai_inference" } else { "legacy" };
            json!({"kind": kind, "reference": source})
        });
    }
    merge_fields(&mut fields, patch);
    revision(fields)
}

fn merge_fields(target: &mut Map<String, Value>, patch: Map<String, Value>) {
    for (name, value) in patch {
        match (target.get_mut(&name), value) {
            (Some(Value::Object(existing)), Value::Object(changes)) => {
                merge_fields(existing, changes);
            }
            (_, value) => {
                target.insert(name, value);
            }
        }
    }
}

fn validate(record: &Record) -> anyhow::Result<()> {
    ensure!(
        valid_text(&record.title, 200) && valid_text(&record.body, 16_000),
        "title and body are required and must fit their field limits"
    );
    ensure!(
        [&record.provenance.reference, &record.provenance.note]
            .into_iter()
            .flatten()
            .all(|text| valid_text(text, 1_000)),
        "provenance reference and note must be nonblank and at most 1000 bytes"
    );
    ensure!(
        (record.verification == Verification::Inferred)
            == (record.provenance.kind == SourceKind::AiInference),
        "ai_inference provenance requires inferred verification and vice versa"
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
    for date in [
        &record.event_on,
        &record.due_on,
        &record.valid_from,
        &record.valid_until,
    ]
    .into_iter()
    .flatten()
    {
        ensure!(
            valid_date(date),
            "dates must be valid calendar dates in YYYY-MM-DD format"
        );
    }
    if let (Some(from), Some(until)) = (&record.valid_from, &record.valid_until) {
        ensure!(until > from, "valid_until must be after valid_from");
    }
    Ok(())
}

pub fn valid_date(value: &str) -> bool {
    if value.len() != 10
        || !value.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 4 | 7) {
                b == b'-'
            } else {
                b.is_ascii_digit()
            }
        })
    {
        return false;
    }
    let year = value[..4].parse::<u16>().unwrap_or_default();
    let month = value[5..7].parse::<u8>().unwrap_or_default();
    let day = value[8..].parse::<u8>().unwrap_or_default();
    let days = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400)) => {
            29
        }
        2 => 28,
        _ => 0,
    };
    year > 0 && (1..=days).contains(&day)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn object(value: Value) -> Map<String, Value> {
        match value {
            Value::Object(map) => map,
            _ => panic!("expected object"),
        }
    }

    #[test]
    fn minimal_record_applies_soft_defaults() -> anyhow::Result<()> {
        let rev = revision(object(json!({
            "title": "Minimal note",
            "body": "Remember to buy coffee beans"
        })))?;
        assert_eq!(rev.data["provenance"]["kind"], "conversation");
        assert_eq!(rev.data["status"], "active");
        assert_eq!(rev.data["verification"], "unverified");
        assert_eq!(rev.data["sensitivity"], "private");
        Ok(())
    }

    #[test]
    fn partial_provenance_defaults_kind_to_conversation() -> anyhow::Result<()> {
        let rev = revision(object(json!({
            "title": "Chat note",
            "body": "Details from today",
            "provenance": {"note": "mentioned in chat"}
        })))?;
        assert_eq!(rev.data["provenance"]["kind"], "conversation");
        assert_eq!(rev.data["provenance"]["note"], "mentioned in chat");
        Ok(())
    }

    #[test]
    fn ai_inference_still_requires_matching_verification() {
        let err = revision(object(json!({
            "title": "Guess",
            "body": "Maybe true",
            "provenance": {"kind": "ai_inference"}
        })));
        assert!(err.is_err());
    }
}
