//! Configuration for the independently replaceable deploy application admission.
use serde::{Deserialize, Serialize};

pub const DEPLOY_APP_REFRESH_SECONDS: u64 = 900;

#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct GatewayDeployAppConfig {
    pub enabled: bool,
    pub refresh_interval_seconds: u64,
    pub cache_capacity: usize,
    pub trusted_issuers: Vec<String>,
    pub required_claims: Vec<String>,
}

impl Default for GatewayDeployAppConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            refresh_interval_seconds: DEPLOY_APP_REFRESH_SECONDS,
            cache_capacity: 4096,
            trusted_issuers: vec!["sdkwork-iam-local".to_owned()],
            required_claims: vec![
                "token_type".to_owned(),
                "token_version".to_owned(),
                "exp".to_owned(),
                "iss".to_owned(),
                "aud".to_owned(),
            ],
        }
    }
}

impl GatewayDeployAppConfig {
    pub fn validate(&self) -> Result<(), String> {
        if self.enabled && !(1..=86400).contains(&self.refresh_interval_seconds) {
            return Err("deployApp.refreshIntervalSeconds must be between 1 and 86400".to_owned());
        }
        if self.enabled && !(64..=100_000).contains(&self.cache_capacity) {
            return Err("deployApp.cacheCapacity must be between 64 and 100000".to_owned());
        }
        if self.enabled
            && (self.trusted_issuers.is_empty()
                || self
                    .trusted_issuers
                    .iter()
                    .any(|issuer| issuer.trim().is_empty()))
        {
            return Err(
                "deployApp.trustedIssuers requires explicit non-empty trusted issuers".to_owned(),
            );
        }
        if self.enabled
            && self.required_claims.iter().any(|claim| {
                ![
                    "tenant_id",
                    "user_id",
                    "session_id",
                    "login_scope",
                    "organization_id",
                    "token_type",
                    "token_version",
                    "exp",
                    "iss",
                    "aud",
                ]
                .contains(&claim.as_str())
            })
        {
            return Err("deployApp.requiredClaims contains an unsupported claim".to_owned());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::GatewayDeployAppConfig;

    #[test]
    fn default_required_claims_are_deploy_token_structural_claims() {
        let config = GatewayDeployAppConfig::default();
        assert!(config.validate().is_ok());
        assert!(config.required_claims.iter().all(|claim| {
            matches!(
                claim.as_str(),
                "token_type" | "token_version" | "exp" | "iss" | "aud"
            )
        }));
    }
}
