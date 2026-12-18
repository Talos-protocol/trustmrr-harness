//! Model adapters: scripted (tests and replays), OpenAI-compatible Chat Completions (vLLM,
//! Ollama, OpenRouter and the like) and Anthropic Messages. Raw HTTP, no SDK.

pub mod anthropic;
pub mod openai_compat;
pub mod scripted;

use crate::model::{ModelAdapter, ModelHandle};
use crate::profile::ModelProfile;
use serde_json::Value;

/// Split `<provider>:<rest>`.
pub fn split_ref(model: &str) -> (&str, &str) {
    match model.split_once(':') {
        Some((p, r)) => (p, r),
        None => ("", model),
    }
}

/// The adapter for a model ref.
pub fn adapter_for(model: &str) -> Result<Box<dyn ModelAdapter>, String> {
    let (provider, rest) = split_ref(model);
    match provider {
        "openai-compatible" | "oai-compat" => Ok(Box::new(openai_compat::OpenAiCompat::from_ref(rest)?)),
        "anthropic" => Ok(Box::new(anthropic::Anthropic::from_env(rest)?)),
        "scripted" => Ok(Box::new(scripted::Scripted::from_file(rest)?)),
        _ => Err(format!(
            "no adapter for \"{model}\". Use openai-compatible:<endpoint>/<model> (endpoints: {}), anthropic:<model>, or scripted:<file.json>.",
            openai_compat::ENDPOINTS.iter().map(|e| e.name).collect::<Vec<_>>().join(", ")
        )),
    }
}

/// A model with its built-in profile and optional overrides (a JSON object of profile fields).
pub fn handle_for(model: &str, overrides: Option<&Value>) -> Result<ModelHandle, String> {
    let mut profile = ModelProfile::for_model(model);
    if let Some(o) = overrides {
        profile = profile.with_overrides(o)?;
    }
    Ok(ModelHandle {
        model: model.to_string(),
        adapter: adapter_for(model)?,
        profile,
    })
}
