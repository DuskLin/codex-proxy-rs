//! Command Code 额度窗口投影

use chrono::{DateTime, Utc};
use serde_json::{Map, Value, json};

fn project(
    credits: Value,
    subscription: Option<Value>,
) -> gateway_admin::model::provider_credentials::ProviderQuota {
    let snapshot =
        provider_commandcode::credential::snapshot_from_upstream(&credits, subscription.as_ref());
    provider_commandcode::credential::project_quota(&snapshot, DateTime::<Utc>::UNIX_EPOCH)
}

fn amount(
    quota: &gateway_admin::model::provider_credentials::ProviderQuota,
    key: &str,
) -> (String, String, String) {
    let window = quota
        .windows
        .iter()
        .find(|window| window.key == key)
        .unwrap();
    let amount = window.upstream.as_ref().unwrap().amount.as_ref().unwrap();
    (
        amount.used.clone(),
        amount.remaining.clone().unwrap(),
        amount.total.clone().unwrap(),
    )
}

#[test]
fn goat_total_uses_plan_allowance_and_keeps_window_caps() {
    let quota = project(
        json!({
            "credits": {
                "planId": "individual-goat",
                "monthlyCredits": "69.725827906",
                "purchasedCredits": "0",
                "freeCredits": "0"
            },
            "windowLimits": {
                "limited": true,
                "fiveHour": {
                    "used": "0.274172094",
                    "cap": "14",
                    "resetAt": 1_798_096_379,
                    "exceeded": false
                },
                "weekly": {
                    "used": "0.274172094",
                    "cap": "35",
                    "resetAt": 1_798_683_179,
                    "exceeded": false
                }
            }
        }),
        Some(json!({
            "data": {
                "status": "active",
                "currentPeriodEnd": "2027-01-24T02:11:56+00:00"
            }
        })),
    );
    assert_eq!(
        quota
            .windows
            .iter()
            .map(|window| window.key.as_str())
            .collect::<Vec<_>>(),
        vec![
            "commandcode:18000s",
            "commandcode:604800s",
            "commandcode:monthly"
        ]
    );
    assert_eq!(amount(&quota, "commandcode:18000s").2, "14");
    assert_eq!(amount(&quota, "commandcode:604800s").2, "35");
    assert_eq!(
        amount(&quota, "commandcode:monthly"),
        (
            "0.274172".to_owned(),
            "69.725828".to_owned(),
            "70".to_owned()
        )
    );
    assert!(quota.windows[0].used_percent.is_some());
    assert!(quota.windows[2].used_percent.is_some());
    assert!(
        quota
            .windows
            .iter()
            .all(|window| { format!("{:?}", window.local_usage_attribution) == "AccountWide" })
    );
}

#[test]
fn pro_v1_allowance_does_not_use_the_shorter_pro_prefix() {
    let quota = project(
        json!({
            "credits": {"planId": "individual-pro-v1", "monthlyCredits": "80"}
        }),
        Some(json!({"data": {"status": "active"}})),
    );
    assert_eq!(amount(&quota, "commandcode:monthly").2, "80");
}

#[test]
fn extra_credits_raise_the_total_pool() {
    let quota = project(
        json!({
            "credits": {
                "planId": "individual-goat",
                "monthlyCredits": "69",
                "purchasedCredits": "4",
                "freeCredits": "1"
            }
        }),
        Some(json!({"data": {"status": "active"}})),
    );
    assert_eq!(
        amount(&quota, "commandcode:monthly"),
        ("1".to_owned(), "74".to_owned(), "75".to_owned())
    );
}

#[test]
fn inactive_subscription_has_no_total_window() {
    let quota = project(
        json!({
            "credits": {"planId": "individual-goat", "monthlyCredits": "70"}
        }),
        Some(json!({"data": {"status": "trialing"}})),
    );
    assert!(
        quota
            .windows
            .iter()
            .all(|window| window.key != "commandcode:monthly")
    );
}

#[test]
fn saved_snapshot_without_status_still_projects_the_plan_total() {
    let mut fields = Map::new();
    fields.insert(
        "planId".to_owned(),
        Value::String("individual_goat".to_owned()),
    );
    fields.insert(
        "monthlyRemaining".to_owned(),
        Value::String("69.725827906".to_owned()),
    );
    fields.insert("extraCredits".to_owned(), Value::String("0".to_owned()));
    fields.insert("limited".to_owned(), Value::Bool(true));
    let snapshot = provider_commandcode::credential::snapshot_from_document(&fields).unwrap();
    let quota =
        provider_commandcode::credential::project_quota(&snapshot, DateTime::<Utc>::UNIX_EPOCH);
    assert_eq!(amount(&quota, "commandcode:monthly").2, "70");
}

#[test]
fn scheduling_tracks_each_window_and_drops_expired_observations() {
    use std::time::{Duration, UNIX_EPOCH};
    let snapshot = provider_commandcode::credential::snapshot_from_upstream(
        &json!({
            "credits":{"planId":"individual-pro","monthlyCredits":"24"},
            "windowLimits":{"limited":true,"fiveHour":{"used":9,"cap":10,"resetAt":200},
            "weekly":{"used":15,"cap":30,"resetAt":300}}
        }),
        Some(&json!({"data":{"currentPeriodEnd":400}})),
    );
    let at = |seconds| UNIX_EPOCH + Duration::from_secs(seconds);
    for (now, remaining, reset) in [(100, 1000, 200), (200, 5000, 300), (300, 8000, 400)] {
        let signals = snapshot.scheduling_signals(at(100), at(now)).unwrap();
        assert_eq!(signals.remaining_rank(), Some(remaining));
        assert_eq!(signals.reset_at(), Some(at(reset)));
    }
    assert!(snapshot.scheduling_signals(at(100), at(400)).is_none());
}

#[test]
fn exhaustion_waits_for_the_last_reset_and_respects_the_credit_switch() {
    use gateway_core::account::QuotaEvidence;
    use std::time::{Duration, UNIX_EPOCH};
    let at = |seconds| UNIX_EPOCH + Duration::from_secs(seconds);
    let snapshot = provider_commandcode::credential::snapshot_from_upstream(
        &json!({
            "credits":{"monthlyCredits":"10","purchasedCredits":"5"},
            "windowLimits":{"limited":true,"fiveHour":{"used":1,"cap":1,"resetAt":200,"exceeded":true},
            "weekly":{"used":2,"cap":2,"resetAt":350,"exceeded":true}}
        }),
        None,
    );
    let blocked = snapshot.access_state(at(100), false);
    assert!(blocked.is_exhausted_at(at(201)));
    assert!(!blocked.is_exhausted_at(at(350)));
    let credit = snapshot.access_state(at(100), true);
    assert_eq!(credit.evidence(), Some(QuotaEvidence::CreditsAvailable));
    assert!(!credit.is_exhausted_at(at(101)));
    assert_eq!(credit.exhaustion_deadline(), Some(at(350)));
}

#[test]
fn monthly_exhaustion_and_missing_or_stale_limits_have_bounded_effects() {
    use provider_commandcode::credential::snapshot_from_upstream;
    use std::time::{Duration, UNIX_EPOCH};
    let at = |seconds| UNIX_EPOCH + Duration::from_secs(seconds);
    let empty = json!({"credits":{"monthlyCredits":"0","purchasedCredits":"0"}});
    let known = snapshot_from_upstream(&empty, Some(&json!({"data":{"currentPeriodEnd":800}})));
    assert!(known.access_state(at(100), true).is_exhausted_at(at(799)));
    assert!(!known.access_state(at(801), false).is_exhausted());
    let missing = snapshot_from_upstream(&empty, None).access_state(at(100), false);
    assert!(missing.is_exhausted_at(at(101)));
    assert!(!missing.is_exhausted_at(at(400)));
    let unknown = snapshot_from_upstream(
        &json!({"windowLimits":{"limited":false,"fiveHour":{"used":1,"cap":1,"exceeded":true}}}),
        None,
    );
    assert!(!unknown.access_state(at(100), false).is_exhausted());
}
