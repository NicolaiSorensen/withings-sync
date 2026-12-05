//! Normalize tests over synthetic payloads (fake ids and values, call-sign names).

use serde_json::json;
use withings_ingest::normalize;

#[test]
fn a_full_weigh_in_maps_every_measure() {
    let g = json!({
        "grpid": 111, "date": 1710000000, "category": 1, "attrib": 0,
        "deviceid": "dev-alpha", "model": 5, "modified": 1710000100,
        "measures": [
            {"value": 7234, "type": 1, "unit": -2, "algo": 3, "fm": 1},
            {"value": 1820, "type": 6, "unit": -1},
            {"value": 62,   "type": 11, "unit": 0}
        ]
    });
    let mg = normalize::group(&g).unwrap();
    assert_eq!(mg.grpid, 111);
    assert_eq!(mg.measures.len(), 3);
    assert_eq!(mg.person_id, None);
    assert_eq!(mg.measures[0].value, 7234);
    assert_eq!(mg.measures[0].algo, Some(3));
    assert_eq!(mg.category, Some(1));
}

#[test]
fn an_unknown_type_code_is_kept() {
    let g = json!({
        "grpid": 1, "date": 1710000000,
        "measures": [{"value": 5, "type": 9999, "unit": 0}]
    });
    let mg = normalize::group(&g).unwrap();
    assert_eq!(mg.measures[0].type_code, 9999);
}

#[test]
fn the_raw_payload_is_kept_whole() {
    let g = json!({"grpid": 2, "date": 1710000000, "measures": [], "brand": 7});
    let mg = normalize::group(&g).unwrap();
    assert_eq!(mg.raw.get("brand").and_then(|v| v.as_i64()), Some(7));
}

#[test]
fn a_missing_required_field_is_a_shape_error_naming_it() {
    let g = json!({"date": 1710000000, "measures": []});
    let err = normalize::group(&g).unwrap_err();
    assert!(err.0.contains("grpid"), "{err:?}");
}

#[test]
fn a_deleted_group_is_flagged() {
    let g = json!({"grpid": 3, "date": 1710000000, "measures": [], "deleted": 1});
    assert!(normalize::group_is_deleted(&g));
    let live = json!({"grpid": 4, "date": 1710000000, "measures": []});
    assert!(!normalize::group_is_deleted(&live));
}

#[test]
fn a_public_api_group_takes_its_model_number_and_device() {
    let g = json!({
        "grpid": 5, "attrib": 0, "date": "1710000000", "created": 1710000005,
        "modified": 1710000009, "category": 1, "deviceid": "0a1b2c3d4e5f",
        "hash_deviceid": "0a1b2c3d4e5f", "model": "Body Alpha", "modelid": 13,
        "comment": null,
        "measures": [{"value": 7234, "type": 1, "unit": -2, "algo": 0, "fm": 3}]
    });
    let mg = normalize::group(&g).unwrap();
    assert_eq!(mg.model, Some(13));
    assert_eq!(mg.device_id.as_deref(), Some("0a1b2c3d4e5f"));
    assert_eq!(
        mg.ts.timestamp(),
        1710000000,
        "a date sent as a string still parses"
    );
    assert_eq!(mg.modified_at.map(|t| t.timestamp()), Some(1710000009));
}
