//! Layered plugin configuration.
//!
//! Configuration is JSON-ish data merged with RFC 7386 semantics: objects merge
//! recursively, scalars and arrays replace, and a null deletes the key. Layers
//! are applied from the broadest bundle to the narrowest patch, which is how a
//! product variant becomes a patch instead of a code branch.

use serde_json::Value;

/// Merge `patch` into `base` in place, RFC 7386 style.
pub fn merge_patch(base: &mut Value, patch: &Value) {
    match (base, patch) {
        (Value::Object(base_map), Value::Object(patch_map)) => {
            for (key, value) in patch_map {
                if value.is_null() {
                    base_map.remove(key);
                } else {
                    merge_patch(base_map.entry(key.clone()).or_insert(Value::Null), value);
                }
            }
        }
        (slot, value) => *slot = value.clone(),
    }
}

/// An ordered stack of configuration layers.
#[derive(Debug, Clone, Default)]
pub struct ConfigLayers {
    layers: Vec<Value>,
}

impl ConfigLayers {
    /// Start with an empty stack.
    pub fn new() -> Self {
        Self::default()
    }

    /// Push a layer. Later layers win.
    pub fn push(&mut self, layer: Value) -> &mut Self {
        self.layers.push(layer);
        self
    }

    /// Merge every layer into one value.
    pub fn resolve(&self) -> Value {
        let mut out = Value::Object(Default::default());
        for layer in &self.layers {
            merge_patch(&mut out, layer);
        }
        out
    }

    /// Resolve, then read one plugin's section.
    pub fn section(&self, id: &str) -> Value {
        self.resolve()
            .get(id)
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn objects_merge_and_scalars_replace() {
        let mut base = json!({"a": 1, "nested": {"x": 1, "y": 2}});
        merge_patch(&mut base, &json!({"a": 2, "nested": {"y": 3}, "new": true}));
        assert_eq!(
            base,
            json!({"a": 2, "nested": {"x": 1, "y": 3}, "new": true})
        );
    }

    #[test]
    fn null_deletes_and_arrays_replace() {
        let mut base = json!({"keep": 1, "drop": 2, "list": [1, 2, 3]});
        merge_patch(&mut base, &json!({"drop": null, "list": [9]}));
        assert_eq!(base, json!({"keep": 1, "list": [9]}));
    }

    #[test]
    fn later_layers_win() {
        let mut layers = ConfigLayers::new();
        layers.push(json!({"llm": {"model": "a", "temperature": 0.2}}));
        layers.push(json!({"llm": {"model": "b"}}));
        assert_eq!(
            layers.section("llm"),
            json!({"model": "b", "temperature": 0.2})
        );
    }
}
