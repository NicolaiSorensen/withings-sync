//! Turn Withings public-API payloads into archive rows. Pure functions over
//! `serde_json::Value`, so the parsing is testable without a network or a database.
//!
//! A group carries no userid (getmeas answers for the user who granted the token), so
//! `person_id` is left `None` here and the runner sets it to that user.

use chrono::{DateTime, TimeZone, Utc};
use serde_json::Value;
use withings_client::lenient_i64;
use withings_core::models::{Measure, MeasureGroup};

#[derive(Debug, thiserror::Error, PartialEq)]
#[error("payload is missing or malformed: {0}")]
pub struct ShapeError(pub String);

fn require_i64(v: &Value, key: &str) -> Result<i64, ShapeError> {
    lenient_i64(v.get(key)).ok_or_else(|| ShapeError(format!("missing i64 field {key}")))
}

fn epoch(v: &Value, key: &str) -> Option<DateTime<Utc>> {
    lenient_i64(v.get(key)).and_then(|s| Utc.timestamp_opt(s, 0).single())
}

/// One measurement group from `getmeas`. `person_id` is `None`; the runner assigns it.
pub fn group(v: &Value) -> Result<MeasureGroup, ShapeError> {
    let grpid = require_i64(v, "grpid")?;
    let ts = epoch(v, "date").ok_or_else(|| ShapeError(format!("group {grpid} has no date")))?;
    // The public API sends `deviceid` (a hash) and `hash_deviceid`; either names the device.
    let device_id = v
        .get("deviceid")
        .or_else(|| v.get("hash_deviceid"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let measures = v
        .get("measures")
        .and_then(Value::as_array)
        .ok_or_else(|| ShapeError(format!("group {grpid} has no measures array")))?
        .iter()
        .map(|m| {
            Ok(Measure {
                type_code: require_i64(m, "type")? as i32,
                value: require_i64(m, "value")?,
                unit: require_i64(m, "unit")? as i32,
                algo: m.get("algo").and_then(Value::as_i64).map(|n| n as i32),
                fm: m.get("fm").and_then(Value::as_i64).map(|n| n as i32),
            })
        })
        .collect::<Result<Vec<_>, ShapeError>>()?;
    Ok(MeasureGroup {
        grpid,
        person_id: None,
        ts,
        device_id,
        // The public API names the model in `model` (text) and numbers it in `modelid`.
        model: lenient_i64(v.get("modelid"))
            .or_else(|| v.get("model").and_then(Value::as_i64))
            .map(|n| n as i32),
        category: v.get("category").and_then(Value::as_i64).map(|n| n as i16),
        attrib: v.get("attrib").and_then(Value::as_i64).map(|n| n as i16),
        modified_at: epoch(v, "modified"),
        measures,
        raw: v.clone(),
    })
}

/// Whether a getmeas group is flagged deleted upstream.
pub fn group_is_deleted(v: &Value) -> bool {
    v.get("deleted")
        .map(|d| {
            d.as_bool()
                .unwrap_or_else(|| d.as_i64().map(|n| n != 0).unwrap_or(false))
        })
        .unwrap_or(false)
}
