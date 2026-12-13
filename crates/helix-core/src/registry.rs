//! Async, domain-tagged tool registry with fail-closed safety predicates.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;
pub type ToolHandler = Arc<dyn Fn(Value) -> BoxFuture<'static, Value> + Send + Sync>;
pub type DestructivePredicate = Arc<dyn Fn(&Value) -> bool + Send + Sync>;

#[derive(Clone)]
pub struct ToolSpec {
    pub name: String,
    pub domain: String,
    pub description: String,
    pub input_schema: Value,
    pub destructive: bool,
    pub destructive_when: Option<DestructivePredicate>,
    pub spoken_template: String,
    pub spoken_keys: Vec<String>,
    pub handler: ToolHandler,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolSummary {
    pub name: String,
    pub api_name: String,
    pub domain: String,
    pub description: String,
    pub destructive: bool,
    pub conditional: bool,
    pub input_schema: Value,
}

impl ToolSpec {
    pub fn api_name(&self) -> String {
        self.name.replace('.', "__")
    }

    /// Fail-closed check for whether this invocation mutates state.
    pub fn needs_confirmation(&self, params: &Value) -> bool {
        if self.destructive {
            return true;
        }
        if let Some(pred) = &self.destructive_when {
            return std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pred(params)))
                .unwrap_or(true);
        }
        false
    }

    pub fn summary(&self) -> ToolSummary {
        ToolSummary {
            name: self.name.clone(),
            api_name: self.api_name(),
            domain: self.domain.clone(),
            description: self.description.clone(),
            destructive: self.destructive,
            conditional: self.destructive_when.is_some(),
            input_schema: self.input_schema.clone(),
        }
    }
}

#[derive(Default, Clone)]
pub struct ToolRegistry {
    tools: BTreeMap<String, Arc<ToolSpec>>,
    by_api: BTreeMap<String, String>,
}

impl ToolRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, spec: ToolSpec) {
        let api = spec.api_name();
        let name = spec.name.clone();
        self.by_api.insert(api, name.clone());
        self.tools.insert(name, Arc::new(spec));
    }

    pub fn get(&self, name: &str) -> Option<Arc<ToolSpec>> {
        self.tools.get(name).cloned()
    }

    pub fn resolve(&self, name: &str) -> Option<Arc<ToolSpec>> {
        if let Some(t) = self.tools.get(name) {
            return Some(t.clone());
        }
        self.by_api
            .get(name)
            .and_then(|canonical| self.tools.get(canonical))
            .cloned()
    }

    pub fn domains(&self) -> Vec<String> {
        self.tools
            .values()
            .map(|t| t.domain.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect()
    }

    pub fn names(&self) -> BTreeSet<String> {
        self.tools.keys().cloned().collect()
    }

    pub fn list_specs(&self, domains: Option<&[String]>) -> Vec<Arc<ToolSpec>> {
        match domains {
            None => self.tools.values().cloned().collect(),
            Some(wanted) => {
                let set: BTreeSet<&str> = wanted.iter().map(String::as_str).collect();
                self.tools
                    .values()
                    .filter(|t| set.contains(t.domain.as_str()))
                    .cloned()
                    .collect()
            }
        }
    }

    pub async fn call(&self, name: &str, params: Value) -> Value {
        let Some(spec) = self.resolve(name) else {
            return json!({ "ok": false, "error": format!("unknown_tool:{name}") });
        };
        let mut out = (spec.handler)(params).await;
        if let Some(obj) = out.as_object_mut() {
            obj.entry("ok".to_string()).or_insert(Value::Bool(true));
        }
        out
    }
}
