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
