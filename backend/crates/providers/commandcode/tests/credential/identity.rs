//! 订阅套餐资格

#[test]
fn accepts_paid_subscriptions_and_rejects_go() {
    assert_eq!(
        provider_commandcode::credential::subscription_plan("individual-goat", "active"),
        Some("GOAT")
    );
    assert_eq!(
        provider_commandcode::credential::subscription_plan("individual-pro-v1", "trialing"),
        Some("Pro")
    );
    assert_eq!(
        provider_commandcode::credential::subscription_plan("individual-max", "past_due"),
        Some("Max")
    );
    assert_eq!(
        provider_commandcode::credential::subscription_plan("individual-ultra", "active"),
        Some("Ultra")
    );
    assert_eq!(
        provider_commandcode::credential::subscription_plan("teams-pro", "active"),
        Some("Team")
    );
    assert_eq!(
        provider_commandcode::credential::subscription_plan("individual-go", "active"),
        None
    );
    assert_eq!(
        provider_commandcode::credential::subscription_plan("individual-provider", "active"),
        None
    );
    assert_eq!(
        provider_commandcode::credential::subscription_plan("individual-goat", "canceled"),
        None
    );
}
