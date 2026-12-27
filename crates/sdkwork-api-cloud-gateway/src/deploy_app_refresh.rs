//! Gateway re-exports of the framework-owned distributed deploy admission L2.
//!
//! The reusable Redis transport and policy cache live in
//! `sdkwork-web-core` / `sdkwork-web-store-redis`; this module preserves the
//! gateway's public names for embedders.

pub use sdkwork_web_bootstrap::RedisDeployAppRefreshBackend as RedisRefreshBackend;
pub use sdkwork_web_core::DeployAppRefreshBackend as RefreshBackend;
pub use sdkwork_web_core::LeaseKey;
