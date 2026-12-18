//! Model profiles: what the kernel needs to know about a model to plan for it.
//!
//! A harness never hardcodes a context budget, a sampling temperature or a caching scheme.
//! It reads them from the profile of the model it runs on, so the same harness definition
//! fits a 32k open model and a 200k hosted one.

use serde::{Deserialize, Serialize};

/// How capable the model is at long tool-using work. Drives how much the harness does for it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Tier {
    /// Small or open-weight models: they need structure, short tool results, forced finishes.
    Weak,
    Mid,
    Strong,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CacheMode {
    /// No prompt cache, or unknown.
    None,
    /// The endpoint caches matching prefixes by itself (vLLM, OpenAI, Gemini). The kernel keeps
    /// prefixes byte-stable and sends nothing.
    Automatic,
    /// The endpoint caches where the request marks breakpoints (Anthropic).
    Explicit,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ModelProfile {
    pub tier: Tier,
    /// Tokens the model accepts in one request (prompt plus output).
    pub context_window: u32,
    /// Output tokens requested per step.
    pub max_output_tokens: u32,
    /// Sampling temperature. None: the endpoint's default is used (some hosted models reject one).
    pub temperature: Option<f64>,
    /// Temperature for the step after the harness detects a loop (a greedy model repeats itself).
    pub unstick_temperature: Option<f64>,
    /// Send a seed derived from the run seed and the step, where the endpoint takes one.
    pub seeded: bool,
    /// Characters per token, used before real usage calibrates it.
    pub chars_per_token: f64,
    /// The model can make several tool calls in one step.
    pub parallel_tool_calls: bool,
    /// The endpoint honours `tool_choice: required` and named tool choice.
    pub forced_tool_choice: bool,
    /// The endpoint can constrain tool arguments to their schema.
    pub strict_tools: bool,
    pub cache: CacheMode,
    pub vision: bool,
    /// Reasoning effort to send, when the endpoint takes one.
    pub effort: Option<String>,
    /// Lines of a file shown per view.
    pub view_lines: u32,
    /// Characters of a tool result kept inline before the rest moves to an artifact.
    pub max_result_chars: usize,
    /// The provider binds the model's reasoning to the exact earlier conversation, so the
    /// harness keeps the history append-only: no working-state tail, and results are only
    /// stubbed under real context pressure (after which reasoning blocks are no longer replayed).
    pub append_only: bool,
}

impl Default for ModelProfile {
    fn default() -> Self {
        ModelProfile {
            tier: Tier::Weak,
            context_window: 64_000,
            max_output_tokens: 8_000,
            temperature: Some(0.2),
            unstick_temperature: Some(0.8),
            seeded: true,
            chars_per_token: 3.3,
            parallel_tool_calls: false,
            forced_tool_choice: true,
            strict_tools: false,
            cache: CacheMode::Automatic,
            vision: false,
            effort: None,
            view_lines: 200,
            max_result_chars: 8_000,
            append_only: false,
        }
    }
}

impl ModelProfile {
    /// The built-in profile for a model ref (`<provider>:<model>`). Conservative for models it
    /// does not know. Override any field from the harness spec or the command line.
    pub fn for_model(model: &str) -> ModelProfile {
        let m = model.to_lowercase();
        let base = ModelProfile::default();
        if m.contains("claude") || m.starts_with("anthropic:") {
            let small = m.contains("haiku");
            // The current Opus, Sonnet and Fable models reject a forced tool choice.
            let no_forced = ["opus-5-5", "sonnet-5-5", "fable", "mythos"]
                .iter()
                .any(|k| m.contains(k));
            return ModelProfile {
                tier: if small { Tier::Mid } else { Tier::Strong },
                context_window: 200_000,
                max_output_tokens: 16_000,
                temperature: None,
                unstick_temperature: None,
                seeded: false,
                chars_per_token: 3.5,
                parallel_tool_calls: true,
                forced_tool_choice: !no_forced,
                append_only: true,
                strict_tools: false,
                cache: CacheMode::Explicit,
                vision: true,
                view_lines: 400,
                max_result_chars: 16_000,
                ..base
            };
        }
        if m.contains("gemini") {
            let small = m.contains("flash") || m.contains("lite");
            return ModelProfile {
                tier: if small { Tier::Mid } else { Tier::Strong },
                context_window: 400_000,
                max_output_tokens: 16_000,
                temperature: None,
                unstick_temperature: None,
                seeded: false,
                chars_per_token: 3.8,
                parallel_tool_calls: true,
                vision: true,
                view_lines: 400,
                max_result_chars: 16_000,
                ..base
            };
        }
        if m.starts_with("openai:")
            || m.contains("/gpt-")
            || m.contains(":gpt-")
            || m.contains("openai/gpt")
        {
            let small = m.contains("mini") || m.contains("nano");
            return ModelProfile {
                tier: if small { Tier::Mid } else { Tier::Strong },
                context_window: 200_000,
                max_output_tokens: 16_000,
                temperature: None,
                unstick_temperature: None,
                seeded: false,
                chars_per_token: 3.8,
                parallel_tool_calls: true,
                strict_tools: true,
                vision: true,
                view_lines: 400,
                max_result_chars: 16_000,
                ..base
            };
        }
        // Open-weight models behind an OpenAI-compatible server.
        let big_window = m.contains("qwen3-coder")
            || m.contains("qwen3.5")
            || m.contains("deepseek")
            || m.contains("kimi")
            || m.contains("glm");
        ModelProfile {
            context_window: if big_window { 100_000 } else { 64_000 },
            ..base
        }
    }

    /// Tokens the prompt may use: the window less the output and a safety margin.
    pub fn prompt_budget(&self) -> usize {
        let window = self.context_window as usize;
        let reserve = self.max_output_tokens as usize + window / 20 + 512;
        window.saturating_sub(reserve).max(2_000)
    }

    /// Apply overrides given as a JSON object with this struct's field names.
    pub fn with_overrides(&self, overrides: &serde_json::Value) -> Result<ModelProfile, String> {
        let mut v = serde_json::to_value(self).map_err(|e| e.to_string())?;
        if let (Some(obj), Some(o)) = (v.as_object_mut(), overrides.as_object()) {
            for (k, val) in o {
                if !obj.contains_key(k) {
                    return Err(format!("unknown model profile field: {k}"));
                }
                obj.insert(k.clone(), val.clone());
            }
        }
        serde_json::from_value(v).map_err(|e| format!("invalid model profile: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profiles_by_family() {
        assert_eq!(
            ModelProfile::for_model("anthropic:claude-opus-5-5").cache,
            CacheMode::Explicit
        );
        assert_eq!(
            ModelProfile::for_model("anthropic:claude-haiku-5-5").tier,
            Tier::Mid
        );
        let q =
            ModelProfile::for_model("openai-compatible:modal/Qwen/Qwen3-Coder-30B-A3B-Instruct");
        assert_eq!(q.tier, Tier::Weak);
        assert_eq!(q.context_window, 100_000);
        assert_eq!(q.temperature, Some(0.2));
        assert!(q.prompt_budget() < 100_000 - 8_000);
    }

    #[test]
    fn overrides_reject_unknown_fields() {
        let p = ModelProfile::default();
        let o = p
            .with_overrides(&serde_json::json!({"context_window": 32000, "temperature": 0.0}))
            .unwrap();
        assert_eq!(o.context_window, 32_000);
        assert_eq!(o.temperature, Some(0.0));
        assert!(p.with_overrides(&serde_json::json!({"contxt": 1})).is_err());
    }
}
