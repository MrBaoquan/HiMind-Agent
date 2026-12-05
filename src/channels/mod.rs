//! Provider-neutral IM admission. Adapters never own execution or authority.
//!
//! These contracts are separate from the strict interaction_envelope.v1 wire
//! format. Runtime integration must use the host gateway after admission.

pub(crate) mod admission;
pub(crate) mod chat_dispatch;
pub(crate) mod contracts;
pub(crate) mod credentials;
pub(crate) mod local_identity;
pub(crate) mod personal_text_dispatch;
pub(crate) mod presentation;
pub(crate) mod provider_settings;
pub(crate) mod providers;
pub(crate) mod registry;
pub(crate) mod stream;
pub(crate) mod workflow_trigger;
pub(crate) mod weixin_delivery;
pub(crate) mod weixin_intake;
pub(crate) mod weixin_pairing;
pub(crate) mod weixin_pairing_host;
pub(crate) mod weixin_receive;
pub(crate) mod weixin_reply_parts;
pub(crate) mod weixin_self_proof;
pub(crate) mod weixin_work;

#[cfg(all(test, windows))]
mod storage_integration_tests;

#[cfg(test)]
mod second_provider_fixture;
