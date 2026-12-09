//! 多模型适配层。
//!
//! 顶层只有两个协议实现：OpenAI 兼容 + Anthropic 原生（Gemini 按规划放 V1.0）。
//! 厂商差异（base URL、默认模型、是否需要 key）集中在 `registry::SPECS`。

pub mod anthropic;
pub mod openai;
pub mod registry;
pub mod sse;
pub mod types;

pub use types::{
    AppStatus, ChatContext, ChatEvent, ChatRequest, ChatStream, ModelInfo, Provider, ProviderInfo,
    ProviderKind, ProviderSpec, Role,
};
