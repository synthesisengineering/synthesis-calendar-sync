use calendar_sync_core::model::Model;
use serde_json::{Value, json};

const SOURCE_LIMIT: usize = 8;
const CANDIDATE_LIMIT: usize = 12;
fn eligible(candidate: &Value) -> bool {
    candidate["can_confirm"] == true
        && candidate["confirmed"] != true
        && candidate["independent"] != true
}
fn priority(candidate: &Value) -> u8 {
    match candidate["kind"].as_str() {
        Some("source_link") => 0,
        Some("shared_invitation") => 1,
        Some("possible_notion") => 2,
        Some("same_interval") => 3,
        _ => 4,
    }
}
pub(super) fn apply(mut report: Value, enabled: bool) -> Value {
    report["local_suggestions"] = json!({"requested":enabled,"advisory":true,"state":"not_requested","max_originals":SOURCE_LIMIT,"max_candidates_per_original":CANDIDATE_LIMIT});
    if !enabled {
        return report;
    }
    let relevant = report["rows"].as_array().into_iter().flatten().any(|row| {
        row["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .any(eligible)
    });
    if !relevant {
        report["local_suggestions"]["state"] = json!("no_candidates");
        return report;
    }
    match Model::discover() {
        Ok(model) if model.name.is_some() => {
            report["local_suggestions"]["model"] = json!(model.name);
            annotate(&mut report, |title, items| {
                model.suggest_legacy(title, items)
            });
        }
        Ok(_) => report["local_suggestions"]["state"] = json!("unavailable"),
        Err(_) => report["local_suggestions"]["state"] = json!("unavailable"),
    }
    report
}

fn annotate(
    report: &mut Value,
    mut rank: impl FnMut(&str, &[(String, Vec<String>)]) -> anyhow::Result<Option<usize>>,
) {
    let mut attempted = 0usize;
    let mut errors = 0;
    let mut deferred = 0;
    let mut omitted = 0;
    for row in report["rows"].as_array_mut().into_iter().flatten() {
        let mut eligible: Vec<_> = row["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|c| eligible(c))
            .collect();
        if eligible.is_empty() {
            continue;
        }
        if attempted >= SOURCE_LIMIT {
            row["model_suggestion"] = json!({"state":"outside_batch"});
            deferred += 1;
            continue;
        }
        eligible.sort_by_key(|c| priority(c));
        omitted += eligible.len().saturating_sub(CANDIDATE_LIMIT);
        eligible.truncate(CANDIDATE_LIMIT);
        let titles: Vec<_> = eligible
            .iter()
            .map(|c| {
                (
                    c["title"].as_str().unwrap_or("Busy").to_owned(),
                    c["evidence"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect(),
                )
            })
            .collect();
        attempted += 1;
        let suggestion = match rank(row["title"].as_str().unwrap_or("Busy"), &titles) {
            Ok(Some(i)) if i < eligible.len() => {
                json!({"state":"suggested","candidate":eligible[i]["id"],"advisory":true})
            }
            Ok(None) => json!({"state":"insufficient_evidence"}),
            _ => {
                errors += 1;
                json!({"state":"model_error"})
            }
        };
        row["model_suggestion"] = suggestion;
    }
    let info = &mut report["local_suggestions"];
    info["state"] = json!(if errors == 0 { "complete" } else { "partial" });
    info["attempted"] = json!(attempted);
    info["errors"] = json!(errors);
    info["originals_outside_batch"] = json!(deferred);
    info["candidates_outside_batch"] = json!(omitted);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ranking_selects_only_supplied_candidates_and_cannot_confirm() {
        let make = |id: &str, kind: &str| json!({"id":id,"kind":kind,"title":"Busy","evidence":["observed interval"],"can_confirm":true,"confirmed":false});
        let row = json!({"title":"School fitting","candidates":[make("weak","overlap"),make("strong","source_link")]});
        let mut report = json!({"rows":vec![row.clone();9],"local_suggestions":{}});
        annotate(&mut report, |_, items| {
            assert_eq!(items.len(), 2);
            Ok(Some(0))
        });
        assert_eq!(report["rows"][0]["model_suggestion"]["candidate"], "strong");
        assert_eq!(report["rows"][0]["candidates"], row["candidates"]);
        assert_eq!(report["local_suggestions"]["attempted"], 8);
        assert_eq!(
            report["rows"][8]["model_suggestion"]["state"],
            "outside_batch"
        );
        annotate(&mut report, |_, _| Ok(Some(99)));
        assert_eq!(
            report["rows"][0]["model_suggestion"]["state"],
            "model_error"
        );
        annotate(&mut report, |_, _| Ok(None));
        assert_eq!(
            report["rows"][0]["model_suggestion"]["state"],
            "insufficient_evidence"
        );
    }
}
