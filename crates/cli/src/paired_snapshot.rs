//! The complete allowlist for the health exchange. No text supplied by a
//! worker (even an error message) is copied to another device.
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Signal {
    Failed,
    Paused,
    Pending,
    Settling,
    Checked,
    Standby,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Destination {
    pub owned: u32,
    pub missing: u32,
    pub new_duplicate_count: u32,
    pub return_copies: u32,
    pub owned_overlap_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Coverage {
    pub google: Vec<Destination>,
    pub personal: u32,
    pub protected: u32,
    pub review: u32,
    #[serde(default)]
    pub unresolved: u32,
    #[serde(default)]
    pub excluded: u32,
    #[serde(default)]
    pub gap_minutes: u32,
    #[serde(default)]
    pub review_routes: Vec<[usize; 2]>,
    pub delayed: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Routing {
    pub revision: u64,
    pub calendars: usize,
    pub directions: Vec<[usize; 2]>,
    pub protected: Vec<usize>,
}

impl Routing {
    pub fn valid(&self) -> bool {
        (1..=128).contains(&self.calendars)
            && self.directions.len() <= 1024
            && self
                .directions
                .iter()
                .all(|[a, b]| a != b && *a < self.calendars && *b <= self.calendars)
            && self.directions.windows(2).all(|p| p[0] < p[1])
            && self.protected.iter().all(|&i| i < self.calendars)
            && self.protected.windows(2).all(|p| p[0] < p[1])
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct Check {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub routing: Option<Routing>,
    pub at: i64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub third_outbound: bool,
    pub signal: Signal,
    pub generation: Option<u64>,
    pub primary: Option<bool>,
    pub expires: Option<i64>,
    pub coverage: Option<Coverage>,
}

impl Check {
    pub fn scheduled(raw: &Value, home: bool) -> Option<Self> {
        let at = raw["at"].as_i64().filter(|at| *at > 0)?;
        if raw["mode"] != "sync" {
            return None;
        }
        let routing: Option<Routing> = serde_json::from_value(raw["routing"].clone()).ok()?;
        if routing.as_ref().is_some_and(|r| !r.valid()) {
            return None;
        }
        let mut obs = Self {
            routing,
            at,
            third_outbound: raw["thirdOutbound"] == true,
            signal: Signal::Failed,
            generation: None,
            primary: None,
            expires: None,
            coverage: None,
        };
        if !raw["error"].is_null() {
            return Some(obs);
        }
        let generation = raw["generation"].as_u64().filter(|g| *g > 0)?;
        obs.generation = Some(generation);
        if raw["observing"].as_bool()? {
            obs.signal = Signal::Paused;
            return Some(obs);
        }
        let primary = raw["primary"].as_bool()?;
        let expires = raw["expires"].as_i64()?;
        if expires <= at || expires > at.checked_add(3900)? {
            return Some(obs);
        }
        let is_writer = match raw["role"].as_str()? {
            "writer" => true,
            "standby" => false,
            _ => return None,
        };
        if is_writer != (home == primary) {
            return Some(obs);
        }
        obs.primary = Some(primary);
        obs.expires = Some(expires);
        obs.signal = if raw["pending"].as_u64()? != 0 {
            Signal::Pending
        } else if !is_writer {
            Signal::Standby
        } else if raw["settling"] == true || raw["recovered"] == true || raw["handback"] == true {
            Signal::Settling
        } else {
            raw["writes"].as_u64()?;
            let google: Vec<Destination> = serde_json::from_value(raw["google"].clone()).ok()?;
            if google.len() != obs.routing.as_ref().map_or(3, |r| r.calendars) {
                return None;
            }
            let review_routes: Vec<[usize; 2]> = serde_json::from_value(
                raw.get("review_routes")
                    .cloned()
                    .unwrap_or_else(|| serde_json::json!([])),
            )
            .ok()?;
            if review_routes.len() > 1024
                || review_routes
                    .iter()
                    .any(|[a, b]| *a >= google.len() || *b > google.len() || a == b)
            {
                return None;
            }
            obs.coverage = Some(Coverage {
                unresolved: u32::try_from(raw["unresolved"].as_u64().unwrap_or_default()).ok()?,
                excluded: u32::try_from(raw["excluded"].as_u64().unwrap_or_default()).ok()?,
                gap_minutes: u32::try_from(raw["gap_minutes"].as_u64().unwrap_or_default()).ok()?,
                review_routes,
                google,
                personal: u32::try_from(raw["personal"].as_u64()?).ok()?,
                protected: u32::try_from(raw["protected"].as_u64()?).ok()?,
                review: u32::try_from(raw["review"].as_u64()?).ok()?,
                delayed: u32::try_from(raw["delayed"].as_u64()?).ok()?,
            });
            Signal::Checked
        };
        Some(obs)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn scheduled_only_and_sanitized() {
        let mut raw =
            json!({"mode":"compare","at":800,"error":"appointment title","accounts":["example"]});
        assert!(Check::scheduled(&raw, true).is_none());
        raw["mode"] = json!("sync");
        let out = Check::scheduled(&raw, true).unwrap();
        assert_eq!(out.signal, Signal::Failed);
        let text = serde_json::to_string(&out).unwrap();
        assert!(!text.contains("title") && !text.contains("example"));
        let bad = json!({"at":600,"mode":"sync","observing":false,"expires":1000,"primary":false,"role":"writer","generation":2,"pending":0});
        assert!(Check::scheduled(&bad, false).is_none());
        assert_eq!(Check::scheduled(&bad, true).unwrap().signal, Signal::Failed);
    }
}
