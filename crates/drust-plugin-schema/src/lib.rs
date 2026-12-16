//! runtime 插件行的配置 schema 目录：插件页清单与 runtime 装配共用的唯一来源。
//!
//! 负责：按 plugin id 给出 `runtime-*` 行的 JSON Schema（与各工厂的行配置结构体
//! 字段一致）；不负责：解析配置、构建服务或执行插件。presets 的 `inventory` 与
//! runtime 的 `Plugin::schema()` 都从这里取，所以插件页看到的字段与装配期校验
//! 的是同一份声明。
//!
//! 关键不变量：未登记的 runtime 行返回 `None`，调用方必须显式报错/降级，不能
//! 编造空 schema；schema 只使用 kernel 校验器与插件页共同支持的最小 JSON Schema
//! 子集（`type`、`properties`、`enum`、`minimum`、`additionalProperties`）。
//!
//! 新增 runtime 行时只需在 [`RUNTIME_ROWS`]
//! 里登记一个 id 与 schema 构造函数，并让对应插件 `schema()` 返回它、在 runtime
//! 的 `row_config_structs_match_their_schemas` 测试里补上该行的配置类型；presets
//! 的 inventory/standard 行测试与 runtime 的 plugin_schemas 测试会自动检查新行
//! 是否可发现、schema 字段是否与 `deny_unknown_fields` 同步。

use serde_json::{json, Value};

/// 一个 runtime 行：插件 id 与它的配置 schema 构造函数。
type RowSchema = (&'static str, fn() -> Value);

/// 全部内置 runtime 行的 schema 注册表；新增行在这里加一项。
const RUNTIME_ROWS: &[RowSchema] = &[
    ("runtime-provider", provider_schema),
    ("runtime-tools", tools_schema),
    ("runtime-team", team_schema),
    ("runtime-approval", approval_schema),
    ("runtime-sandbox", sandbox_schema),
    ("runtime-asker", empty_schema),
    ("runtime-compaction", empty_schema),
    ("runtime-prune", empty_schema),
    ("runtime-auto-title", empty_schema),
    ("runtime-policy", policy_schema),
    ("runtime-goal", goal_schema),
    ("runtime-workspace", workspace_schema),
    ("runtime-prompt", prompt_schema),
    ("runtime-session", session_schema),
    ("runtime-telemetry", telemetry_schema),
    ("runtime-projection", empty_schema),
    ("runtime-mcp", mcp_schema),
    ("runtime-ptc", ptc_schema),
    ("runtime-agent", empty_schema),
    ("runtime-interceptors", interceptors_schema),
    ("runtime-schedule", schedule_schema),
];

/// 已知 runtime 行的插件 id，按登记顺序。
pub fn runtime_row_ids() -> Vec<&'static str> {
    RUNTIME_ROWS.iter().map(|(id, _)| *id).collect()
}

/// 全部内置 runtime 行的 schema，按登记顺序。
pub fn runtime_row_schemas() -> Vec<(&'static str, Value)> {
    RUNTIME_ROWS
        .iter()
        .map(|(id, build)| (*id, build()))
        .collect()
}

/// 按插件 id 取 runtime 行的配置 schema；未登记返回 `None`。
///
/// 返回的是新构造的值，调用方可以安全地修改；没有共享可变状态。
pub fn runtime_row_schema(plugin: &str) -> Option<Value> {
    RUNTIME_ROWS
        .iter()
        .find(|(id, _)| *id == plugin)
        .map(|(_, build)| build())
}

// 最小对象 schema：额外字段一律拒绝，和工厂侧 `deny_unknown_fields` 对齐。
fn object(properties: Value) -> Value {
    json!({
        "type": "object",
        "properties": properties,
        "additionalProperties": false
    })
}

fn boolean(description: &str) -> Value {
    json!({ "type": "boolean", "description": description })
}

fn string(description: &str) -> Value {
    json!({ "type": "string", "description": description })
}

fn string_enum(values: &[&str], description: &str) -> Value {
    json!({ "type": "string", "enum": values, "description": description })
}

fn provider_schema() -> Value {
    object(json!({
        "kind": string("provider kind，例如 deepseek / openai / anthropic；缺省沿用宿主配置。"),
        "model": string("模型名；缺省沿用 RuntimeConfig::model。"),
        "base_url": string("API 端点；缺省使用该 provider 的默认端点。"),
        "api_key": string("API key；缺省时由 provider 工厂回退到环境变量。")
    }))
}

fn policy_schema() -> Value {
    object(json!({
        "asker": {
            "type": "boolean",
            "default": true,
            "description": "是否提供 AskerService；false 等价于旧 runtime-asker 行缺失。"
        },
        "compaction": {
            "type": "boolean",
            "default": true,
            "description": "是否提供 CompactionService；false 等价于旧 runtime-compaction 行缺失。"
        },
        "prune": {
            "type": "boolean",
            "default": true,
            "description": "是否提供 PruneService；false 会让 runtime-agent 报缺必需服务。"
        },
        "auto_title": {
            "type": "boolean",
            "default": true,
            "description": "是否提供 AutoTitleService；false 等价于旧 runtime-auto-title 行缺失。"
        }
    }))
}

fn tools_schema() -> Value {
    // MCP 的连接开关随所有权移到 runtime-mcp 行（P11）；旧配置里的 mcp 键会被
    // 明确拒绝，所以 tools 行是没有字段的空配置。
    empty_schema()
}

fn team_schema() -> Value {
    object(json!({
        "subagents": boolean("是否注册 subagent / team 工具；缺省沿用 RuntimeConfig::subagents。"),
        "async_agents": boolean("是否使用异步委派工具；缺省沿用 RuntimeConfig::async_agents。")
    }))
}

fn approval_schema() -> Value {
    object(json!({
        "approval": string_enum(
            &["allow", "deny", "ask"],
            "审批档位；缺省沿用 RuntimeConfig::approval。"
        )
    }))
}

fn sandbox_schema() -> Value {
    object(json!({
        "backend": string_enum(
            &["auto", "path-guard", "windows"],
            "沙箱后端；缺省 auto（按平台选择），无论如何不会降级为无沙箱。"
        )
    }))
}

fn workspace_schema() -> Value {
    object(json!({
        "workspace_diff": boolean(
            "覆盖 RuntimeConfig::workspace_diff；false 时本轮不产生 workspace.changed 事件。"
        )
    }))
}

fn goal_schema() -> Value {
    object(json!({}))
}

fn schedule_schema() -> Value {
    object(json!({}))
}

fn session_schema() -> Value {
    object(json!({
        "backend": string_enum(
            &["fs", "memory"],
            "会话存储后端；缺省 fs（文件 jsonl）。memory 仅当前 runtime 进程内有效，跨轮共享请注入 RuntimeConfig.session_store。"
        )
    }))
}

fn interceptors_schema() -> Value {
    object(json!({}))
}

fn prompt_schema() -> Value {
    object(json!({
        "system": string("覆盖系统提示；缺省沿用 RuntimeConfig::system 或默认人格。"),
        "turn_context": string("每轮附加上下文；缺省沿用 RuntimeConfig::turn_context。"),
        "plan_mode": boolean("是否以计划模式开始；缺省沿用 RuntimeConfig::plan_mode。")
    }))
}

fn telemetry_schema() -> Value {
    object(json!({
        "output": string_enum(
            &["text", "json", "quiet"],
            "输出模式；缺省沿用 RuntimeConfig::output。"
        )
    }))
}

fn mcp_schema() -> Value {
    object(json!({
        "mcp": boolean("是否读取 mcp.toml 并连接 MCP server；缺省沿用 RuntimeConfig::mcp。")
    }))
}

fn ptc_schema() -> Value {
    object(json!({
        "enabled": boolean("启用 PTC（即使宿主没有用 --ptc 请求）；默认关闭。"),
        "backend": string("CodeRunner 后端名，例如 node；缺省沿用 RuntimeConfig::ptc_backend 或 node。"),
        "timeout_ms": {
            "type": "integer",
            "minimum": 1,
            "description": "单段 run_code 程序的时限（毫秒）；缺省 120 秒。"
        }
    }))
}

fn empty_schema() -> Value {
    object(json!({}))
}

#[cfg(test)]
mod tests {
    use super::{runtime_row_ids, runtime_row_schema, runtime_row_schemas};

    // 每个登记行都能按 id 取到对象 schema，且额外字段被拒绝。
    #[test]
    fn every_registered_row_exposes_a_strict_object_schema() {
        let ids = runtime_row_ids();
        assert!(!ids.is_empty());
        let mut unique = ids.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), ids.len(), "row ids must be unique");
        for id in &ids {
            let schema = runtime_row_schema(id).expect("registered row has a schema");
            assert_eq!(schema["type"], "object", "{id} is not an object schema");
            assert_eq!(
                schema["additionalProperties"], false,
                "{id} must reject unknown fields"
            );
            assert!(schema["properties"].is_object(), "{id} lacks properties");
        }
        assert_eq!(runtime_row_schemas().len(), ids.len());
    }

    // 未登记的行返回 None，不编造空 schema。
    #[test]
    fn unknown_rows_have_no_schema() {
        assert!(runtime_row_schema("runtime-mystery").is_none());
        assert!(runtime_row_schema("tool-fs").is_none());
        assert!(runtime_row_schema("").is_none());
    }
}
