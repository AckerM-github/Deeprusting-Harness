//! 插件配置的分层合并。
//!
//! 配置是 JSON 风格的数据，按 RFC 7386 合并：对象递归合并，标量与数组整体
//! 替换，`null` 删除键。层从最宽的 bundle 应用到最窄的补丁，产品变体因此
//! 只是配置补丁，而不是代码里的 if 分支。

use serde_json::Value;

/// 按 RFC 7386 把 `patch` 就地合并进 `base`。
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

/// 有序的配置层栈。
#[derive(Debug, Clone, Default)]
pub struct ConfigLayers {
    layers: Vec<Value>,
}

impl ConfigLayers {
    /// 从空栈开始。
    pub fn new() -> Self {
        Self::default()
    }

    /// 压入一层配置；后压入的层优先。
    pub fn push(&mut self, layer: Value) -> &mut Self {
        self.layers.push(layer);
        self
    }

    /// 把所有层依次合并成一个值。
    pub fn resolve(&self) -> Value {
        let mut out = Value::Object(Default::default());
        for layer in &self.layers {
            merge_patch(&mut out, layer);
        }
        out
    }

    /// 先合并全部层，再取出某个插件的配置节。
    pub fn section(&self, id: &str) -> Value {
        self.resolve()
            .get(id)
            .cloned()
            .unwrap_or_else(|| Value::Object(Default::default()))
    }
}

#[cfg(test)]
mod tests {
    //! 配置合并的单元测试：对象递归合并、`null` 删除、数组替换与层序。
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
