//! Command Code 订阅账号 Provider

mod admin;
mod billing;
mod catalog;
mod profile;
mod provider;

pub mod credential;
pub mod transport;

pub use provider::initialize;

/// 启动阶段的本地装配错误
#[derive(Debug, thiserror::Error)]
#[error("command code provider initialization failed")]
pub struct InitializeError(#[from] gateway_core::task::WorkerDefinitionError);
