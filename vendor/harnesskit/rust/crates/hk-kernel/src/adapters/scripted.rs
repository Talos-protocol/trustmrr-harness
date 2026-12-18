//! A scripted model: returns prepared turns in order. For tests, demos and offline smoke runs.

use crate::message::{Message, Part, Role};
use crate::model::{ModelAdapter, ModelError, StepRequest, StepResult, Stop, Usage};
use serde_json::Value;
use std::cell::RefCell;

type Turn = Box<dyn Fn(&StepRequest) -> Result<StepResult, ModelError>>;

pub struct Scripted {
    turns: RefCell<Vec<Turn>>,
    /// Every request the model received, for assertions.
    pub requests: RefCell<Vec<StepRequest>>,
}

impl Default for Scripted {
    fn default() -> Self {
        Scripted::new()
    }
}

impl Scripted {
    pub fn new() -> Scripted {
        Scripted {
            turns: RefCell::new(Vec::new()),
            requests: RefCell::new(Vec::new()),
        }
    }

    fn push(self, t: Turn) -> Scripted {
        self.turns.borrow_mut().push(t);
        self
    }

    fn result(parts: Vec<Part>, stop: Stop) -> StepResult {
        StepResult {
            message: Message {
                role: Role::Assistant,
                parts,
            },
            stop,
            usage: Usage {
                input_tokens: 100,
                output_tokens: 20,
                ..Default::default()
            },
            model: "scripted:test".into(),
        }
    }

    /// A turn that calls one tool.
    pub fn call(self, name: &str, input: Value) -> Scripted {
        let (name, input) = (name.to_string(), input);
        let n = self.turns.borrow().len();
        self.push(Box::new(move |_| {
            Ok(Scripted::result(
                vec![Part::ToolCall {
                    id: format!("call-{n}"),
                    name: name.clone(),
                    input: input.clone(),
                    raw: None,
                }],
                Stop::ToolUse,
            ))
        }))
    }

    /// A turn that calls several tools.
    pub fn calls(self, calls: Vec<(&str, Value)>) -> Scripted {
        let n = self.turns.borrow().len();
        let parts: Vec<Part> = calls
            .into_iter()
            .enumerate()
            .map(|(i, (name, input))| Part::ToolCall {
                id: format!("call-{n}-{i}"),
                name: name.to_string(),
                input,
                raw: None,
            })
            .collect();
        self.push(Box::new(move |_| {
            Ok(Scripted::result(parts.clone(), Stop::ToolUse))
        }))
    }

    /// A turn that only says something.
    pub fn say(self, text: &str) -> Scripted {
        let text = text.to_string();
        self.push(Box::new(move |_| {
            Ok(Scripted::result(
                vec![Part::text(text.clone())],
                Stop::EndTurn,
            ))
        }))
    }

    /// A turn that fails.
    pub fn fail(self, err: ModelError) -> Scripted {
        self.push(Box::new(move |_| Err(err.clone())))
    }

    /// A turn computed from the request.
    pub fn with(
        self,
        f: impl Fn(&StepRequest) -> Result<StepResult, ModelError> + 'static,
    ) -> Scripted {
        self.push(Box::new(f))
    }

    /// Turns from a JSON file: an array of `{"call": {"name", "input"}}`, `{"calls": [...]}` or `{"say": "..."}`.
    pub fn from_file(path: &str) -> Result<Scripted, String> {
        let text =
            std::fs::read_to_string(path).map_err(|e| format!("scripted model {path}: {e}"))?;
        let turns: Vec<Value> =
            serde_json::from_str(&text).map_err(|e| format!("scripted model {path}: {e}"))?;
        let mut s = Scripted::new();
        for t in turns {
            if let Some(c) = t.get("call") {
                s = s.call(c["name"].as_str().unwrap_or_default(), c["input"].clone());
            } else if let Some(cs) = t.get("calls").and_then(Value::as_array) {
                let owned: Vec<(String, Value)> = cs
                    .iter()
                    .map(|c| {
                        (
                            c["name"].as_str().unwrap_or_default().to_string(),
                            c["input"].clone(),
                        )
                    })
                    .collect();
                s = s.calls(owned.iter().map(|(n, i)| (n.as_str(), i.clone())).collect());
            } else if let Some(text) = t.get("say").and_then(Value::as_str) {
                s = s.say(text);
            } else {
                return Err(format!(
                    "scripted model {path}: a turn needs `call`, `calls` or `say`"
                ));
            }
        }
        Ok(s)
    }

    pub fn remaining(&self) -> usize {
        self.turns
            .borrow()
            .len()
            .saturating_sub(self.requests.borrow().len())
    }
}

impl ModelAdapter for Scripted {
    fn provider(&self) -> &str {
        "scripted"
    }
    fn step(&self, req: &StepRequest) -> Result<StepResult, ModelError> {
        let i = self.requests.borrow().len();
        self.requests.borrow_mut().push(req.clone());
        match self.turns.borrow().get(i) {
            Some(t) => t(req),
            None => Ok(Scripted::result(
                vec![Part::text("(the script has no more turns)")],
                Stop::EndTurn,
            )),
        }
    }
}

impl<T: ModelAdapter + ?Sized> ModelAdapter for std::rc::Rc<T> {
    fn provider(&self) -> &str {
        (**self).provider()
    }
    fn step(&self, req: &StepRequest) -> Result<StepResult, ModelError> {
        (**self).step(req)
    }
}
