//! 识别可接入的 Command Code 订阅套餐

/// 返回可展示的套餐名，无有效订阅时返回 None
#[must_use]
pub fn subscription_plan(plan_id: &str, status: &str) -> Option<&'static str> {
    if !matches!(status, "active" | "trialing" | "past_due") {
        return None;
    }
    let plan_id = plan_id.trim().to_ascii_lowercase();
    if plan_family(&plan_id, "individual-goat") {
        Some("GOAT")
    } else if plan_family(&plan_id, "individual-pro") {
        Some("Pro")
    } else if plan_family(&plan_id, "individual-max") {
        Some("Max")
    } else if plan_family(&plan_id, "individual-ultra") {
        Some("Ultra")
    } else if plan_family(&plan_id, "teams") || plan_family(&plan_id, "team") {
        Some("Team")
    } else {
        None
    }
}

fn plan_family(plan_id: &str, family: &str) -> bool {
    plan_id
        .strip_prefix(family)
        .is_some_and(|rest| rest.is_empty() || rest.starts_with('-'))
}

/// 已保存套餐标识的展示名
#[must_use]
pub fn plan_display(plan_id: &str) -> String {
    subscription_plan(plan_id, "active")
        .map(str::to_owned)
        .unwrap_or_else(|| plan_id.to_owned())
}
