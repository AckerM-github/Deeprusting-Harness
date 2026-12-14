//! 插件清单：给宿主展示「预设实际装配了哪些行」，以及写回用户层补丁。
//!
//! 负责：按与运行期相同的三层叠加规则读出合并后的行、给工具行附上 JSON Schema、
//! 把界面上改过的配置写成 plugins.toml 补丁；不负责实例化运行时服务，也不改内置预设。
//! 关键不变量：读取只读、绝不创建文件；写回只动 plugins.toml（临时文件 + rename），
//! 保存的行与其它行按 id 合并补丁，不会丢掉文件里已有的条目。

use std::path::{Path, PathBuf};

use drust_kernel::{merge_patch, Bundle};
use serde::Serialize;
use serde_json::Value;

use crate::error::PresetError;
use crate::preset;

/// 清单里的一行：来自合并后的层，附上工具行的 schema。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PluginRow {
    /// 插件 id，也是跨层补丁的键。
    pub id: String,
    /// 工厂名。
    pub plugin: String,
    /// 装配器族：tool / runtime。
    pub kind: String,
    /// 缺工厂时是否中止装配。
    pub critical: bool,
    /// 合并后的配置。
    pub config: Value,
    /// 工具行的配置 schema；运行时行或工厂没给 schema 时为 None。
    pub schema: Option<Value>,
}

/// 一次装配预检的结果：哪些行被应用、哪些被跳过、失败原因。
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct PluginReport {
    /// 实际 apply 成功的插件 id，按执行顺序。
    pub applied: Vec<String>,
    /// 工厂缺失但 critical = false，被跳过的 id。
    pub skipped: Vec<String>,
    /// 装配失败时的错误文本；成功为 None。
    pub error: Option<String>,
}

/// plugins_get 的返回：预设名、行清单与预检结果。
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct PluginInventory {
    /// 读取的预设名（当前固定 standard，见 runtime 的能力层说明）。
    pub preset: String,
    /// 合并后的全部行，顺序与装配顺序一致。
    pub rows: Vec<PluginRow>,
    /// 工具行装配预检。
    pub report: PluginReport,
}

/// 读出预设的插件清单。
///
/// 工具行会通过工具行工厂构建一次插件（只读、不建文件）以取到与运行期一致的
/// schema；运行时行只列配置，schema 目前恒为 None（它们的 apply 需要 provider
/// 等真实服务，由运行时装配器负责）。工具行工厂缺失或配置非法时 report.error
/// 带错误文本，行清单仍返回。
///
/// # Errors
///
/// 与 crate::load 相同：未知预设、用户层读不了或 TOML 非法。
pub fn inventory(data_dir: Option<&Path>, name: &str) -> Result<PluginInventory, PresetError> {
    let layers = preset::layers(data_dir, name)?;
    let merged = Bundle::merged(&layers).map_err(PresetError::Kernel)?;
    let mut rows: Vec<PluginRow> = merged
        .plugins
        .iter()
        .map(|entry| PluginRow {
            id: entry.id.clone(),
            plugin: entry.plugin.clone(),
            kind: entry.kind.as_str().to_string(),
            critical: entry.critical,
            config: entry.config.clone(),
            schema: None,
        })
        .collect();

    let mut report = PluginReport::default();
    for row in &mut rows {
        if row.kind != "tool" {
            continue;
        }
        match crate::tools::build_tool_plugin(&row.plugin, &row.config) {
            Ok(Some(plugin)) => {
                row.schema = plugin.schema();
                report.applied.push(row.id.clone());
            }
            Ok(None) => {
                if row.critical {
                    if report.error.is_none() {
                        report.error = Some(format!(
                            "missing tool factory {} for row {}",
                            row.plugin, row.id
                        ));
                    }
                } else {
                    report.skipped.push(row.id.clone());
                }
            }
            Err(error) => {
                if report.error.is_none() {
                    report.error = Some(error.to_string());
                }
            }
        }
    }

    Ok(PluginInventory {
        preset: name.to_string(),
        rows,
        report,
    })
}

/// 一条要写回用户层的补丁：只带 id 与新配置，其余字段沿用合并后的行。
#[derive(Debug, Clone, PartialEq)]
pub struct PluginPatch {
    /// 目标行 id。
    pub id: String,
    /// 要合并进该行 config 的 JSON。
    pub config: Value,
}

/// 把改过的配置写进 <data_dir>/plugins.toml。
///
/// 文件里已有的行保持不变，同 id 行的 config 做 RFC 7386 合并补丁；文件里还没有的
/// 行按合并后的预设行插入（id/plugin/kind/critical 取自预设）。写盘用临时文件 +
/// rename，失败不会留下半个文件。
///
/// # Errors
///
/// - PresetError::UnknownPreset：预设名不是内置预设；
/// - PresetError::Toml：现有 plugins.toml 非法，或补丁里的 id 不存在于预设；
/// - PresetError::Io：读不了或写不了文件。
pub fn save_plugin_patch(
    data_dir: &Path,
    name: &str,
    patches: &[PluginPatch],
) -> Result<PathBuf, PresetError> {
    let merged =
        Bundle::merged(&preset::layers(Some(data_dir), name)?).map_err(PresetError::Kernel)?;
    let path = data_dir.join("plugins.toml");
    let mut user = if path.is_file() {
        let text = std::fs::read_to_string(&path).map_err(|source| PresetError::Io {
            path: path.clone(),
            source,
        })?;
        Bundle::parse(&text).map_err(|error| PresetError::Toml {
            path: path.clone(),
            message: error.to_string(),
        })?
    } else {
        Bundle::default()
    };

    for patch in patches {
        let base = merged
            .plugins
            .iter()
            .find(|entry| entry.id == patch.id)
            .ok_or_else(|| PresetError::Toml {
                path: path.clone(),
                message: format!("unknown plugin id: {}", patch.id),
            })?;
        match user.plugins.iter_mut().find(|entry| entry.id == patch.id) {
            Some(existing) => merge_patch(&mut existing.config, &patch.config),
            None => {
                let mut entry = base.clone();
                merge_patch(&mut entry.config, &patch.config);
                user.plugins.push(entry);
            }
        }
    }

    let text = render(&user);
    std::fs::create_dir_all(data_dir).map_err(|source| PresetError::Io {
        path: data_dir.to_path_buf(),
        source,
    })?;
    let temp = data_dir.join("plugins.toml.tmp");
    std::fs::write(&temp, text.as_bytes()).map_err(|source| PresetError::Io {
        path: temp.clone(),
        source,
    })?;
    std::fs::rename(&temp, &path).map_err(|source| PresetError::Io {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

/// 把 bundle 渲染成 TOML 文本：整体包成一个表再交给 toml 序列化，嵌套配置自动展开。
fn render(bundle: &Bundle) -> String {
    let mut rows = Vec::new();
    for entry in &bundle.plugins {
        let mut row = toml::value::Table::new();
        row.insert("id".to_string(), toml::Value::String(entry.id.clone()));
        row.insert(
            "plugin".to_string(),
            toml::Value::String(entry.plugin.clone()),
        );
        row.insert(
            "kind".to_string(),
            toml::Value::String(entry.kind.as_str().to_string()),
        );
        row.insert("critical".to_string(), toml::Value::Boolean(entry.critical));
        if let Ok(config) = toml::Value::try_from(&entry.config) {
            if config.as_table().is_some_and(|table| !table.is_empty()) {
                row.insert("config".to_string(), config);
            }
        }
        rows.push(toml::Value::Table(row));
    }
    let mut root = toml::value::Table::new();
    root.insert("plugins".to_string(), toml::Value::Array(rows));
    let header = "# DeepRusting 用户插件层：在设置里改过的行会写在这里。\n";
    match toml::to_string(&toml::Value::Table(root)) {
        Ok(body) => format!("{header}{body}"),
        Err(_) => header.to_string(),
    }
}
