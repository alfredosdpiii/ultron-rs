use super::*;

fn engine_result(blind: Value) -> Value {
    json!({
        "complete": true, "files": 1, "added": 1, "removed": 0,
        "findings": [{
            "file": "calc.py", "line": 3, "level": "high", "claim": "total() skips the last item.",
            "verification": "confirmed", "blind": "supported",
        }],
        "timing": {"totalMs": 1.0},
        "usage": {"costUsd": 0.0, "frames": 1.0, "tokens": 1.0},
        "blind": blind,
    })
}

fn tally() -> Value {
    json!({"asked": 1, "supported": 1, "refuted": 0, "review": 0})
}

#[test]
fn offline_json_keeps_the_ensemble_tally_and_each_findings_blind_status() -> Result<(), String> {
    let tallied = engine_result(json!({"asked": 0, "unavailable": "the host serves no judge", "ensemble": tally()}));
    let out = offline_json(&tallied, None, None, None)?;

    assert_eq!(out["blind"]["ensemble"], tally());
    assert_eq!(out["findings"][0]["blind"], "supported");
    Ok(())
}

#[test]
fn offline_json_keeps_the_top_level_blind_check_when_it_asked() -> Result<(), String> {
    let asked = json!({"asked": 2, "supported": 1, "refuted": 1, "review": 0, "ensemble": tally()});
    let out = offline_json(&engine_result(asked.clone()), None, None, None)?;

    assert_eq!(out["blind"], asked);
    Ok(())
}

#[test]
fn offline_json_omits_a_blind_stage_that_asked_nothing_and_has_no_ensemble() -> Result<(), String> {
    for blind in [
        json!({"asked": 0, "unavailable": "the host serves no judge"}),
        json!({"asked": 0, "ensemble": {"asked": 0, "supported": 0, "refuted": 0, "review": 0}}),
        Value::Null,
    ] {
        let mut raw = engine_result(blind);
        raw["findings"][0]
            .as_object_mut()
            .ok_or("finding is an object")?
            .remove("blind");
        let out = offline_json(&raw, None, None, None)?;
        assert!(out.get("blind").is_none(), "{out}");
        assert!(out["findings"][0].get("blind").is_none(), "{out}");
    }
    Ok(())
}
