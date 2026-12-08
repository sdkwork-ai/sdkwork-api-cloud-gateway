//! Platform Web Framework pipeline rate-limit policy for this gateway.
//!
//! The Web Framework applies its own fixed-window rate limit before a request
//! reaches any handler: one bucket per `tenant|credential|anonymous` + path
//! key. Its production posture hard-codes 120 requests per 60 s, which is
//! invisible in the gateway configuration file and cannot be changed from it,
//! yet it is the binding limit for most surfaces — the gateway's
//! `[traffic].rateLimits` token buckets allow 200 burst / 100 rps per client
//! IP, far above the framework window.
//!
//! The gateway therefore resolves that policy itself through
//! [`RateLimitPolicyResolver`]: `traffic.webRateLimitMaxRequests` and
//! `traffic.webRateLimitWindowSeconds` decide the window for every route that
//! declares no rate-limit tier. Routes that do declare one keep the framework
//! tier table, because a manifest tier is an explicit per-route contract
//! (auth-critical surfaces must stay strict).

use sdkwork_api_cloud_gateway_config::GatewayTrafficConfig;
use sdkwork_web_contract::RateLimitTier;
use sdkwork_web_core::{
    limits_for_tier, RateLimitPolicy, RateLimitPolicyResolver, ResolvedRateLimitPolicy,
    WebCallState,
};

/// Effective Web Framework rate-limit policy for one request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) struct GatewayRateLimitPolicyResolver {
    max_requests: u32,
    window_secs: u64,
}

impl GatewayRateLimitPolicyResolver {
    pub(crate) fn new(max_requests: u32, window_secs: u64) -> Self {
        Self {
            max_requests,
            window_secs: window_secs.max(1),
        }
    }

    pub(crate) fn from_config(config: &GatewayTrafficConfig) -> Self {
        Self::new(
            config.web_rate_limit_max_requests,
            config.web_rate_limit_window_seconds,
        )
    }

    /// Effective window for a route, or the framework tier table when the
    /// route declared a tier.
    fn policy_for(&self, tier: Option<RateLimitTier>) -> ResolvedRateLimitPolicy {
        match tier {
            Some(tier) => limits_for_tier(tier),
            None => ResolvedRateLimitPolicy {
                max_requests: self.max_requests,
                window_secs: self.window_secs,
            },
        }
    }
}

impl RateLimitPolicyResolver for GatewayRateLimitPolicyResolver {
    fn resolve(&self, state: &WebCallState, _global: &RateLimitPolicy) -> ResolvedRateLimitPolicy {
        self.policy_for(state.rate_limit_tier)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn configured_window_replaces_the_framework_default() {
        let resolver = GatewayRateLimitPolicyResolver::new(600, 60);
        assert_eq!(
            resolver.policy_for(None),
            ResolvedRateLimitPolicy {
                max_requests: 600,
                window_secs: 60,
            },
            "an untiered route uses the operator-configured window, not 120/60"
        );
    }

    #[test]
    fn manifest_tier_keeps_its_own_contract() {
        let resolver = GatewayRateLimitPolicyResolver::new(600, 60);
        assert_eq!(
            resolver.policy_for(Some(RateLimitTier::AuthCritical)),
            ResolvedRateLimitPolicy {
                max_requests: 10,
                window_secs: 60,
            },
            "auth-critical brute-force protection is not widened by the default"
        );
    }

    #[test]
    fn zero_requests_disables_the_stage_for_untiered_routes() {
        // `apply_rate_limit` returns early when `max_requests == 0`, so an
        // operator can switch the stage off for ordinary routes without
        // touching the tier contracts.
        let resolver = GatewayRateLimitPolicyResolver::new(0, 60);
        assert_eq!(resolver.policy_for(None).max_requests, 0);
    }

    #[test]
    fn window_is_never_zero() {
        let resolver = GatewayRateLimitPolicyResolver::new(600, 0);
        assert_eq!(resolver.policy_for(None).window_secs, 1);
    }

    #[test]
    fn config_values_are_honoured() {
        let config = GatewayTrafficConfig {
            web_rate_limit_max_requests: 1500,
            web_rate_limit_window_seconds: 30,
            ..GatewayTrafficConfig::default()
        };
        let resolver = GatewayRateLimitPolicyResolver::from_config(&config);
        assert_eq!(resolver.policy_for(None).max_requests, 1500);
        assert_eq!(resolver.policy_for(None).window_secs, 30);
    }
}
